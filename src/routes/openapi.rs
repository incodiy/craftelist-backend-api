use axum::Json;
use utoipa::OpenApi;

use crate::response::PaginationMeta;
use crate::routes::{auth, health, media};
use crate::services::auth_service::{
    AuthUserDto, LoginRequest, RefreshRequest, RegisterRequest, RegisterResponse, TokenPair,
};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Craftelist API",
        version = "0.1.0",
        description = "Multi-Tenant Bakery SaaS & Omnichannel POS API"
    ),
    paths(
        health::live,
        health::ready,
        auth::register,
        auth::login,
        auth::refresh,
        auth::logout,
        auth::me,
        media::public_media_upload_url,
        media::private_asset_upload_url,
        media::private_asset_signed_url
    ),
    components(schemas(
        PaginationMeta,
        health::HealthStatus,
        RegisterRequest,
        LoginRequest,
        RefreshRequest,
        TokenPair,
        AuthUserDto,
        RegisterResponse,
        auth::MeResponse,
        media::PublicMediaUploadRequest,
        media::PrivateAssetUploadRequest,
        media::PresignedUploadResponse,
        media::SignedGetResponse
    ))
)]
pub struct ApiDoc;

pub async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}
