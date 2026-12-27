use axum::extract::{Path, Query, State};
use axum::Json;
use craftelist_core::{calculate_channel_fee, ChannelFeeInput};
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::ROLE_OWNER;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::security::crypto::decrypt_secret;
use crate::services::payment_gateway_ping::{ping_provider_credentials, ConnectionPingResult};
use crate::services::payment_gateway_service::{
    build_webhook_path, generate_webhook_token_pair, insert_gateway_audit, map_gateway_db_err,
    parse_fee_bearer, parse_fee_mode, parse_nonneg_dec, validate_gateway_env,
    validate_gateway_provider, GatewayOverviewDto, GatewayWebhookLogDto,
    WebhookTokenRotationDto,
};
use crate::services::payment_gateway_slot_ops::{
    reset_slot_fees_in_tx, save_gateway_slot_in_tx, SaveGatewaySlotRequest,
};
use crate::services::payment_gateway_vault::{
    insert_gateway_log_in_tx, list_gateway_logs_in_tx, load_gateway_overview_in_tx,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ManualTransferToggleRequest {
    pub is_enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct SimulateFeeRequest {
    pub net_order_amount: String,
    pub fee_mode: String,
    pub flat_fee_amount: String,
    pub percent_fee_rate: String,
    pub include_ppn: bool,
    pub tax_rate_percent: String,
    pub fee_bearer: String,
    #[serde(default)]
    pub split_merchant_pct: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ListLogsQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub provider: Option<String>,
    pub direction: Option<String>,
}

pub fn build_rotation_dto(
    provider: String,
    environment: String,
    plain_token: String,
    key_version: i32,
) -> WebhookTokenRotationDto {
    let base = build_webhook_path(&plain_token, &provider);
    let (inq, not) = if provider == "ESPAY" {
        (Some(format!("{base}/inquiry")), Some(format!("{base}/notify")))
    } else {
        (None, None)
    };
    WebhookTokenRotationDto {
        provider,
        environment,
        webhook_token: plain_token,
        webhook_url_once: base,
        espay_inquiry_url_once: inq,
        espay_notify_url_once: not,
        key_version,
    }
}

pub async fn get_gateway_overview(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<GatewayOverviewDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let out = load_gateway_overview_in_tx(&mut tx, ctx.tenant_id).await?;
        Ok((out, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan 6 slot payment gateway & transfer manual")))
}

pub async fn save_gateway_slot(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((raw_prov, raw_env)): Path<(String, String)>,
    Json(req): Json<SaveGatewaySlotRequest>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&raw_prov)?;
    let environment = validate_gateway_env(&raw_env)?;
    let enc_key = state.config.data_encryption_key;
    let p_tx = provider.clone();
    let e_tx = environment.clone();
    let (cfg_id, plain_once, kv) =
        with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let saved = save_gateway_slot_in_tx(
                &mut tx, &enc_key, ctx.tenant_id, ctx.user.user_id, &p_tx, &e_tx, &req,
            )
            .await?;
            Ok((saved, tx))
        })
        .await?;

    let once_dto = plain_once.map(|tok| build_rotation_dto(provider.clone(), environment.clone(), tok, kv));
    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({
            "id": cfg_id,
            "provider": provider,
            "environment": environment,
            "key_version": kv,
            "webhook_once": once_dto,
        }),
        "Konfigurasi slot payment gateway berhasil disimpan",
    )))
}

pub async fn test_slot_connection(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((raw_prov, raw_env)): Path<(String, String)>,
) -> AppResult<Json<ApiEnvelope<ConnectionPingResult>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&raw_prov)?;
    let environment = validate_gateway_env(&raw_env)?;
    let p_tx = provider.clone();
    let e_tx = environment.clone();

    type GwPingRow = (Uuid, Option<String>, Option<Vec<u8>>, Option<Vec<u8>>);
    let found: Option<GwPingRow> =
        with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT id, merchant_id, encrypted_api_key, encrypted_signature_key
                 FROM tenant_payment_gateway_configs
                 WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider
                   AND environment = $3::gateway_environment AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id).bind(&p_tx).bind(&e_tx)
            .fetch_optional(&mut *tx).await.map_err(map_gateway_db_err)?;
            Ok((r, tx))
        })
        .await?;

    let (cfg_id, merchant_id, enc_api, enc_sig) = found.ok_or_else(|| {
        AppError::NotFound("Simpan konfigurasi slot terlebih dahulu sebelum Tes Koneksi".to_owned())
    })?;
    let key = &state.config.data_encryption_key;
    let dec_opt = |bytes: Option<Vec<u8>>| -> AppResult<Option<String>> {
        let Some(b) = bytes else { return Ok(None) };
        let s = std::str::from_utf8(&b).map_err(|_| AppError::Internal("ciphertext corrupt".to_owned()))?;
        Ok(Some(decrypt_secret(key, s)?))
    };
    let ping = ping_provider_credentials(
        &provider, &environment, merchant_id.as_deref(),
        dec_opt(enc_api)?.as_deref(), dec_opt(enc_sig)?.as_deref(),
    )
    .await?;

    let ping_tx = ping.clone();
    let p_log = provider.clone();
    let e_log = environment.clone();
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        sqlx::query(
            "UPDATE tenant_payment_gateway_configs
             SET last_tested_at = NOW(), last_test_status = $2,
                 last_test_latency_ms = $3, last_test_message = $4, updated_at = NOW()
             WHERE id = $1 AND tenant_id = $5",
        )
        .bind(cfg_id).bind(ping_tx.status).bind(ping_tx.latency_ms)
        .bind(&ping_tx.message).bind(ctx.tenant_id)
        .execute(&mut *tx).await.map_err(map_gateway_db_err)?;

        insert_gateway_log_in_tx(
            &mut tx, ctx.tenant_id, Some(cfg_id), &p_log, &e_log, "TEST_PING", "CONNECTION_PROBE",
            None, ping_tx.http_status, Some(ping_tx.latency_ms), Some(ping_tx.success), None,
            serde_json::json!({ "endpoint": ping_tx.endpoint_checked, "status": ping_tx.status }),
            if ping_tx.success { None } else { Some(ping_tx.message.as_str()) },
        )
        .await?;
        Ok(((), tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(ping, "Hasil pemeriksaan koneksi provider")))
}

pub async fn reset_slot_fees(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((raw_prov, raw_env)): Path<(String, String)>,
) -> AppResult<Json<ApiEnvelope<GatewayOverviewDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&raw_prov)?;
    let environment = validate_gateway_env(&raw_env)?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM tenant_payment_gateway_configs
             WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider
               AND environment = $3::gateway_environment AND deleted_at IS NULL",
        )
        .bind(ctx.tenant_id).bind(&provider).bind(&environment)
        .fetch_optional(&mut *tx).await.map_err(map_gateway_db_err)?;
        if let Some((cfg_id,)) = row {
            reset_slot_fees_in_tx(&mut tx, ctx.tenant_id, cfg_id, &provider).await?;
        }
        Ok((load_gateway_overview_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Tarif kanal dikembalikan ke default provider")))
}

pub async fn toggle_manual_transfer(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<ManualTransferToggleRequest>,
) -> AppResult<Json<ApiEnvelope<GatewayOverviewDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let updated = sqlx::query(
            "UPDATE payment_methods SET is_active = $2, updated_at = NOW()
             WHERE tenant_id = $1 AND deleted_at IS NULL
               AND channel_type IN ('MANUAL_TRANSFER', 'STATIC_QRIS')",
        )
        .bind(ctx.tenant_id).bind(req.is_enabled)
        .execute(&mut *tx).await.map_err(map_gateway_db_err)?;
        if updated.rows_affected() == 0 {
            return Err(AppError::validation(
                "manual_transfer",
                "Belum ada rekening Transfer Manual atau QRIS Statis di Master Data. Tambahkan terlebih dahulu di /masters?tab=payment-methods.",
            ));
        }
        Ok((load_gateway_overview_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Status Transfer Manual & QRIS Statis diperbarui")))
}

pub async fn simulate_gateway_fee(
    ctx: TenantContext,
    Json(req): Json<SimulateFeeRequest>,
) -> AppResult<Json<ApiEnvelope<craftelist_core::ChannelFeeBreakdown>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let net = parse_nonneg_dec("net_order_amount", &req.net_order_amount)?;
    let (_, mode) = parse_fee_mode(&req.fee_mode)?;
    let flat = parse_nonneg_dec("flat_fee_amount", &req.flat_fee_amount)?;
    let pct = parse_nonneg_dec("percent_fee_rate", &req.percent_fee_rate)?;
    let tax = parse_nonneg_dec("tax_rate_percent", &req.tax_rate_percent)?;
    let (_, bearer) = parse_fee_bearer(&req.fee_bearer)?;
    let split = match req.split_merchant_pct.as_deref() {
        Some(s) if !s.trim().is_empty() => parse_nonneg_dec("split_merchant_pct", s)?,
        _ => rust_decimal::Decimal::from(50),
    };
    let out = calculate_channel_fee(ChannelFeeInput {
        net_order_amount: net,
        fee_mode: mode,
        flat_fee_amount: flat,
        percent_fee_rate: pct,
        include_ppn: req.include_ppn,
        tax_rate_percent: tax,
        bearer,
        split_merchant_pct: split,
    })
    .map_err(|e| AppError::validation("fee", e.to_string()))?;
    Ok(Json(ApiEnvelope::ok(out, "Simulasi tarif gross-up server-authoritative")))
}

pub async fn list_gateway_logs(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListLogsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<GatewayWebhookLogDto>>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let prov = q.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(validate_gateway_provider).transpose()?;
    let dir = q.direction.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(|s| s.to_ascii_uppercase());
    let (items, total) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let res = list_gateway_logs_in_tx(&mut tx, ctx.tenant_id, prov.as_deref(), dir.as_deref(), page, per_page).await?;
        Ok((res, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 },
        "Riwayat log webhook & tes koneksi gateway",
    )))
}

pub async fn rotate_slot_webhook_token(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((raw_prov, raw_env)): Path<(String, String)>,
) -> AppResult<Json<ApiEnvelope<WebhookTokenRotationDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let provider = validate_gateway_provider(&raw_prov)?;
    let environment = validate_gateway_env(&raw_env)?;
    let (plain, hash) = generate_webhook_token_pair();
    let p_tx = provider.clone();
    let e_tx = environment.clone();
    let kv: i32 = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let row: Option<(Uuid, i32)> = sqlx::query_as(
            "UPDATE tenant_payment_gateway_configs
             SET webhook_token_hash = $4, key_version = key_version + 1, updated_at = NOW()
             WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider
               AND environment = $3::gateway_environment AND deleted_at IS NULL
             RETURNING id, key_version",
        )
        .bind(ctx.tenant_id).bind(&p_tx).bind(&e_tx).bind(&hash)
        .fetch_optional(&mut *tx).await.map_err(map_gateway_db_err)?;
        let (cfg_id, nkv) = row.ok_or_else(|| AppError::NotFound("Slot gateway belum dikonfigurasi".to_owned()))?;
        insert_gateway_audit(&mut tx, ctx.tenant_id, ctx.user.user_id, "GATEWAY_WEBHOOK_ROTATE", cfg_id, serde_json::json!({ "provider": p_tx, "environment": e_tx, "key_version": nkv })).await?;
        Ok((nkv, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(build_rotation_dto(provider, environment, plain, kv), "Webhook token berhasil dirotasi")))
}
