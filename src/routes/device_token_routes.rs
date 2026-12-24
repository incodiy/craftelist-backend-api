use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use uuid::Uuid;

use crate::db::rls_tx::with_auth_user_tx;
use crate::error::AppResult;
use crate::middleware::auth::AuthUser;
use crate::response::ApiEnvelope;
use crate::services::device_token_service::{
    revoke_device_token_in_tx, upsert_device_token_in_tx, DeviceTokenDto,
    RegisterDeviceTokenRequest,
};
use crate::AppState;

/// `POST /api/v1/auth/me/device-tokens` — Register or refresh FCM/push device token (`PRD-F-02`, `PRD-F-15`).
pub async fn register_device_token(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<RegisterDeviceTokenRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<DeviceTokenDto>>)> {
    let dto = with_auth_user_tx(&state.pg, user.user_id, move |mut tx| async move {
        let saved = upsert_device_token_in_tx(&mut tx, user.user_id, &req).await?;
        Ok((saved, tx))
    })
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Token perangkat berhasil didaftarkan")),
    ))
}

/// `DELETE /api/v1/auth/me/device-tokens/{token_id}` — Revoke caller's own device token.
pub async fn delete_device_token(
    State(state): State<AppState>,
    user: AuthUser,
    Path(token_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    with_auth_user_tx(&state.pg, user.user_id, move |mut tx| async move {
        revoke_device_token_in_tx(&mut tx, user.user_id, token_id).await?;
        Ok(((), tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "deleted": true }),
        "Token perangkat berhasil dicabut",
    )))
}
