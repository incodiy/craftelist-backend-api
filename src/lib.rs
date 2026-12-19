pub mod config;
pub mod db;
#[path = "api_error.rs"]
pub mod error;
pub mod middleware;
pub mod response;
pub mod routes;
pub mod security;
pub mod services;
pub mod storage;
pub mod worker;

use axum::routing::{get, post};
use axum::Router;
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use tower_http::trace::TraceLayer;

use crate::config::AppConfig;
use crate::error::AppResult;
use crate::middleware::cors::build_cors_layer;
use crate::routes::{auth, health, media, openapi};
use crate::storage::s3::S3Signer;

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub pg: PgPool,
    pub redis: ConnectionManager,
    pub s3: S3Signer,
}

pub fn build_router(state: AppState) -> AppResult<Router> {
    let cors = build_cors_layer(&state.config.cors_allowed_origins)?;

    let router = Router::new()
        .route("/health/live", get(health::live))
        .route("/health/ready", get(health::ready))
        .route("/api/v1/openapi.json", get(openapi::openapi_json))
        .route("/api/v1/auth/register", post(auth::register))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/refresh", post(auth::refresh))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/api/v1/auth/me", get(auth::me))
        .route(
            "/api/v1/media/upload-url",
            post(media::public_media_upload_url),
        )
        .route(
            "/api/v1/assets/upload-url",
            post(media::private_asset_upload_url),
        )
        .route(
            "/api/v1/assets/{asset_id}/signed-url",
            get(media::private_asset_signed_url),
        )
        .layer(TraceLayer::new_for_http())
        .layer(cors)
        .with_state(state);

    Ok(router)
}
