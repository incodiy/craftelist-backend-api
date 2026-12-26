use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::ROLE_OWNER;
use crate::response::ApiEnvelope;
use crate::security::crypto::encrypt_secret;
use crate::services::payment_gateway_service::{
    generate_webhook_token_pair, validate_gateway_provider, PaymentGatewayMetadataDto,
    WebhookTokenRotationDto,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct UpsertGatewayRequest {
    pub provider: String,
    pub is_enabled: bool,
    pub api_key: String,
    pub webhook_secret: String,
}

type GwMetaRow = (String, bool, String, i32, bool, bool);

pub async fn get_gateway_config(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Option<PaymentGatewayMetadataDto>>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let row: Option<GwMetaRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT provider::text, is_enabled, kyc_status::text, key_version, \
                   (encrypted_api_key IS NOT NULL), (encrypted_webhook_secret IS NOT NULL) \
                 FROM tenant_payment_gateway_configs \
                 WHERE tenant_id = $1 AND deleted_at IS NULL \
                 ORDER BY updated_at DESC LIMIT 1",
            )
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    let dto = row.map(|r| PaymentGatewayMetadataDto {
        provider: r.0,
        is_enabled: r.1,
        kyc_status: r.2,
        key_version: r.3,
        has_api_key: r.4,
        has_webhook_secret: r.5,
    });
    Ok(Json(ApiEnvelope::ok(dto, "Metadata payment gateway")))
}

pub async fn upsert_gateway_config(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertGatewayRequest>,
) -> AppResult<Json<ApiEnvelope<WebhookTokenRotationDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&req.provider)?;
    if req.api_key.trim().is_empty() || req.webhook_secret.trim().is_empty() {
        return Err(AppError::validation(
            "api_key",
            "API key dan webhook secret wajib diisi",
        ));
    }
    let key_bytes = &state.config.data_encryption_key;
    let enc_api = encrypt_secret(key_bytes, req.api_key.trim())?;
    let enc_wh = encrypt_secret(key_bytes, req.webhook_secret.trim())?;
    let (plain_token, token_hash) = generate_webhook_token_pair();
    let cfg_id = Uuid::now_v7();

    let key_version: i32 = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r: (i32,) = sqlx::query_as(
                "INSERT INTO tenant_payment_gateway_configs \
                   (id, tenant_id, provider, is_enabled, webhook_token_hash, encrypted_api_key, encrypted_webhook_secret, key_nonce, key_version) \
                 VALUES ($1, $2, $3::payment_gateway_provider, $4, $5, $6, $7, $8, 1) \
                 ON CONFLICT (tenant_id, provider) DO UPDATE SET \
                   is_enabled = EXCLUDED.is_enabled, \
                   webhook_token_hash = EXCLUDED.webhook_token_hash, \
                   encrypted_api_key = EXCLUDED.encrypted_api_key, \
                   encrypted_webhook_secret = EXCLUDED.encrypted_webhook_secret, \
                   key_nonce = EXCLUDED.key_nonce, \
                   key_version = tenant_payment_gateway_configs.key_version + 1, \
                   updated_at = NOW() \
                 RETURNING key_version",
            )
            .bind(cfg_id)
            .bind(ctx.tenant_id)
            .bind(&provider)
            .bind(req.is_enabled)
            .bind(&token_hash)
            .bind(enc_api.as_bytes())
            .bind(enc_wh.as_bytes())
            .bind(b"embedded_v1".as_slice())
            .fetch_one(&mut *tx)
            .await?;
            Ok((r.0, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        WebhookTokenRotationDto {
            webhook_token: plain_token,
            key_version,
        },
        "Konfigurasi gateway disimpan; simpan webhook_token ini karena hanya ditampilkan sekali",
    )))
}

pub async fn rotate_webhook_token(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<WebhookTokenRotationDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let (plain_token, token_hash) = generate_webhook_token_pair();
    let row: Option<(i32,)> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "UPDATE tenant_payment_gateway_configs SET \
                   webhook_token_hash = $2, key_version = key_version + 1, updated_at = NOW() \
                 WHERE tenant_id = $1 AND deleted_at IS NULL \
                 RETURNING key_version",
            )
            .bind(ctx.tenant_id)
            .bind(&token_hash)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    let (key_version,) =
        row.ok_or_else(|| AppError::NotFound("Konfigurasi gateway tidak ditemukan".to_owned()))?;
    Ok(Json(ApiEnvelope::ok(
        WebhookTokenRotationDto {
            webhook_token: plain_token,
            key_version,
        },
        "Webhook token berhasil dirotasi",
    )))
}
