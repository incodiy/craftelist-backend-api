use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use uuid::Uuid;

use crate::db::rls_tx::with_webhook_lookup_tx;
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::services::payment_gateway_service::{
    hash_webhook_token, validate_gateway_provider, verify_webhook_signature,
};
use crate::AppState;

pub async fn platform_payment_webhook(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<ApiEnvelope<()>>> {
    let _provider = validate_gateway_provider(&provider)?;
    let sig = headers
        .get("x-craftelist-signature")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::Unauthorized("Header signature webhook diperlukan".to_owned()))?;
    verify_webhook_signature(&state.config.jwt_secret, &body, sig)?;
    Ok(Json(ApiEnvelope::ok((), "Platform webhook diterima")))
}

pub async fn tenant_payment_webhook(
    State(state): State<AppState>,
    Path((webhook_token, provider)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<ApiEnvelope<()>>> {
    let provider = validate_gateway_provider(&provider)?;
    let _sig = headers
        .get("x-craftelist-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let token_hash = hash_webhook_token(&webhook_token);
    let found: Option<(Uuid,)> = with_webhook_lookup_tx(&state.pg, move |mut tx| async move {
        let r = sqlx::query_as(
            "SELECT tenant_id FROM tenant_payment_gateway_configs \
             WHERE webhook_token_hash = $1 AND provider = $2 AND is_enabled = TRUE AND deleted_at IS NULL",
        )
        .bind(&token_hash)
        .bind(&provider)
        .fetch_optional(&mut *tx)
        .await?;
        Ok((r, tx))
    })
    .await?;
    let _ = found.ok_or_else(|| {
        AppError::Unauthorized("Webhook token tidak valid atau sudah dirotasi".to_owned())
    })?;
    let _ = body;
    Ok(Json(ApiEnvelope::ok((), "Tenant webhook diterima")))
}
