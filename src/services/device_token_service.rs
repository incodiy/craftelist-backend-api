use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeviceTokenDto {
    pub id: Uuid,
    pub platform: String,
    pub device_label: Option<String>,
    pub is_active: bool,
    pub last_seen_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RegisterDeviceTokenRequest {
    pub platform: String,
    pub fcm_token: String,
    pub device_label: Option<String>,
}

pub fn validate_device_platform(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "ANDROID" => Ok("ANDROID"),
        "IOS" => Ok("IOS"),
        "WEB" => Ok("WEB"),
        _ => Err(AppError::validation(
            "platform",
            "Platform perangkat wajib ANDROID, IOS, atau WEB",
        )),
    }
}

type TokenRow = (Uuid, String, Option<String>, bool, DateTime<Utc>);

pub async fn upsert_device_token_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    req: &RegisterDeviceTokenRequest,
) -> AppResult<DeviceTokenDto> {
    let platform = validate_device_platform(&req.platform)?;
    let token = req.fcm_token.trim();
    if token.len() < 8 || token.len() > 255 {
        return Err(AppError::validation(
            "fcm_token",
            "Token perangkat wajib antara 8 dan 255 karakter",
        ));
    }
    let clean_label = req
        .device_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            let cleaned = ammonia::clean(s);
            cleaned.chars().take(120).collect::<String>()
        });

    let id = Uuid::now_v7();
    let row: TokenRow = sqlx::query_as(
        "INSERT INTO user_device_tokens \
            (id, user_id, platform, fcm_token, device_label, is_active, last_seen_at) \
         VALUES ($1, $2, $3::device_platform, $4, $5, TRUE, NOW()) \
         ON CONFLICT (fcm_token) DO UPDATE SET \
            user_id = EXCLUDED.user_id, \
            platform = EXCLUDED.platform, \
            device_label = COALESCE(EXCLUDED.device_label, user_device_tokens.device_label), \
            is_active = TRUE, \
            deleted_at = NULL, \
            last_seen_at = NOW(), \
            updated_at = NOW() \
         RETURNING id, platform::text, device_label, is_active, last_seen_at",
    )
    .bind(id)
    .bind(user_id)
    .bind(platform)
    .bind(token)
    .bind(&clean_label)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(DeviceTokenDto {
        id: row.0,
        platform: row.1,
        device_label: row.2,
        is_active: row.3,
        last_seen_at: row.4,
    })
}

pub async fn revoke_device_token_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    token_id: Uuid,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE user_device_tokens \
         SET is_active = FALSE, deleted_at = NOW(), updated_at = NOW() \
         WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL",
    )
    .bind(token_id)
    .bind(user_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound(
            "Token perangkat tidak ditemukan".to_owned(),
        ));
    }
    Ok(())
}
