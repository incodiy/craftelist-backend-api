use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_platform_webhook_tx, with_webhook_token_tx};
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::security::crypto::decrypt_secret;
use crate::services::payment_gateway_service::{
    hash_webhook_token, validate_gateway_provider, verify_webhook_signature,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
struct PlatformWebhookPayload {
    invoice_id: Uuid,
    tenant_id: Uuid,
    status: String,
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
        with_platform_webhook_tx(&state.pg, invoice_id, tenant_id, move |mut tx| async move {
            let cur: Option<(String, Uuid)> = sqlx::query_as(
                "SELECT status::text, subscription_id FROM subscription_invoices \
                 WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
            )
            .bind(invoice_id)
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await?;

            if let Some((status, sub_id)) = cur {
                if status != "PAID" {
                    sqlx::query(
                        "UPDATE subscription_invoices \
                         SET status = 'PAID'::invoice_status, provider = $3, provider_ref = $4, paid_at = NOW() \
                         WHERE id = $1 AND tenant_id = $2",
                    )
                    .bind(invoice_id)
                    .bind(tenant_id)
                    .bind(&provider)
                    .bind(provider_ref)
                    .execute(&mut *tx)
                    .await?;

                    sqlx::query(
                        "UPDATE tenant_subscriptions \
                         SET status = 'ACTIVE'::subscription_status, billing_mode = 'PAID'::subscription_billing_mode, \
                             current_period_end = COALESCE(current_period_end, NOW()) + INTERVAL '30 days', updated_at = NOW() \
                         WHERE id = $1 AND tenant_id = $2",
                    )
                    .bind(sub_id)
                    .bind(tenant_id)
                    .execute(&mut *tx)
                    .await?;

                    sqlx::query(
                        "UPDATE tenants SET status = 'ACTIVE'::tenant_status, updated_at = NOW() WHERE id = $1",
                    )
                    .bind(tenant_id)
                    .execute(&mut *tx)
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
    let found: Option<(Uuid, Option<Vec<u8>>)> =
        with_webhook_token_tx(&state.pg, &token_hash, move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT tenant_id, encrypted_webhook_secret FROM tenant_payment_gateway_configs \
                 WHERE webhook_token_hash = $1 AND provider = $2::payment_gateway_provider \
                   AND is_enabled = TRUE AND deleted_at IS NULL",
            )
            .bind(&token_hash_q)
            .bind(&provider)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        })
        .await?;

    let (_tenant_id, enc_secret) = found.ok_or_else(|| {
        AppError::Unauthorized("Webhook token tidak valid atau sudah dirotasi".to_owned())
    })?;
    let enc_bytes = enc_secret.ok_or_else(|| {
        AppError::Unauthorized("Secret webhook tenant belum dikonfigurasi".to_owned())
    })?;
    let enc_str = std::str::from_utf8(&enc_bytes)
        .map_err(|_| AppError::Internal("encrypted webhook secret corrupt".to_owned()))?;
    let plain_secret = decrypt_secret(&state.config.data_encryption_key, enc_str)?;
    verify_webhook_signature(&plain_secret, &body, sig)?;

    Ok(Json(ApiEnvelope::ok((), "Tenant webhook diterima")))
}
