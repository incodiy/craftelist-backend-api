use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::ROLE_OWNER;
use crate::response::ApiEnvelope;
use crate::security::crypto::encrypt_secret;
use crate::services::payment_gateway_service::{
    build_webhook_path, generate_webhook_token_pair, insert_gateway_audit, map_gateway_db_err,
    validate_gateway_provider, validate_gateway_secret, PaymentGatewayMetadataDto,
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

#[derive(Debug, Deserialize)]
pub struct RotateWebhookRequest {
    pub provider: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ToggleGatewayRequest {
    pub is_enabled: bool,
}

type GwMetaRow = (String, bool, String, i32, bool, bool, DateTime<Utc>);

fn map_gw(r: GwMetaRow) -> PaymentGatewayMetadataDto {
    PaymentGatewayMetadataDto {
        provider: r.0,
        is_enabled: r.1,
        kyc_status: r.2,
        key_version: r.3,
        has_api_key: r.4,
        has_webhook_secret: r.5,
        updated_at: r.6,
    }
}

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
                   (encrypted_api_key IS NOT NULL), (encrypted_webhook_secret IS NOT NULL), updated_at \
                 FROM tenant_payment_gateway_configs \
                 WHERE tenant_id = $1 AND deleted_at IS NULL \
                 ORDER BY updated_at DESC LIMIT 1",
            )
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_gateway_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(
        row.map(map_gw),
        "Metadata payment gateway",
    )))
}

pub async fn list_gateway_configs(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<PaymentGatewayMetadataDto>>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let rows: Vec<GwMetaRow> = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT provider::text, is_enabled, kyc_status::text, key_version, \
                   (encrypted_api_key IS NOT NULL), (encrypted_webhook_secret IS NOT NULL), updated_at \
                 FROM tenant_payment_gateway_configs \
                 WHERE tenant_id = $1 AND deleted_at IS NULL \
                 ORDER BY provider ASC",
            )
            .bind(ctx.tenant_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_gateway_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(
        rows.into_iter().map(map_gw).collect(),
        "Daftar konfigurasi payment gateway",
    )))
}

pub async fn upsert_gateway_config(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertGatewayRequest>,
) -> AppResult<Json<ApiEnvelope<WebhookTokenRotationDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&req.provider)?;
    let api_key = validate_gateway_secret("api_key", &req.api_key)?;
    let webhook_secret = validate_gateway_secret("webhook_secret", &req.webhook_secret)?;

    let key_bytes = &state.config.data_encryption_key;
    let enc_api = encrypt_secret(key_bytes, &api_key)?;
    let enc_wh = encrypt_secret(key_bytes, &webhook_secret)?;
    let (plain_token, token_hash) = generate_webhook_token_pair();
    let cfg_id = Uuid::now_v7();
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;
    let prov_tx = provider.clone();

    let key_version: i32 = with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
        let (saved_id, kv): (Uuid, i32) = sqlx::query_as(
            "INSERT INTO tenant_payment_gateway_configs \
               (id, tenant_id, provider, is_enabled, webhook_token_hash, encrypted_api_key, encrypted_webhook_secret, key_nonce, key_version, deleted_at) \
             VALUES ($1, $2, $3::payment_gateway_provider, $4, $5, $6, $7, $8, 1, NULL) \
             ON CONFLICT (tenant_id, provider) DO UPDATE SET \
               is_enabled = EXCLUDED.is_enabled, \
               webhook_token_hash = EXCLUDED.webhook_token_hash, \
               encrypted_api_key = EXCLUDED.encrypted_api_key, \
               encrypted_webhook_secret = EXCLUDED.encrypted_webhook_secret, \
               key_nonce = EXCLUDED.key_nonce, \
               key_version = tenant_payment_gateway_configs.key_version + 1, \
               deleted_at = NULL, \
               updated_at = NOW() \
             RETURNING id, key_version",
        )
        .bind(cfg_id)
        .bind(tenant_id)
        .bind(&prov_tx)
        .bind(req.is_enabled)
        .bind(&token_hash)
        .bind(enc_api.as_bytes())
        .bind(enc_wh.as_bytes())
        .bind(b"embedded_v1".as_slice())
        .fetch_one(&mut *tx)
        .await
        .map_err(map_gateway_db_err)?;

        insert_gateway_audit(
            &mut tx,
            tenant_id,
            actor_id,
            "GATEWAY_CONFIG_UPSERT",
            saved_id,
            serde_json::json!({
                "provider": prov_tx,
                "is_enabled": req.is_enabled,
                "key_version": kv,
            }),
        )
        .await?;
        Ok((kv, tx))
    })
    .await?;

    let webhook_url_once = build_webhook_path(&plain_token, &provider);
    Ok(Json(ApiEnvelope::ok(
        WebhookTokenRotationDto {
            provider,
            webhook_token: plain_token,
            webhook_url_once,
            key_version,
        },
        "Konfigurasi gateway disimpan; simpan token & URL webhook ini karena hanya ditampilkan sekali",
    )))
}

pub async fn rotate_webhook_token(
    State(state): State<AppState>,
    ctx: TenantContext,
    body: Bytes,
) -> AppResult<Json<ApiEnvelope<WebhookTokenRotationDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let requested_provider: Option<String> = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        let parsed: RotateWebhookRequest = serde_json::from_slice(&body)
            .map_err(|_| AppError::BadRequest("Body JSON rotasi webhook tidak valid".to_owned()))?;
        match parsed.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(validate_gateway_provider(raw)?),
            None => None,
        }
    };

    let (plain_token, token_hash) = generate_webhook_token_pair();
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;

    let (provider, key_version): (String, i32) =
        with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
            let target_row: Option<(Uuid, String)> = match requested_provider {
                Some(ref prov) => sqlx::query_as(
                    "SELECT id, provider::text FROM tenant_payment_gateway_configs \
                     WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider \
                       AND deleted_at IS NULL FOR UPDATE",
                )
                .bind(tenant_id)
                .bind(prov)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_gateway_db_err)?,
                None => {
                    let active: Vec<(Uuid, String)> = sqlx::query_as(
                        "SELECT id, provider::text FROM tenant_payment_gateway_configs \
                         WHERE tenant_id = $1 AND deleted_at IS NULL \
                         ORDER BY provider ASC FOR UPDATE",
                    )
                    .bind(tenant_id)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(map_gateway_db_err)?;
                    if active.len() > 1 {
                        return Err(AppError::validation(
                            "provider",
                            "Lebih dari satu provider aktif. Tentukan provider (XENDIT atau MIDTRANS) yang ingin dirotasi.",
                        ));
                    }
                    active.into_iter().next()
                }
            };

            let (cfg_id, prov_name) = target_row.ok_or_else(|| {
                AppError::NotFound("Konfigurasi gateway tidak ditemukan".to_owned())
            })?;

            let (kv,): (i32,) = sqlx::query_as(
                "UPDATE tenant_payment_gateway_configs SET \
                   webhook_token_hash = $2, key_version = key_version + 1, updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $3 AND deleted_at IS NULL \
                 RETURNING key_version",
            )
            .bind(cfg_id)
            .bind(&token_hash)
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_gateway_db_err)?;

            insert_gateway_audit(
                &mut tx,
                tenant_id,
                actor_id,
                "GATEWAY_WEBHOOK_ROTATE",
                cfg_id,
                serde_json::json!({
                    "provider": prov_name,
                    "key_version": kv,
                }),
            )
            .await?;

            Ok(((prov_name, kv), tx))
        })
        .await?;

    let webhook_url_once = build_webhook_path(&plain_token, &provider);
    Ok(Json(ApiEnvelope::ok(
        WebhookTokenRotationDto {
            provider,
            webhook_token: plain_token,
            webhook_url_once,
            key_version,
        },
        "Webhook token berhasil dirotasi",
    )))
}

pub async fn toggle_gateway_provider(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(raw_provider): Path<String>,
    Json(req): Json<ToggleGatewayRequest>,
) -> AppResult<Json<ApiEnvelope<PaymentGatewayMetadataDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&raw_provider)?;
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;

    let row: (Uuid, GwMetaRow) =
        with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
            let updated: Option<(Uuid, String, bool, String, i32, bool, bool, DateTime<Utc>)> =
                sqlx::query_as(
                    "UPDATE tenant_payment_gateway_configs SET is_enabled = $3, updated_at = NOW() \
                     WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider \
                       AND deleted_at IS NULL \
                     RETURNING id, provider::text, is_enabled, kyc_status::text, key_version, \
                       (encrypted_api_key IS NOT NULL), (encrypted_webhook_secret IS NOT NULL), updated_at",
                )
                .bind(tenant_id)
                .bind(&provider)
                .bind(req.is_enabled)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_gateway_db_err)?;
            let u = updated.ok_or_else(|| {
                AppError::NotFound("Konfigurasi provider tidak ditemukan".to_owned())
            })?;
            insert_gateway_audit(
                &mut tx,
                tenant_id,
                actor_id,
                "GATEWAY_CONFIG_TOGGLE",
                u.0,
                serde_json::json!({
                    "provider": u.1,
                    "is_enabled": u.2,
                }),
            )
            .await?;
            Ok(((u.0, (u.1, u.2, u.3, u.4, u.5, u.6, u.7)), tx))
        })
        .await?;

    Ok(Json(ApiEnvelope::ok(
        map_gw(row.1),
        "Status provider payment gateway diperbarui",
    )))
}

pub async fn delete_gateway_provider(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(raw_provider): Path<String>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&raw_provider)?;
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;

    with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
        let deleted: Option<(Uuid,)> = sqlx::query_as(
            "UPDATE tenant_payment_gateway_configs \
             SET is_enabled = FALSE, deleted_at = NOW(), updated_at = NOW() \
             WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider \
               AND deleted_at IS NULL \
             RETURNING id",
        )
        .bind(tenant_id)
        .bind(&provider)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_gateway_db_err)?;
        let (cfg_id,) = deleted.ok_or_else(|| {
            AppError::NotFound("Konfigurasi provider tidak ditemukan".to_owned())
        })?;
        insert_gateway_audit(
            &mut tx,
            tenant_id,
            actor_id,
            "GATEWAY_CONFIG_DELETE",
            cfg_id,
            serde_json::json!({ "provider": provider }),
        )
        .await?;
        Ok(((), tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok((), "Provider payment gateway diputuskan")))
}
