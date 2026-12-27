use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;

use crate::error::{AppError, AppResult};

pub fn hash_password(password: &str) -> AppResult<String> {
    if password.len() < 8 {
        return Err(AppError::validation(
            "password",
            "Password minimal 8 karakter",
        ));
    }
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| AppError::Internal(format!("password hash error: {e}")))?
        .to_string();
    Ok(hash)
}

pub fn verify_password(password: &str, password_hash: &str) -> AppResult<bool> {
    let parsed = PasswordHash::new(password_hash)
        .map_err(|_| AppError::Unauthorized("Kredensial tidak valid".to_owned()))?;
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

/// Hashes a 4-8 digit kiosk PIN with Argon2id (`ADR-024`).
pub fn hash_pin(pin: &str) -> AppResult<String> {
    craftelist_core::validate_kiosk_pin(pin)
        .map_err(|e| AppError::validation("kiosk_pin", e.to_string()))?;
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(pin.trim().as_bytes(), &salt)
        .map_err(|e| AppError::Internal(format!("pin hash error: {e}")))?
        .to_string();
    Ok(hash)
}

/// Verifies a kiosk numeric PIN against its stored Argon2id hash.
pub fn verify_pin(pin: &str, pin_hash: &str) -> AppResult<bool> {
    let parsed = PasswordHash::new(pin_hash)
        .map_err(|_| AppError::Unauthorized("PIN kiosk tidak valid".to_owned()))?;
    Ok(Argon2::default()
        .verify_password(pin.trim().as_bytes(), &parsed)
        .is_ok())
}
