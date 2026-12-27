use chrono::{DateTime, Utc};
use craftelist_core::{FeeBearer, FeeCalcMode};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

type HmacSha256 = Hmac<Sha256>;

pub const VALID_GATEWAY_PROVIDERS: &[&str] = &["MIDTRANS", "XENDIT", "ESPAY"];
pub const VALID_GATEWAY_ENVS: &[&str] = &["SANDBOX", "PRODUCTION"];
pub const VALID_CHECKOUT_MODES: &[&str] = &["HOSTED", "CORE_API"];
pub const VALID_FEE_BEARERS: &[&str] = &["CUSTOMER", "MERCHANT", "SPLIT"];
pub const VALID_FEE_MODES: &[&str] = &["FLAT", "PERCENT", "MIXED"];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PaymentGatewayMetadataDto {
    pub provider: String,
    pub environment: String,
    pub is_enabled: bool,
    pub is_active_primary: bool,
    pub kyc_status: String,
    pub key_version: i32,
    pub has_api_key: bool,
    pub has_webhook_secret: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WebhookTokenRotationDto {
    pub provider: String,
    pub environment: String,
    pub webhook_token: String,
    pub webhook_url_once: String,
    pub espay_inquiry_url_once: Option<String>,
    pub espay_notify_url_once: Option<String>,
    pub key_version: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelRuleDto {
    pub channel_code: String,
    pub label: String,
    pub category: String,
    pub is_enabled: bool,
    pub fee_mode: String,
    pub flat_fee_amount: String,
    pub percent_fee_rate: String,
    pub include_ppn: bool,
    pub payment_method_id: Option<Uuid>,
    pub sort_order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointInfoDto {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewaySlotDto {
    pub id: Option<Uuid>,
    pub provider: String,
    pub environment: String,
    pub is_configured: bool,
    pub is_enabled: bool,
    pub is_active_primary: bool,
    pub kyc_status: String,
    pub key_version: i32,
    pub checkout_mode: String,
    pub merchant_id: Option<String>,
    pub public_client_key: Option<String>,
    pub has_api_key: bool,
    pub has_webhook_secret: bool,
    pub has_signature_key: bool,
    pub has_callback_password: bool,
    pub api_key_hint: Option<String>,
    pub webhook_secret_hint: Option<String>,
    pub signature_key_hint: Option<String>,
    pub callback_password_hint: Option<String>,
    pub fee_bearer: String,
    pub fee_split_merchant_pct: String,
    pub fee_tax_rate_percent: String,
    pub expiry_minutes: i32,
    pub auto_confirm_order: bool,
    pub last_tested_at: Option<DateTime<Utc>>,
    pub last_test_status: Option<String>,
    pub last_test_latency_ms: Option<i32>,
    pub last_test_message: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub endpoints: Vec<EndpointInfoDto>,
    pub channels: Vec<ChannelRuleDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualTransferStatusDto {
    pub active_count: i64,
    pub total_count: i64,
    pub is_enabled: bool,
    pub methods: Vec<ManualTransferMethodDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualTransferMethodDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub channel_type: String,
    pub account_number: Option<String>,
    pub account_holder: Option<String>,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayOverviewDto {
    pub active_primary: Option<(String, String)>,
    pub manual_transfer: ManualTransferStatusDto,
    pub slots: Vec<GatewaySlotDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayWebhookLogDto {
    pub id: Uuid,
    pub provider: String,
    pub environment: String,
    pub direction: String,
    pub event_type: String,
    pub order_no: Option<String>,
    pub http_status: i32,
    pub latency_ms: Option<i32>,
    pub signature_valid: Option<bool>,
    pub idempotency_key: Option<String>,
    pub payload_masked_json: serde_json::Value,
    pub error_summary: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub fn validate_gateway_provider(provider: &str) -> AppResult<String> {
    let upper = provider.trim().to_ascii_uppercase();
    if VALID_GATEWAY_PROVIDERS.contains(&upper.as_str()) {
        Ok(upper)
    } else {
        Err(AppError::validation(
            "provider",
            "Provider harus MIDTRANS, XENDIT, atau ESPAY",
        ))
    }
}

pub fn validate_gateway_env(env: &str) -> AppResult<String> {
    let upper = env.trim().to_ascii_uppercase();
    if VALID_GATEWAY_ENVS.contains(&upper.as_str()) {
        Ok(upper)
    } else {
        Err(AppError::validation(
            "environment",
            "Environment harus SANDBOX atau PRODUCTION",
        ))
    }
}

pub fn validate_checkout_mode(raw: &str) -> AppResult<String> {
    let upper = raw.trim().to_ascii_uppercase();
    if VALID_CHECKOUT_MODES.contains(&upper.as_str()) {
        Ok(upper)
    } else {
        Err(AppError::validation(
            "checkout_mode",
            "Mode checkout harus HOSTED atau CORE_API",
        ))
    }
}

pub fn parse_fee_bearer(raw: &str) -> AppResult<(String, FeeBearer)> {
    let upper = raw.trim().to_ascii_uppercase();
    let parsed = match upper.as_str() {
        "CUSTOMER" => FeeBearer::Customer,
        "MERCHANT" => FeeBearer::Merchant,
        "SPLIT" => FeeBearer::Split,
        _ => {
            return Err(AppError::validation(
                "fee_bearer",
                "Penanggung biaya harus CUSTOMER, MERCHANT, atau SPLIT",
            ))
        }
    };
    Ok((upper, parsed))
}

pub fn parse_fee_mode(raw: &str) -> AppResult<(String, FeeCalcMode)> {
    let upper = raw.trim().to_ascii_uppercase();
    let parsed = match upper.as_str() {
        "FLAT" => FeeCalcMode::Flat,
        "PERCENT" => FeeCalcMode::Percent,
        "MIXED" => FeeCalcMode::Mixed,
        _ => {
            return Err(AppError::validation(
                "fee_mode",
                "Mode biaya harus FLAT, PERCENT, atau MIXED",
            ))
        }
    };
    Ok((upper, parsed))
}

pub fn validate_gateway_secret(field: &'static str, raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.len() < 4 || trimmed.len() > 512 {
        return Err(AppError::validation(
            field,
            "Kredensial gateway wajib 4-512 karakter",
        ));
    }
    Ok(trimmed.to_owned())
}

/// Safe non-reversible mask showing only last 4 chars for UI status display.
pub fn mask_secret_hint(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 4 {
        return "••••".to_owned();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("••••{tail}")
}

/// Parses non-negative decimal cleanly from JSON string/input.
pub fn parse_nonneg_dec(field: &'static str, raw: &str) -> AppResult<Decimal> {
    let v = raw
        .trim()
        .parse::<Decimal>()
        .map_err(|_| AppError::validation(field, "Format angka desimal tidak valid"))?;
    if v < Decimal::ZERO {
        return Err(AppError::validation(field, "Nilai tidak boleh negatif"));
    }
    Ok(v)
}

/// Builds the relative webhook endpoint path (combined with `.env` base URL on the client).
pub fn build_webhook_path(webhook_token: &str, provider: &str) -> String {
    format!(
        "/api/v1/webhooks/tenants/{}/{}",
        webhook_token,
        provider.to_ascii_lowercase()
    )
}

pub fn generate_webhook_token_pair() -> (String, String) {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let token = hex::encode(bytes);
    let hash = hash_webhook_token(&token);
    (token, hash)
}

pub fn hash_webhook_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Constant-time HMAC-SHA256 verification (internal Craftelist header).
pub fn verify_webhook_signature(
    secret: &str,
    payload: &[u8],
    signature_hex: &str,
) -> AppResult<()> {
    let sig_bytes = hex::decode(signature_hex.trim())
        .map_err(|_| AppError::Unauthorized("Format signature webhook tidak valid".to_owned()))?;
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|_| AppError::Internal("invalid hmac key".to_owned()))?;
    mac.update(payload);
    mac.verify_slice(&sig_bytes)
        .map_err(|_| AppError::Unauthorized("Signature webhook tidak cocok".to_owned()))
}

/// Constant-time comparison of plain strings (e.g. Xendit `x-callback-token` / Espay password).
pub fn verify_token_constant_time(expected: &str, provided: &str) -> bool {
    let e_hash = Sha256::digest(expected.as_bytes());
    let p_hash = Sha256::digest(provided.as_bytes());
    ct_eq_bytes(&e_hash, &p_hash)
}

/// Constant-time SHA-512 hex check (Midtrans native webhook `signature_key`).
pub fn verify_sha512_signature_ct(input: &str, provided_hex: &str) -> bool {
    let expected = hex::encode(Sha512::digest(input.as_bytes()));
    ct_eq_bytes(
        expected.to_ascii_lowercase().as_bytes(),
        provided_hex.trim().to_ascii_lowercase().as_bytes(),
    )
}

/// Constant-time SHA-256 hex check (Espay native webhook `signature`).
pub fn verify_sha256_signature_ct(input: &str, provided_hex: &str) -> bool {
    let expected = hex::encode(Sha256::digest(input.as_bytes()));
    ct_eq_bytes(
        expected.to_ascii_lowercase().as_bytes(),
        provided_hex.trim().to_ascii_lowercase().as_bytes(),
    )
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn map_gateway_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db) = err {
        match db.code().as_deref() {
            Some("23505") => {
                return AppError::Conflict("Konflik konfigurasi, slot utama, atau token webhook provider".to_owned());
            }
            Some("22P02") => {
                return AppError::validation("provider", "Format enum provider/environment tidak valid");
            }
            _ => {}
        }
    }
    AppError::Database(err)
}

pub async fn insert_gateway_audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    action: &str,
    config_id: Uuid,
    metadata: serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
         (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1, $2, $3, $4, 'tenant_payment_gateway_configs', $5, 'ALLOW'::audit_result, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(action)
    .bind(config_id)
    .bind(metadata)
    .execute(&mut **tx)
    .await
    .map_err(map_gateway_db_err)?;
    Ok(())
}
