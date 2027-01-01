use chrono::{DateTime, Utc};
use craftelist_core::{default_channel_rules, provider_endpoints};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::payment_gateway_service::{
    map_gateway_db_err, ChannelRuleDto, EndpointInfoDto, GatewayOverviewDto, GatewaySlotDto,
    GatewayWebhookLogDto, ManualTransferMethodDto, ManualTransferStatusDto, VALID_GATEWAY_ENVS,
    VALID_GATEWAY_PROVIDERS,
};

#[derive(Debug, sqlx::FromRow)]
struct SlotRow {
    id: Uuid,
    provider: String,
    environment: String,
    is_enabled: bool,
    is_active_primary: bool,
    kyc_status: String,
    key_version: i32,
    checkout_mode: String,
    merchant_id: Option<String>,
    public_client_key: Option<String>,
    has_api_key: bool,
    has_webhook_secret: bool,
    has_signature_key: bool,
    has_callback_password: bool,
    api_key_hint: Option<String>,
    webhook_secret_hint: Option<String>,
    signature_key_hint: Option<String>,
    callback_password_hint: Option<String>,
    fee_bearer: String,
    fee_split_merchant_pct: Decimal,
    fee_tax_rate_percent: Decimal,
    expiry_minutes: i32,
    auto_confirm_order: bool,
    last_tested_at: Option<DateTime<Utc>>,
    last_test_status: Option<String>,
    last_test_latency_ms: Option<i32>,
    last_test_message: Option<String>,
    updated_at: DateTime<Utc>,
}

type ChannelRow = (
    Uuid,
    String,
    String,
    String,
    bool,
    String,
    Decimal,
    Decimal,
    bool,
    Option<Uuid>,
    i32,
);

fn map_endpoints(provider: &str, env: &str) -> Vec<EndpointInfoDto> {
    provider_endpoints(provider, env)
        .into_iter()
        .map(|e| EndpointInfoDto {
            label: e.label.to_owned(),
            url: e.url.to_owned(),
        })
        .collect()
}

pub fn default_channel_dtos(provider: &str) -> Vec<ChannelRuleDto> {
    default_channel_rules(provider)
        .into_iter()
        .map(|c| ChannelRuleDto {
            channel_code: c.channel_code,
            label: c.label,
            category: c.category,
            is_enabled: c.default_enabled,
            fee_mode: match c.fee_mode {
                craftelist_core::FeeCalcMode::Flat => "FLAT".to_owned(),
                craftelist_core::FeeCalcMode::Percent => "PERCENT".to_owned(),
                craftelist_core::FeeCalcMode::Mixed => "MIXED".to_owned(),
            },
            flat_fee_amount: c.flat_fee_amount.round_dp(0).to_string(),
            percent_fee_rate: c.percent_fee_rate.normalize().to_string(),
            include_ppn: c.include_ppn,
            payment_method_id: None,
            sort_order: c.sort_order,
        })
        .collect()
}

pub async fn load_gateway_overview_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<GatewayOverviewDto> {
    let rows: Vec<SlotRow> = sqlx::query_as(
        "SELECT id, provider::text AS provider, environment::text AS environment,
                is_enabled, is_active_primary, kyc_status::text AS kyc_status,
                key_version, checkout_mode::text AS checkout_mode, merchant_id, public_client_key,
                (encrypted_api_key IS NOT NULL) AS has_api_key,
                (encrypted_webhook_secret IS NOT NULL) AS has_webhook_secret,
                (encrypted_signature_key IS NOT NULL) AS has_signature_key,
                (encrypted_callback_password IS NOT NULL) AS has_callback_password,
                api_key_hint, webhook_secret_hint, signature_key_hint, callback_password_hint,
                fee_bearer::text AS fee_bearer, fee_split_merchant_pct, fee_tax_rate_percent,
                expiry_minutes, auto_confirm_order, last_tested_at, last_test_status,
                last_test_latency_ms, last_test_message, updated_at
         FROM tenant_payment_gateway_configs
         WHERE tenant_id = $1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_gateway_db_err)?;

    let ch_rows: Vec<ChannelRow> = sqlx::query_as(
        "SELECT gateway_config_id, channel_code, label, category, is_enabled, fee_mode::text,
                flat_fee_amount, percent_fee_rate, include_ppn, payment_method_id, sort_order
         FROM tenant_gateway_channel_configs
         WHERE tenant_id = $1
         ORDER BY sort_order ASC, channel_code ASC",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_gateway_db_err)?;

    type ManualPmRow = (Uuid, String, String, String, Option<String>, Option<String>, bool);
    let manual_rows: Vec<ManualPmRow> =
        sqlx::query_as(
            "SELECT id, code, name, channel_type::text, account_number, account_holder, is_active
             FROM payment_methods
             WHERE tenant_id = $1 AND deleted_at IS NULL
               AND channel_type IN ('MANUAL_TRANSFER', 'STATIC_QRIS')
             ORDER BY channel_type ASC, name ASC",
        )
        .bind(tenant_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_gateway_db_err)?;

    let methods: Vec<ManualTransferMethodDto> = manual_rows
        .into_iter()
        .map(|r| ManualTransferMethodDto {
            id: r.0,
            code: r.1,
            name: r.2,
            channel_type: r.3,
            account_number: r.4,
            account_holder: r.5,
            is_active: r.6,
        })
        .collect();
    let total_count = methods.len() as i64;
    let active_count = methods.iter().filter(|m| m.is_active).count() as i64;

    let mut active_primary: Option<(String, String)> = None;
    let mut slots: Vec<GatewaySlotDto> = Vec::with_capacity(6);

    for prov in VALID_GATEWAY_PROVIDERS {
        for env in VALID_GATEWAY_ENVS {
            if let Some(r) = rows.iter().find(|r| r.provider == *prov && r.environment == *env) {
                if r.is_active_primary && r.is_enabled {
                    active_primary = Some((r.provider.clone(), r.environment.clone()));
                }
                let mut channels: Vec<ChannelRuleDto> = ch_rows
                    .iter()
                    .filter(|c| c.0 == r.id)
                    .map(|c| ChannelRuleDto {
                        channel_code: c.1.clone(),
                        label: c.2.clone(),
                        category: c.3.clone(),
                        is_enabled: c.4,
                        fee_mode: c.5.clone(),
                        flat_fee_amount: c.6.round_dp(0).to_string(),
                        percent_fee_rate: c.7.normalize().to_string(),
                        include_ppn: c.8,
                        payment_method_id: c.9,
                        sort_order: c.10,
                    })
                    .collect();
                if channels.is_empty() {
                    channels = default_channel_dtos(prov);
                }
                slots.push(GatewaySlotDto {
                    id: Some(r.id),
                    provider: r.provider.clone(),
                    environment: r.environment.clone(),
                    is_configured: r.has_api_key || r.has_webhook_secret || r.has_signature_key,
                    is_enabled: r.is_enabled,
                    is_active_primary: r.is_active_primary,
                    kyc_status: r.kyc_status.clone(),
                    key_version: r.key_version,
                    checkout_mode: r.checkout_mode.clone(),
                    merchant_id: r.merchant_id.clone(),
                    public_client_key: r.public_client_key.clone(),
                    has_api_key: r.has_api_key,
                    has_webhook_secret: r.has_webhook_secret,
                    has_signature_key: r.has_signature_key,
                    has_callback_password: r.has_callback_password,
                    api_key_hint: r.api_key_hint.clone(),
                    webhook_secret_hint: r.webhook_secret_hint.clone(),
                    signature_key_hint: r.signature_key_hint.clone(),
                    callback_password_hint: r.callback_password_hint.clone(),
                    fee_bearer: r.fee_bearer.clone(),
                    fee_split_merchant_pct: r.fee_split_merchant_pct.normalize().to_string(),
                    fee_tax_rate_percent: r.fee_tax_rate_percent.normalize().to_string(),
                    expiry_minutes: r.expiry_minutes,
                    auto_confirm_order: r.auto_confirm_order,
                    last_tested_at: r.last_tested_at,
                    last_test_status: r.last_test_status.clone(),
                    last_test_latency_ms: r.last_test_latency_ms,
                    last_test_message: r.last_test_message.clone(),
                    updated_at: Some(r.updated_at),
                    endpoints: map_endpoints(prov, env),
                    channels,
                });
            } else {
                slots.push(GatewaySlotDto {
                    id: None,
                    provider: (*prov).to_owned(),
                    environment: (*env).to_owned(),
                    is_configured: false,
                    is_enabled: false,
                    is_active_primary: false,
                    kyc_status: "NOT_STARTED".to_owned(),
                    key_version: 0,
                    checkout_mode: "HOSTED".to_owned(),
                    merchant_id: None,
                    public_client_key: None,
                    has_api_key: false,
                    has_webhook_secret: false,
                    has_signature_key: false,
                    has_callback_password: false,
                    api_key_hint: None,
                    webhook_secret_hint: None,
                    signature_key_hint: None,
                    callback_password_hint: None,
                    fee_bearer: "CUSTOMER".to_owned(),
                    fee_split_merchant_pct: "50".to_owned(),
                    fee_tax_rate_percent: "11".to_owned(),
                    expiry_minutes: 1440,
                    auto_confirm_order: false,
                    last_tested_at: None,
                    last_test_status: None,
                    last_test_latency_ms: None,
                    last_test_message: None,
                    updated_at: None,
                    endpoints: map_endpoints(prov, env),
                    channels: default_channel_dtos(prov),
                });
            }
        }
    }

    Ok(GatewayOverviewDto {
        active_primary,
        manual_transfer: ManualTransferStatusDto {
            active_count,
            total_count,
            is_enabled: active_count > 0,
            methods,
        },
        slots,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_gateway_log_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    gateway_config_id: Option<Uuid>,
    provider: &str,
    environment: &str,
    direction: &str,
    event_type: &str,
    order_no: Option<&str>,
    http_status: i32,
    latency_ms: Option<i32>,
    signature_valid: Option<bool>,
    idempotency_key: Option<&str>,
    payload_masked_json: serde_json::Value,
    error_summary: Option<&str>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO gateway_webhook_logs
           (id, tenant_id, gateway_config_id, provider, environment, direction, event_type,
            order_no, http_status, latency_ms, signature_valid, idempotency_key,
            payload_masked_json, error_summary)
         VALUES ($1, $2, $3, $4::payment_gateway_provider, $5::gateway_environment, $6, $7,
                 $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(gateway_config_id)
    .bind(provider)
    .bind(environment)
    .bind(direction)
    .bind(event_type)
    .bind(order_no)
    .bind(http_status)
    .bind(latency_ms)
    .bind(signature_valid)
    .bind(idempotency_key)
    .bind(payload_masked_json)
    .bind(error_summary)
    .execute(&mut **tx)
    .await
    .map_err(map_gateway_db_err)?;
    Ok(())
}

pub async fn list_gateway_logs_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    provider: Option<&str>,
    direction: Option<&str>,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<GatewayWebhookLogDto>, i64)> {
    let offset = (page - 1) * per_page;
    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM gateway_webhook_logs
         WHERE tenant_id = $1
           AND ($2::text IS NULL OR provider::text = $2)
           AND ($3::text IS NULL OR direction = $3)",
    )
    .bind(tenant_id)
    .bind(provider)
    .bind(direction)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_gateway_db_err)?;

    type GwLogRow = (
        Uuid,
        String,
        String,
        String,
        String,
        Option<String>,
        i32,
        Option<i32>,
        Option<bool>,
        Option<String>,
        serde_json::Value,
        Option<String>,
        DateTime<Utc>,
    );
    let rows: Vec<GwLogRow> = sqlx::query_as(
        "SELECT id, provider::text, environment::text, direction, event_type, order_no,
                http_status, latency_ms, signature_valid, idempotency_key,
                payload_masked_json, error_summary, created_at
         FROM gateway_webhook_logs
         WHERE tenant_id = $1
           AND ($2::text IS NULL OR provider::text = $2)
           AND ($3::text IS NULL OR direction = $3)
         ORDER BY created_at DESC
         LIMIT $4 OFFSET $5",
    )
    .bind(tenant_id)
    .bind(provider)
    .bind(direction)
    .bind(per_page)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_gateway_db_err)?;

    let items = rows
        .into_iter()
        .map(|r| GatewayWebhookLogDto {
            id: r.0,
            provider: r.1,
            environment: r.2,
            direction: r.3,
            event_type: r.4,
            order_no: r.5,
            http_status: r.6,
            latency_ms: r.7,
            signature_valid: r.8,
            idempotency_key: r.9,
            payload_masked_json: r.10,
            error_summary: r.11,
            created_at: r.12,
        })
        .collect();
    Ok((items, total))
}

/// Computes server-authoritative gateway MDR+PPN fee from active tenant channel config (`Enh-30`).
pub async fn compute_channel_gateway_fee_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    gateway_config_id: Uuid,
    channel_code: &str,
    amount: rust_decimal::Decimal,
) -> AppResult<rust_decimal::Decimal> {
    type FeeCfgRow = (
        String,
        rust_decimal::Decimal,
        rust_decimal::Decimal,
        bool,
        rust_decimal::Decimal,
        String,
        rust_decimal::Decimal,
    );
    let frow: Option<FeeCfgRow> = sqlx::query_as(
        "SELECT cc.fee_mode::text, cc.flat_fee_amount, cc.percent_fee_rate, cc.include_ppn, \
                gc.fee_tax_rate_percent, gc.fee_bearer::text, gc.fee_split_merchant_pct \
         FROM tenant_gateway_channel_configs cc \
         JOIN tenant_payment_gateway_configs gc ON gc.id = cc.gateway_config_id AND gc.tenant_id = cc.tenant_id \
         WHERE cc.tenant_id = $1 AND cc.gateway_config_id = $2 AND cc.channel_code = $3 LIMIT 1",
    )
    .bind(tenant_id)
    .bind(gateway_config_id)
    .bind(channel_code)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_gateway_db_err)?;

    let Some((fmode, flat, pct, inc_ppn, tax_rate, bearer, split_pct)) = frow else {
        return Ok(rust_decimal::Decimal::ZERO);
    };
    let fee_mode = match fmode.as_str() {
        "PERCENT" => craftelist_core::FeeCalcMode::Percent,
        "MIXED" => craftelist_core::FeeCalcMode::Mixed,
        _ => craftelist_core::FeeCalcMode::Flat,
    };
    let fee_bearer = match bearer.as_str() {
        "MERCHANT" => craftelist_core::FeeBearer::Merchant,
        "SPLIT" => craftelist_core::FeeBearer::Split,
        _ => craftelist_core::FeeBearer::Customer,
    };
    Ok(craftelist_core::calculate_channel_fee(craftelist_core::ChannelFeeInput {
        net_order_amount: amount,
        fee_mode,
        flat_fee_amount: flat,
        percent_fee_rate: pct,
        include_ppn: inc_ppn,
        tax_rate_percent: tax_rate,
        bearer: fee_bearer,
        split_merchant_pct: split_pct,
    })
    .map(|b| b.total_gateway_fee)
    .unwrap_or(rust_decimal::Decimal::ZERO))
}
