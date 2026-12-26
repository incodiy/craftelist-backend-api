use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

type HmacSha256 = Hmac<Sha256>;

pub const VALID_GATEWAY_PROVIDERS: &[&str] = &["XENDIT", "MIDTRANS"];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PaymentGatewayMetadataDto {
    pub provider: String,
    pub is_enabled: bool,
    pub kyc_status: String,
    pub key_version: i32,
    pub has_api_key: bool,
    pub has_webhook_secret: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WebhookTokenRotationDto {
    pub provider: String,
    pub webhook_token: String,
    pub webhook_url_once: String,
    pub key_version: i32,
}

pub fn validate_gateway_provider(provider: &str) -> AppResult<String> {
    let upper = provider.trim().to_uppercase();
    if VALID_GATEWAY_PROVIDERS.contains(&upper.as_str()) {
        Ok(upper)
    } else {
        Err(AppError::validation(
            "provider",
            "Provider harus XENDIT atau MIDTRANS",
        ))
    }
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

/// Builds the relative webhook endpoint path (combined with `.env` base URL on the client).
pub fn build_webhook_path(webhook_token: &str, provider: &str) -> String {
    format!(
        "/api/v1/webhooks/tenants/{}/{}",
        webhook_token,
        provider.to_ascii_lowercase()
    )
}

/// Generates a random 32-byte hex webhook token and its SHA-256 hash.
/// Only the hash is persisted; plaintext is returned once to the tenant owner.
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

/// Verifies HMAC-SHA256 webhook signature in constant time.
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

pub fn map_gateway_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db) = err {
        match db.code().as_deref() {
            Some("23505") => {
                return AppError::Conflict("Konflik konfigurasi atau token webhook provider".to_owned());
            }
            Some("22P02") => {
                return AppError::validation("provider", "Format provider tidak valid");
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
