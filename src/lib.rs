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

use axum::routing::{get, patch, post, put};
use axum::Router;
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use tower_http::trace::TraceLayer;

use crate::config::AppConfig;
use crate::error::AppResult;
use crate::middleware::cors::build_cors_layer;
use crate::routes::{
    admin_routes, auth, billing_routes, health, import_routes, master_routes, media, member_routes,
    openapi, payment_gateway_routes, privacy_routes, tenant_routes, webhook_routes,
};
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
        // Health & OpenAPI
        .route("/health/live", get(health::live))
        .route("/health/ready", get(health::ready))
        .route("/api/v1/openapi.json", get(openapi::openapi_json))
        // Auth & UU PDP privacy
        .route("/api/v1/auth/register", post(auth::register))
        .route("/api/v1/auth/login", post(auth::login))
        .route("/api/v1/auth/refresh", post(auth::refresh))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/api/v1/auth/me", get(auth::me))
        .route(
            "/api/v1/auth/me/export",
            post(privacy_routes::request_export),
        )
        .route(
            "/api/v1/auth/me/delete-request",
            post(privacy_routes::request_delete),
        )
        // Media & Private Assets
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
        // PRD-F-01: Tenant Profile & Multi-Outlet GPS
        .route(
            "/api/v1/tenant/profile",
            get(tenant_routes::get_profile).patch(tenant_routes::update_profile),
        )
        .route(
            "/api/v1/outlets",
            get(tenant_routes::list_outlets).post(tenant_routes::create_outlet),
        )
        .route(
            "/api/v1/outlets/{outlet_id}",
            patch(tenant_routes::update_outlet).delete(tenant_routes::delete_outlet),
        )
        .route(
            "/api/v1/outlets/{outlet_id}/status",
            patch(tenant_routes::update_outlet_status),
        )
        // PRD-F-02: Tenant Members & Outlet Assignments
        .route(
            "/api/v1/tenant/members",
            get(member_routes::list_members).post(member_routes::create_member),
        )
        .route(
            "/api/v1/tenant/members/{membership_id}",
            patch(member_routes::update_member).delete(member_routes::delete_member),
        )
        .route(
            "/api/v1/tenant/members/{membership_id}/outlets",
            put(member_routes::assign_member_outlets),
        )
        // PRD-F-04: 10 Dynamic Masters CRUD
        .route(
            "/api/v1/masters/{entity}",
            get(master_routes::list_master).post(master_routes::create_master),
        )
        .route(
            "/api/v1/masters/{entity}/{id}",
            patch(master_routes::update_master).delete(master_routes::delete_master),
        )
        // PRD-F-23: CSV/XLSX Import Jobs
        .route(
            "/api/v1/imports/{import_type}",
            post(import_routes::create_import_preview),
        )
        .route(
            "/api/v1/imports/{job_id}",
            get(import_routes::get_import_job),
        )
        .route(
            "/api/v1/imports/{job_id}/commit",
            post(import_routes::commit_import_job),
        )
        // PRD-F-03: Superadmin SaaS & Tenant Billing
        .route(
            "/api/v1/admin/plans",
            get(admin_routes::list_plans).post(admin_routes::create_plan),
        )
        .route("/api/v1/admin/tenants", get(admin_routes::list_tenants))
        .route(
            "/api/v1/admin/tenants/{tenant_id}/subscription-override",
            patch(admin_routes::override_subscription),
        )
        .route(
            "/api/v1/billing/subscription",
            get(billing_routes::get_subscription),
        )
        .route(
            "/api/v1/billing/checkout",
            post(billing_routes::checkout_subscription),
        )
        // PRD-F-12: BYO Payment Gateway & Webhook Split
        .route(
            "/api/v1/settings/payment-gateway",
            get(payment_gateway_routes::get_gateway_config)
                .put(payment_gateway_routes::upsert_gateway_config),
        )
        .route(
            "/api/v1/settings/payment-gateway/rotate-webhook-token",
            post(payment_gateway_routes::rotate_webhook_token),
        )
        .route(
            "/api/v1/webhooks/platform/payments/{provider}",
            post(webhook_routes::platform_payment_webhook),
        )
        .route(
            "/api/v1/webhooks/tenants/{webhook_token}/{provider}",
            post(webhook_routes::tenant_payment_webhook),
        )
        .layer(TraceLayer::new_for_http())
        .layer(cors)
        .with_state(state);

    Ok(router)
}
