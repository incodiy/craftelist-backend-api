use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use craftelist_api::config::AppConfig;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

async fn setup_app() -> Router {
    let db_url = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis_url = env::var("REDIS_URL").unwrap_or_else(|_| "redis://redis:6379/0".to_owned());
    let jwt = env::var("JWT_SECRET").unwrap_or_else(|_| "test-jwt-secret-32-chars-minimum!".to_owned());
    let cfg = AppConfig {
        app_host: "127.0.0.1".to_owned(),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt,
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(),
        data_encryption_key: [23u8; 32],
        cors_allowed_origins: vec!["http://localhost:3102".to_owned()],
        s3_endpoint: "http://minio:9000".to_owned(),
        s3_public_endpoint: "http://localhost:9010".to_owned(),
        s3_region: "us-east-1".to_owned(),
        s3_access_key: "minioadmin".to_owned(),
        s3_secret_key: "minioadmin".to_owned(),
        s3_public_media_bucket: "craftelist-public".to_owned(),
        s3_private_bucket: "craftelist-private".to_owned(),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    };
    let pg = PgPoolOptions::new().max_connections(5).connect(&db_url).await.expect("pg");
    let redis = redis::Client::open(redis_url.as_str()).expect("redis").get_connection_manager().await.expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    build_router(AppState { config: cfg, pg, redis, s3 }).expect("router")
}

async fn call_json(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    tenant: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    if let Some(tid) = tenant {
        b = b.header("X-Tenant-Id", tid);
    }
    let req = match body {
        Some(v) => b.header("Content-Type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 2 * 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_pg_media_library_dedup_usage_guard_trash_and_rls() {
    let app = setup_app().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];
    let slug_a = format!("ml-a-{suffix}");
    let (st, reg_a) = call_json(
        &app, "POST", "/api/v1/auth/register", None, None,
        Some(json!({
            "email": format!("{slug_a}@example.test"),
            "password": "Password123!",
            "full_name": "Owner ML A",
            "business_name": "Bakery ML A",
            "business_slug": slug_a,
            "privacy_consent_accepted": true
        })),
    ).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();

    let slug_b = format!("ml-b-{suffix}");
    let (st, reg_b) = call_json(
        &app, "POST", "/api/v1/auth/register", None, None,
        Some(json!({
            "email": format!("{slug_b}@example.test"),
            "password": "Password123!",
            "full_name": "Owner ML B",
            "business_name": "Bakery ML B",
            "business_slug": slug_b,
            "privacy_consent_accepted": true
        })),
    ).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();

    let sha = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";

    // Upload URL with sha256_hex, title, category
    let (st, up) = call_json(&app, "POST", "/api/v1/media/upload-url", Some(&tok_a), Some(&tid_a),
        Some(json!({
            "media_kind": "PRODUCT_IMAGE",
            "ext": "webp",
            "mime_type": "image/webp",
            "size_bytes": 12345,
            "sha256_hex": sha,
            "title": "Croissant Butter",
            "category": "Produk"
        }))).await;
    assert_eq!(st, StatusCode::OK, "{up}");
    let asset_id = up["data"]["asset_id"].as_str().unwrap().to_owned();

    // List active + filter
    let (st, list) = call_json(&app, "GET", "/api/v1/media?category=Produk&search=croissant", Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{list}");
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    assert_eq!(list["data"][0]["title"], "Croissant Butter");

    // Duplicate check (Tenant A = true, Tenant B = false — RLS isolated!)
    let (st, dup_a) = call_json(&app, "GET", &format!("/api/v1/media/check-duplicate?sha256={sha}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{dup_a}");
    assert_eq!(dup_a["data"]["duplicate"], true);
    let (st, dup_b) = call_json(&app, "GET", &format!("/api/v1/media/check-duplicate?sha256={sha}"), Some(&tok_b), Some(&tid_b), None).await;
    assert_eq!(st, StatusCode::OK, "{dup_b}");
    assert_eq!(dup_b["data"]["duplicate"], false);

    // Anti-silent-reset PATCH
    let (st, pat) = call_json(&app, "PATCH", &format!("/api/v1/media/{asset_id}"), Some(&tok_a), Some(&tid_a),
        Some(json!({ "category": "Roti" }))).await;
    assert_eq!(st, StatusCode::OK, "{pat}");
    assert_eq!(pat["data"]["title"], "Croissant Butter");
    assert_eq!(pat["data"]["category"], "Roti");

    // Cross-tenant PATCH/DELETE rejected 404
    let (st, _) = call_json(&app, "PATCH", &format!("/api/v1/media/{asset_id}"), Some(&tok_b), Some(&tid_b),
        Some(json!({ "title": "Hack" }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call_json(&app, "DELETE", &format!("/api/v1/media/{asset_id}"), Some(&tok_b), Some(&tid_b), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Attach to a product -> usage endpoint lists it & DELETE returns 409 Conflict
    let (st, cats) = call_json(&app, "GET", "/api/v1/masters/categories?per_page=10", Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK);
    let cat_id = cats["data"][0]["id"].as_str().unwrap().to_owned();
    let (st, prod) = call_json(&app, "POST", "/api/v1/products", Some(&tok_a), Some(&tid_a),
        Some(json!({
            "category_id": cat_id,
            "name": "Croissant ML",
            "slug": format!("croissant-ml-{suffix}"),
            "image_asset_id": asset_id
        }))).await;
    assert_eq!(st, StatusCode::CREATED, "{prod}");
    let prod_id = prod["data"]["id"].as_str().unwrap().to_owned();

    let (st, usage) = call_json(&app, "GET", &format!("/api/v1/media/{asset_id}/usage"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{usage}");
    assert_eq!(usage["data"].as_array().unwrap().len(), 1);
    assert_eq!(usage["data"][0]["entity_type"], "PRODUCT");

    let (st, del_block) = call_json(&app, "DELETE", &format!("/api/v1/media/{asset_id}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{del_block}");

    // Detach product image -> soft delete succeeds -> trashed=true -> restore succeeds
    let (st, _) = call_json(&app, "PATCH", &format!("/api/v1/products/{prod_id}"), Some(&tok_a), Some(&tid_a),
        Some(json!({ "clear_image": true }))).await;
    assert_eq!(st, StatusCode::OK);

    let (st, del_ok) = call_json(&app, "DELETE", &format!("/api/v1/media/{asset_id}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{del_ok}");

    let (st, trashed) = call_json(&app, "GET", "/api/v1/media?trashed=true", Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{trashed}");
    assert_eq!(trashed["data"].as_array().unwrap().len(), 1);

    let (st, res_ok) = call_json(&app, "POST", &format!("/api/v1/media/{asset_id}/restore"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{res_ok}");
    assert!(res_ok["data"]["deleted_at"].is_null());
}
