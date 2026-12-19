use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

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
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WebhookTokenRotationDto {
    pub webhook_token: String,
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
