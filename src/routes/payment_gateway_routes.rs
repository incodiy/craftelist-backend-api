use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::ROLE_OWNER;
use crate::response::ApiEnvelope;
use crate::routes::payment_gateway_v2_routes::{
    build_rotation_dto, get_gateway_overview, list_gateway_logs, reset_slot_fees,
    rotate_slot_webhook_token, save_gateway_slot, simulate_gateway_fee, test_slot_connection,
    toggle_manual_transfer,
};
use crate::services::payment_gateway_service::{
    generate_webhook_token_pair, insert_gateway_audit, map_gateway_db_err, validate_gateway_env,
    validate_gateway_provider, PaymentGatewayMetadataDto, WebhookTokenRotationDto,
};
use crate::services::payment_gateway_slot_ops::{save_gateway_slot_in_tx, SaveGatewaySlotRequest};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/settings/payment-gateway", get(get_gateway_config).put(upsert_gateway_config))
        .route("/api/v1/settings/payment-gateway/overview", get(get_gateway_overview))
        .route("/api/v1/settings/payment-gateway/providers", get(list_gateway_configs))
        .route("/api/v1/settings/payment-gateway/manual-transfer", patch(toggle_manual_transfer))
        .route("/api/v1/settings/payment-gateway/simulate-fee", post(simulate_gateway_fee))
        .route("/api/v1/settings/payment-gateway/logs", get(list_gateway_logs))
        .route("/api/v1/settings/payment-gateway/rotate-webhook-token", post(rotate_webhook_token))
        .route("/api/v1/settings/payment-gateway/slots/{provider}/{environment}", put(save_gateway_slot))
        .route("/api/v1/settings/payment-gateway/slots/{provider}/{environment}/test-connection", post(test_slot_connection))
        .route("/api/v1/settings/payment-gateway/slots/{provider}/{environment}/reset-fees", post(reset_slot_fees))
        .route("/api/v1/settings/payment-gateway/slots/{provider}/{environment}/rotate-webhook-token", post(rotate_slot_webhook_token))
        .route("/api/v1/settings/payment-gateway/{provider}", patch(toggle_gateway_provider).delete(delete_gateway_provider))
}

#[derive(Debug, Deserialize)]
pub struct UpsertGatewayRequest {
    pub provider: String,
    pub is_enabled: bool,
    pub api_key: String,
    pub webhook_secret: String,
    #[serde(default)]
    pub environment: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RotateWebhookRequest {
    pub provider: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ToggleGatewayRequest {
    pub is_enabled: bool,
}

type GwMetaRow = (String, String, bool, bool, String, i32, bool, bool, DateTime<Utc>);

fn map_gw(r: GwMetaRow) -> PaymentGatewayMetadataDto {
    PaymentGatewayMetadataDto {
        provider: r.0,
        environment: r.1,
        is_enabled: r.2,
        is_active_primary: r.3,
        kyc_status: r.4,
        key_version: r.5,
        has_api_key: r.6,
        has_webhook_secret: r.7,
        updated_at: r.8,
    }
}

pub async fn get_gateway_config(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Option<PaymentGatewayMetadataDto>>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let row: Option<GwMetaRow> = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let r = sqlx::query_as(
            "SELECT provider::text, environment::text, is_enabled, is_active_primary, kyc_status::text, key_version,
                    (encrypted_api_key IS NOT NULL), (encrypted_webhook_secret IS NOT NULL), updated_at
             FROM tenant_payment_gateway_configs
             WHERE tenant_id = $1 AND deleted_at IS NULL
             ORDER BY is_active_primary DESC, updated_at DESC LIMIT 1",
        )
        .bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_gateway_db_err)?;
        Ok((r, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(row.map(map_gw), "Metadata payment gateway")))
}

pub async fn list_gateway_configs(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<PaymentGatewayMetadataDto>>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let rows: Vec<GwMetaRow> = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let r = sqlx::query_as(
            "SELECT provider::text, environment::text, is_enabled, is_active_primary, kyc_status::text, key_version,
                    (encrypted_api_key IS NOT NULL), (encrypted_webhook_secret IS NOT NULL), updated_at
             FROM tenant_payment_gateway_configs
             WHERE tenant_id = $1 AND deleted_at IS NULL
             ORDER BY provider ASC, environment ASC",
        )
        .bind(ctx.tenant_id).fetch_all(&mut *tx).await.map_err(map_gateway_db_err)?;
        Ok((r, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(rows.into_iter().map(map_gw).collect(), "Daftar konfigurasi payment gateway")))
}

pub async fn upsert_gateway_config(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertGatewayRequest>,
) -> AppResult<Json<ApiEnvelope<WebhookTokenRotationDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&req.provider)?;
    let environment = validate_gateway_env(req.environment.as_deref().unwrap_or("SANDBOX"))?;
    let enc_key = state.config.data_encryption_key;
    let slot_req = SaveGatewaySlotRequest {
        is_enabled: req.is_enabled,
        set_as_primary: Some(req.is_enabled),
        checkout_mode: None,
        merchant_id: None,
        public_client_key: None,
        api_key: Some(req.api_key),
        webhook_secret: Some(req.webhook_secret),
        signature_key: None,
        callback_password: None,
        fee_bearer: None,
        fee_split_merchant_pct: None,
        fee_tax_rate_percent: None,
        expiry_minutes: None,
        auto_confirm_order: None,
        channels: None,
    };
    let (plain, hash) = generate_webhook_token_pair();
    let p_tx = provider.clone();
    let e_tx = environment.clone();
    let kv: i32 = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let (cid, _, kv) = save_gateway_slot_in_tx(&mut tx, &enc_key, ctx.tenant_id, ctx.user.user_id, &p_tx, &e_tx, &slot_req).await?;
        sqlx::query("UPDATE tenant_payment_gateway_configs SET webhook_token_hash = $2 WHERE id = $1 AND tenant_id = $3")
            .bind(cid).bind(&hash).bind(ctx.tenant_id).execute(&mut *tx).await.map_err(map_gateway_db_err)?;
        Ok((kv, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(build_rotation_dto(provider, environment, plain, kv), "Konfigurasi gateway disimpan")))
}

pub async fn rotate_webhook_token(
    State(state): State<AppState>,
    ctx: TenantContext,
    body: Bytes,
) -> AppResult<Json<ApiEnvelope<WebhookTokenRotationDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let parsed: RotateWebhookRequest = if body.iter().all(|b| b.is_ascii_whitespace()) {
        RotateWebhookRequest { provider: None, environment: None }
    } else {
        serde_json::from_slice(&body).map_err(|_| AppError::BadRequest("Body JSON tidak valid".to_owned()))?
    };
    let req_prov = parsed.provider.as_deref().map(validate_gateway_provider).transpose()?;
    let req_env = parsed.environment.as_deref().map(validate_gateway_env).transpose()?;
    let (plain, hash) = generate_webhook_token_pair();
    let (prov, env, kv) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT id, provider::text, environment::text FROM tenant_payment_gateway_configs
             WHERE tenant_id = $1 AND deleted_at IS NULL
               AND ($2::text IS NULL OR provider::text = $2)
               AND ($3::text IS NULL OR environment::text = $3)
             ORDER BY is_active_primary DESC, provider ASC FOR UPDATE",
        )
        .bind(ctx.tenant_id).bind(&req_prov).bind(&req_env)
        .fetch_all(&mut *tx).await.map_err(map_gateway_db_err)?;
        let Some((cid, pn, en)) = rows.into_iter().next() else {
            return Err(AppError::NotFound("Konfigurasi gateway tidak ditemukan".to_owned()));
        };
        let (nkv,): (i32,) = sqlx::query_as(
            "UPDATE tenant_payment_gateway_configs SET webhook_token_hash = $2, key_version = key_version + 1, updated_at = NOW()
             WHERE id = $1 AND tenant_id = $3 RETURNING key_version",
        )
        .bind(cid).bind(&hash).bind(ctx.tenant_id).fetch_one(&mut *tx).await.map_err(map_gateway_db_err)?;
        insert_gateway_audit(&mut tx, ctx.tenant_id, ctx.user.user_id, "GATEWAY_WEBHOOK_ROTATE", cid, serde_json::json!({ "provider": pn, "environment": en, "key_version": nkv })).await?;
        Ok(((pn, en, nkv), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(build_rotation_dto(prov, env, plain, kv), "Webhook token berhasil dirotasi")))
}

pub async fn toggle_gateway_provider(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(raw_provider): Path<String>,
    Json(req): Json<ToggleGatewayRequest>,
) -> AppResult<Json<ApiEnvelope<PaymentGatewayMetadataDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&raw_provider)?;
    let row: GwMetaRow = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        type GwUpsertRow = (Uuid, String, String, bool, bool, String, i32, bool, bool, DateTime<Utc>);
        let u: Option<GwUpsertRow> = sqlx::query_as(
            "UPDATE tenant_payment_gateway_configs SET is_enabled = $3, updated_at = NOW()
             WHERE id = (SELECT id FROM tenant_payment_gateway_configs WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider AND deleted_at IS NULL ORDER BY is_active_primary DESC, updated_at DESC LIMIT 1)
             RETURNING id, provider::text, environment::text, is_enabled, is_active_primary, kyc_status::text, key_version,
                       (encrypted_api_key IS NOT NULL), (encrypted_webhook_secret IS NOT NULL), updated_at",
        )
        .bind(ctx.tenant_id).bind(&provider).bind(req.is_enabled)
        .fetch_optional(&mut *tx).await.map_err(map_gateway_db_err)?;
        let r = u.ok_or_else(|| AppError::NotFound("Konfigurasi provider tidak ditemukan".to_owned()))?;
        insert_gateway_audit(&mut tx, ctx.tenant_id, ctx.user.user_id, "GATEWAY_CONFIG_TOGGLE", r.0, serde_json::json!({ "provider": r.1, "is_enabled": r.3 })).await?;
        Ok(((r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8, r.9), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(map_gw(row), "Status provider payment gateway diperbarui")))
}

pub async fn delete_gateway_provider(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(raw_provider): Path<String>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&raw_provider)?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let deleted: Vec<(Uuid,)> = sqlx::query_as(
            "UPDATE tenant_payment_gateway_configs SET is_enabled = FALSE, is_active_primary = FALSE, deleted_at = NOW(), updated_at = NOW()
             WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider AND deleted_at IS NULL
             RETURNING id",
        )
        .bind(ctx.tenant_id).bind(&provider).fetch_all(&mut *tx).await.map_err(map_gateway_db_err)?;
        if deleted.is_empty() {
            return Err(AppError::NotFound("Konfigurasi provider tidak ditemukan".to_owned()));
        }
        for (cid,) in deleted {
            insert_gateway_audit(&mut tx, ctx.tenant_id, ctx.user.user_id, "GATEWAY_CONFIG_DELETE", cid, serde_json::json!({ "provider": provider })).await?;
        }
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Provider payment gateway diputuskan")))
}
