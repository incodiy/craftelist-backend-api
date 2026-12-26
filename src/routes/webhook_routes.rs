use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_platform_webhook_tx, with_tenant_tx, with_webhook_token_tx};
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::routes::order_dto::AddOrderPaymentRequest;
use crate::security::crypto::decrypt_secret;
use crate::services::billing_service::{
    compute_renewal_days, insert_billing_audit, verify_webhook_amount,
};
use crate::services::order_payment_service::{record_order_payment_in_tx, RecordPaymentParams};
use crate::services::payment_gateway_service::{
    hash_webhook_token, validate_gateway_provider, verify_webhook_signature,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};
use crate::AppState;

#[derive(Debug, Deserialize)]
struct PlatformWebhookPayload {
    invoice_id: Uuid,
    tenant_id: Uuid,
    status: String,
    amount: Option<String>,
    provider_ref: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TenantOrderWebhookPayload {
    order_id: Option<Uuid>,
    order_no: Option<String>,
    status: String,
    amount: Option<String>,
    payment_kind: Option<String>,
    provider_ref: Option<String>,
    event_id: Option<String>,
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
    let sig = headers
        .get("x-craftelist-signature")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::Unauthorized("Header signature webhook diperlukan".to_owned()))?;
    let token_hash = hash_webhook_token(&webhook_token);
    let token_hash_q = token_hash.clone();
    let provider_q = provider.clone();
    let found: Option<(Uuid, Option<Vec<u8>>)> =
        with_webhook_token_tx(&state.pg, &token_hash, move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT tenant_id, encrypted_webhook_secret FROM tenant_payment_gateway_configs \
                 WHERE webhook_token_hash = $1 AND provider = $2::payment_gateway_provider \
                   AND is_enabled = TRUE AND deleted_at IS NULL",
            )
            .bind(&token_hash_q)
            .bind(&provider_q)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        })
        .await?;

    let (tenant_id, enc_secret) = found.ok_or_else(|| {
        AppError::Unauthorized("Webhook token tidak valid atau sudah dirotasi".to_owned())
    })?;
    let enc_bytes = enc_secret.ok_or_else(|| {
        AppError::Unauthorized("Secret webhook tenant belum dikonfigurasi".to_owned())
    })?;
    let enc_str = std::str::from_utf8(&enc_bytes)
        .map_err(|_| AppError::Internal("encrypted webhook secret corrupt".to_owned()))?;
    let plain_secret = decrypt_secret(&state.config.data_encryption_key, enc_str)?;
    verify_webhook_signature(&plain_secret, &body, sig)?;

    // Idempotent order payment settlement (SP-03) scoped strictly to the verified tenant_id
    if let Ok(payload) = serde_json::from_slice::<TenantOrderWebhookPayload>(&body) {
        if matches!(
            payload.status.trim().to_ascii_uppercase().as_str(),
            "PAID" | "SETTLED" | "CAPTURED"
        ) {
            let idem_ref = payload
                .event_id
                .or(payload.provider_ref.clone())
                .unwrap_or_else(|| hash_webhook_token(&String::from_utf8_lossy(&body)));
            let idem_key = format!("webhook:{provider}:{idem_ref}");
            let amt_opt = payload
                .amount
                .as_deref()
                .map(|a| parse_pos_dec("amount", a))
                .transpose()?;
            let payment_kind = payload
                .payment_kind
                .unwrap_or_else(|| "FULL".to_owned())
                .trim()
                .to_ascii_uppercase();

            with_tenant_tx(&state.pg, tenant_id, Uuid::nil(), move |mut tx| async move {
                let ord: Option<(Uuid, rust_decimal::Decimal, rust_decimal::Decimal)> =
                    if let Some(oid) = payload.order_id {
                        sqlx::query_as(
                            "SELECT id, total_amount, paid_amount FROM orders \
                             WHERE tenant_id=$1 AND id=$2 LIMIT 1",
                        )
                        .bind(tenant_id)
                        .bind(oid)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(map_db_err)?
                    } else if let Some(ref ono) = payload.order_no {
                        sqlx::query_as(
                            "SELECT id, total_amount, paid_amount FROM orders \
                             WHERE tenant_id=$1 AND order_no=$2 LIMIT 1",
                        )
                        .bind(tenant_id)
                        .bind(ono)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(map_db_err)?
                    } else {
                        None
                    };

                if let Some((order_id, total, paid)) = ord {
                    let balance = (total - paid).max(rust_decimal::Decimal::ZERO);
                    let settle_amt = amt_opt.unwrap_or(balance);
                    if settle_amt > rust_decimal::Decimal::ZERO {
                        let pm: Option<(Uuid,)> = sqlx::query_as(
                            "SELECT id FROM payment_methods \
                             WHERE tenant_id=$1 AND deleted_at IS NULL AND is_active=TRUE \
                             ORDER BY (channel_type IN ('DYNAMIC_QRIS','VIRTUAL_ACCOUNT','EWALLET')) DESC, \
                                      created_at ASC LIMIT 1",
                        )
                        .bind(tenant_id)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(map_db_err)?;

                        if let Some((pm_id,)) = pm {
                            let req = AddOrderPaymentRequest {
                                payment_method_id: pm_id,
                                payment_kind,
                                amount: settle_amt.to_string(),
                                proof_asset_id: None,
                            };
                            let _ = record_order_payment_in_tx(
                                &mut tx,
                                RecordPaymentParams {
                                    tenant_id,
                                    user_id: Uuid::nil(),
                                    order_id,
                                    idem_key: &idem_key,
                                    req: &req,
                                    amount: settle_amt,
                                    force_auto_verified: true,
                                },
                            )
                            .await?;
                        }
                    }
                }
                Ok(((), tx))
            })
            .await?;
        }
    }

    Ok(Json(ApiEnvelope::ok((), "Tenant webhook diterima")))
}
