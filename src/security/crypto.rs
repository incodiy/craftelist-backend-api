use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;

use crate::error::{AppError, AppResult};

const NONCE_LEN: usize = 12;

/// Encrypts plaintext using AES-256-GCM and returns `base64(nonce || ciphertext || tag)`.
pub fn encrypt_secret(key: &[u8; 32], plaintext: &str) -> AppResult<String> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| AppError::Internal(format!("cipher init error: {e}")))?;
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher
        .encrypt(nonce, plaintext.as_bytes())
        .map_err(|e| AppError::Internal(format!("encrypt error: {e}")))?;

    let mut combined = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&ciphertext);
    Ok(STANDARD.encode(combined))
}

/// Decrypts `base64(nonce || ciphertext || tag)` using AES-256-GCM.
pub fn decrypt_secret(key: &[u8; 32], encoded: &str) -> AppResult<String> {
    let combined = STANDARD
        .decode(encoded)
        .map_err(|_| AppError::BadRequest("Format ciphertext tidak valid".to_owned()))?;
    if combined.len() <= NONCE_LEN {
        return Err(AppError::BadRequest("Ciphertext terlalu pendek".to_owned()));
    }
    let (nonce_bytes, ciphertext) = combined.split_at(NONCE_LEN);
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|e| AppError::Internal(format!("cipher init error: {e}")))?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
        .map_err(|_| {
            AppError::BadRequest("Gagal mendekripsi data (integritas tidak valid)".to_owned())
        })?;
    String::from_utf8(plaintext)
        .map_err(|_| AppError::Internal("plaintext bukan UTF-8 valid".to_owned()))
}
