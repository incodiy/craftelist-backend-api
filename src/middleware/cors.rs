use axum::http::{header, HeaderValue, Method};
use tower_http::cors::CorsLayer;

use crate::error::{AppError, AppResult};

pub fn build_cors_layer(allowed_origins: &[String]) -> AppResult<CorsLayer> {
    let mut parsed = Vec::with_capacity(allowed_origins.len());
    for origin in allowed_origins {
        if origin.contains('*') {
            return Err(AppError::Internal(
                "wildcard CORS origin is forbidden".to_owned(),
            ));
        }
        let val = HeaderValue::from_str(origin)
            .map_err(|e| AppError::Internal(format!("invalid CORS origin '{origin}': {e}")))?;
        parsed.push(val);
    }

    Ok(CorsLayer::new()
        .allow_origin(parsed)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::HeaderName::from_static("x-tenant-id"),
            header::HeaderName::from_static("x-idempotency-key"),
        ])
        .expose_headers([
            header::CONTENT_DISPOSITION,
            header::HeaderName::from_static("x-export-row-count"),
        ])
        .allow_credentials(true))
}
