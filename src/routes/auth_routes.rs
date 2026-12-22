use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

use crate::error::AppResult;
use crate::middleware::auth::AuthUser;
use crate::response::ApiEnvelope;
use crate::services::auth_service::{
    self, LoginRequest, RefreshRequest, RegisterRequest, RegisterResponse, TokenPair,
    UserTenantMembershipDto,
};
use crate::AppState;

#[derive(Debug, Serialize, ToSchema)]
pub struct MeResponse {
    pub user_id: uuid::Uuid,
    pub email: String,
    pub is_superadmin: bool,
    pub memberships: Vec<UserTenantMembershipDto>,
}

#[utoipa::path(
    post,
    path = "/api/v1/auth/register",
    request_body = RegisterRequest,
    responses((status = 201, description = "Tenant and owner registered"))
)]
pub async fn register(
    State(state): State<AppState>,
    Json(req): Json<RegisterRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<RegisterResponse>>)> {
    let data = auth_service::register(&state, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(data, "Registrasi berhasil")),
    ))
}

#[utoipa::path(
    post,
    path = "/api/v1/auth/login",
    request_body = LoginRequest,
    responses((status = 200, description = "Login success"))
)]
pub async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> AppResult<Json<ApiEnvelope<TokenPair>>> {
    let tokens = auth_service::login(&state, req).await?;
    Ok(Json(ApiEnvelope::ok(tokens, "Login berhasil")))
}

#[utoipa::path(
    post,
    path = "/api/v1/auth/refresh",
    request_body = RefreshRequest,
    responses((status = 200, description = "Tokens rotated"))
)]
pub async fn refresh(
    State(state): State<AppState>,
    Json(req): Json<RefreshRequest>,
) -> AppResult<Json<ApiEnvelope<TokenPair>>> {
    let tokens = auth_service::refresh(&state, req).await?;
    Ok(Json(ApiEnvelope::ok(tokens, "Token diperbarui")))
}

#[utoipa::path(
    post,
    path = "/api/v1/auth/logout",
    request_body = RefreshRequest,
    responses((status = 200, description = "Refresh token revoked"))
)]
pub async fn logout(
    State(state): State<AppState>,
    Json(req): Json<RefreshRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    auth_service::logout(&state, &req.refresh_token).await?;
    Ok(Json(ApiEnvelope::ok((), "Logout berhasil")))
}

#[utoipa::path(
    get,
    path = "/api/v1/auth/me",
    responses((status = 200, description = "Current authenticated user"))
)]
pub async fn me(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<ApiEnvelope<MeResponse>>> {
    let memberships = auth_service::list_user_memberships(&state, user.user_id).await?;
    Ok(Json(ApiEnvelope::ok(
        MeResponse {
            user_id: user.user_id,
            email: user.email,
            is_superadmin: user.is_superadmin,
            memberships,
        },
        "Profil pengguna",
    )))
}
