use std::env;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use thiserror::Error;

pub const MAX_SIGNED_URL_TTL_SECONDS: u64 = 300;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    Missing(&'static str),
    #[error("invalid value for {name}: {reason}")]
    Invalid { name: &'static str, reason: String },
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub app_host: String,
    pub app_port: u16,
    pub database_url: String,
    pub database_max_connections: u32,
    pub redis_url: String,
    pub jwt_secret: String,
    pub jwt_access_ttl_minutes: i64,
    pub jwt_refresh_ttl_days: i64,
    pub webhook_signature_secret: String,
    pub data_encryption_key: [u8; 32],
    pub cors_allowed_origins: Vec<String>,
    pub s3_endpoint: String,
    pub s3_public_endpoint: String,
    pub s3_region: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub s3_public_media_bucket: String,
    pub s3_private_bucket: String,
    pub s3_signed_url_ttl_seconds: u64,
    pub walk_in_reservation_ttl_minutes: i64,
    pub holiday_feed_url: Option<String>,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|k| env::var(k).ok())
    }

    pub fn from_lookup<F>(get: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let app_host = req(&get, "APP_HOST")?;
        let app_port = parse_u16(&get, "APP_PORT")?;
        let database_url = req(&get, "DATABASE_URL")?;
        let database_max_connections = parse_u32_default(&get, "DATABASE_MAX_CONNECTIONS", 10)?;
        let redis_url = req(&get, "REDIS_URL")?;
        let jwt_secret = req(&get, "JWT_SECRET")?;
        if jwt_secret.len() < 32 {
            return Err(ConfigError::Invalid {
                name: "JWT_SECRET",
                reason: "must be at least 32 characters".to_owned(),
            });
        }
        let jwt_access_ttl_minutes = parse_i64_default(&get, "JWT_ACCESS_TTL_MINUTES", 15)?;
        let jwt_refresh_ttl_days = parse_i64_default(&get, "JWT_REFRESH_TTL_DAYS", 30)?;
        let webhook_signature_secret = req(&get, "WEBHOOK_SIGNATURE_SECRET")?;
        if webhook_signature_secret.len() < 32 {
            return Err(ConfigError::Invalid {
                name: "WEBHOOK_SIGNATURE_SECRET",
                reason: "must be at least 32 characters".to_owned(),
            });
        }
        let key_b64 = req(&get, "DATA_ENCRYPTION_KEY_BASE64")?;
        let key_bytes = STANDARD.decode(key_b64).map_err(|e| ConfigError::Invalid {
            name: "DATA_ENCRYPTION_KEY_BASE64",
            reason: e.to_string(),
        })?;
        let data_encryption_key: [u8; 32] =
            key_bytes.try_into().map_err(|_| ConfigError::Invalid {
                name: "DATA_ENCRYPTION_KEY_BASE64",
                reason: "must decode to exactly 32 bytes".to_owned(),
            })?;

        let raw_origins = req(&get, "CORS_ALLOWED_ORIGINS")?;
        let cors_allowed_origins = parse_cors_origins(&raw_origins)?;

        let s3_endpoint = req(&get, "S3_ENDPOINT")?;
        let s3_public_endpoint = get("S3_PUBLIC_ENDPOINT")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| s3_endpoint.clone());
        let s3_region = req(&get, "S3_REGION")?;
        let s3_access_key = req(&get, "S3_ACCESS_KEY")?;
        let s3_secret_key = req(&get, "S3_SECRET_KEY")?;
        let s3_public_media_bucket = req(&get, "S3_PUBLIC_MEDIA_BUCKET")?;
        let s3_private_bucket = req(&get, "S3_PRIVATE_BUCKET")?;
        let s3_signed_url_ttl_seconds = parse_u64_default(
            &get,
            "S3_SIGNED_URL_TTL_SECONDS",
            MAX_SIGNED_URL_TTL_SECONDS,
        )?;
        if s3_signed_url_ttl_seconds == 0 || s3_signed_url_ttl_seconds > MAX_SIGNED_URL_TTL_SECONDS
        {
            return Err(ConfigError::Invalid {
                name: "S3_SIGNED_URL_TTL_SECONDS",
                reason: format!("must be between 1 and {MAX_SIGNED_URL_TTL_SECONDS}"),
            });
        }
        let walk_in_reservation_ttl_minutes =
            parse_i64_default(&get, "WALK_IN_RESERVATION_TTL_MINUTES", 15)?;
        if !(1..=240).contains(&walk_in_reservation_ttl_minutes) {
            return Err(ConfigError::Invalid {
                name: "WALK_IN_RESERVATION_TTL_MINUTES",
                reason: "must be between 1 and 240".to_owned(),
            });
        }
        let holiday_feed_url = get("HOLIDAY_FEED_URL")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());

        Ok(Self {
            app_host,
            app_port,
            database_url,
            database_max_connections,
            redis_url,
            jwt_secret,
            jwt_access_ttl_minutes,
            jwt_refresh_ttl_days,
            webhook_signature_secret,
            data_encryption_key,
            cors_allowed_origins,
            s3_endpoint,
            s3_public_endpoint,
            s3_region,
            s3_access_key,
            s3_secret_key,
            s3_public_media_bucket,
            s3_private_bucket,
            s3_signed_url_ttl_seconds,
            walk_in_reservation_ttl_minutes,
            holiday_feed_url,
        })
    }
}

fn req<F: Fn(&str) -> Option<String>>(get: &F, name: &'static str) -> Result<String, ConfigError> {
    match get(name).map(|v| v.trim().to_owned()) {
        Some(v) if !v.is_empty() => Ok(v),
        _ => Err(ConfigError::Missing(name)),
    }
}

fn parse_u16<F: Fn(&str) -> Option<String>>(
    get: &F,
    name: &'static str,
) -> Result<u16, ConfigError> {
    req(get, name)?.parse().map_err(|_| ConfigError::Invalid {
        name,
        reason: "must be a valid TCP port".to_owned(),
    })
}

fn parse_u32_default<F: Fn(&str) -> Option<String>>(
    get: &F,
    name: &'static str,
    default: u32,
) -> Result<u32, ConfigError> {
    match get(name).map(|v| v.trim().to_owned()) {
        Some(v) if !v.is_empty() => v.parse().map_err(|_| ConfigError::Invalid {
            name,
            reason: "must be a positive integer".to_owned(),
        }),
        _ => Ok(default),
    }
}

fn parse_u64_default<F: Fn(&str) -> Option<String>>(
    get: &F,
    name: &'static str,
    default: u64,
) -> Result<u64, ConfigError> {
    match get(name).map(|v| v.trim().to_owned()) {
        Some(v) if !v.is_empty() => v.parse().map_err(|_| ConfigError::Invalid {
            name,
            reason: "must be a positive integer".to_owned(),
        }),
        _ => Ok(default),
    }
}

fn parse_i64_default<F: Fn(&str) -> Option<String>>(
    get: &F,
    name: &'static str,
    default: i64,
) -> Result<i64, ConfigError> {
    match get(name).map(|v| v.trim().to_owned()) {
        Some(v) if !v.is_empty() => v.parse().map_err(|_| ConfigError::Invalid {
            name,
            reason: "must be an integer".to_owned(),
        }),
        _ => Ok(default),
    }
}

fn parse_cors_origins(raw: &str) -> Result<Vec<String>, ConfigError> {
    let origins: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if origins.is_empty() {
        return Err(ConfigError::Missing("CORS_ALLOWED_ORIGINS"));
    }
    if origins.iter().any(|o| o == "*" || o.contains('*')) {
        return Err(ConfigError::Invalid {
            name: "CORS_ALLOWED_ORIGINS",
            reason: "wildcard origins (*) are forbidden".to_owned(),
        });
    }
    Ok(origins)
}
