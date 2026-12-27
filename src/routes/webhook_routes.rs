use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_platform_webhook_tx;
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::routes::webhook_native_routes::{
    espay_webhook, handle_custom_json_settlement, handle_native_or_hmac_midtrans,
    handle_native_or_hmac_xendit, load_webhook_creds,
};
use crate::services::billing_service::{
    compute_renewal_days, insert_billing_audit, verify_webhook_amount,
};
use crate::services::payment_gateway_service::{validate_gateway_provider, verify_webhook_signature};
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/webhooks/platform/payments/{provider}",
            post(platform_payment_webhook),
        )
        .route(
            "/api/v1/webhooks/tenants/{webhook_token}/espay/{event}",
            post(espay_webhook),
        )
        .route(
            "/api/v1/webhooks/tenants/{webhook_token}/{provider}",
            post(tenant_payment_webhook),
        )
}

#[derive(Debug, Deserialize)]
struct PlatformWebhookPayload {
    invoice_id: Uuid,
    tenant_id: Uuid,
    status: String,
    amount: Option<String>,
    provider_ref: Option<String>,
}

pub async fn platform_payment_webhook(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<ApiEnvelope<()>>> {
    let provider = validate_gateway_provider(&provider)?;
    let sig = headers
        .get("x-craftelist-signature")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::Unauthorized("Header signature webhook diperlukan".to_owned()))?;
    verify_webhook_signature(&state.config.webhook_signature_secret, &body, sig)?;

    let payload: PlatformWebhookPayload = serde_json::from_slice(&body)
        .map_err(|_| AppError::BadRequest("Payload webhook platform tidak valid".to_owned()))?;

    if payload.status.eq_ignore_ascii_case("PAID") {
        let invoice_id = payload.invoice_id;
        let tenant_id = payload.tenant_id;
        let provider_ref = payload.provider_ref;
        let supplied_amount = payload
            .amount
            .as_deref()
            .map(|a| parse_pos_dec("amount", a))
            .transpose()?;
        with_platform_webhook_tx(&state.pg, invoice_id, tenant_id, move |mut tx| async move {
            let cur: Option<(String, Uuid, Option<Uuid>, String, rust_decimal::Decimal)> =
                sqlx::query_as(
                    "SELECT status::text, subscription_id, plan_id, billing_cycle::text, amount \
                     FROM subscription_invoices \
                     WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
                )
                .bind(invoice_id)
                .bind(tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;

            if let Some((status, sub_id, inv_plan_id, billing_cycle, expected_amount)) = cur {
                verify_webhook_amount(expected_amount, supplied_amount)?;
                if status == "PENDING" {
                    let renewal_days = compute_renewal_days(&billing_cycle);
                    sqlx::query(
                        "UPDATE subscription_invoices \
                         SET status = 'PAID'::invoice_status, provider = $3, provider_ref = $4, paid_at = NOW() \
                         WHERE id = $1 AND tenant_id = $2",
                    )
                    .bind(invoice_id)
                    .bind(tenant_id)
                    .bind(&provider)
                    .bind(&provider_ref)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;

                    let updated_plan: Option<(Uuid,)> = sqlx::query_as(
                        "UPDATE tenant_subscriptions \
                         SET plan_id = COALESCE($3, plan_id), \
                             billing_cycle = $4::subscription_billing_cycle, \
                             status = 'ACTIVE'::subscription_status, \
                             billing_mode = 'PAID'::subscription_billing_mode, \
                             grace_until = NULL, \
                             current_period_end = GREATEST(COALESCE(current_period_end, NOW()), NOW()) + ($5::bigint * INTERVAL '1 day'), \
                             updated_at = NOW() \
                         WHERE id = $1 AND tenant_id = $2 \
                         RETURNING plan_id",
                    )
                    .bind(sub_id)
                    .bind(tenant_id)
                    .bind(inv_plan_id)
                    .bind(&billing_cycle)
                    .bind(renewal_days)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?;

                    let final_plan_id = updated_plan.map(|(p,)| p).or(inv_plan_id);
                    let wl_enabled: bool = if let Some(pid) = final_plan_id {
                        sqlx::query_scalar(
                            "SELECT white_label_enabled FROM subscription_plans WHERE id = $1",
                        )
                        .bind(pid)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(map_db_err)?
                        .unwrap_or(false)
                    } else {
                        false
                    };

                    sqlx::query(
                        "UPDATE tenants SET status = 'ACTIVE'::tenant_status, \
                         white_label_enabled = $2, updated_at = NOW() WHERE id = $1",
                    )
                    .bind(tenant_id)
                    .bind(wl_enabled)
                    .execute(&mut *tx)
                    .await
                    .map_err(map_db_err)?;

                    insert_billing_audit(
                        &mut tx,
                        tenant_id,
                        None,
                        "SUBSCRIPTION_INVOICE_PAID",
                        "subscription_invoices",
                        invoice_id,
                        serde_json::json!({
                            "provider": provider,
                            "provider_ref": provider_ref,
                            "plan_id": final_plan_id,
                            "billing_cycle": billing_cycle,
                            "renewal_days": renewal_days,
                            "amount": expected_amount.to_string(),
                        }),
                    )
                    .await?;
                }
            }
            Ok(((), tx))
        })
        .await?;
    }

    Ok(Json(ApiEnvelope::ok((), "Platform webhook diterima")))
}

pub async fn tenant_payment_webhook(
    State(state): State<AppState>,
    Path((webhook_token, provider)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<ApiEnvelope<()>>> {
    let provider = validate_gateway_provider(&provider)?;
    let creds = load_webhook_creds(&state, &webhook_token, &provider).await?;
    match provider.as_str() {
        "MIDTRANS" => handle_native_or_hmac_midtrans(&state, &creds, &headers, &body).await,
        "XENDIT" => handle_native_or_hmac_xendit(&state, &creds, &headers, &body).await,
        _ => {
            let sig = headers
                .get("x-craftelist-signature")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| AppError::Unauthorized("Header signature webhook diperlukan".to_owned()))?;
            verify_webhook_signature(&creds.webhook_secret, &body, sig)?;
            handle_custom_json_settlement(&state, &creds, &provider, &body).await
        }
    }
}
