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
        data_encryption_key: [31u8; 32],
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
async fn live_pg_product_gallery_and_media_versions_with_rls() {
    let app = setup_app().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];
    let slug_a = format!("w3m-a-{suffix}");
    let (st, reg_a) = call_json(
        &app, "POST", "/api/v1/auth/register", None, None,
        Some(json!({
            "email": format!("{slug_a}@example.test"),
            "password": "Password123!",
            "full_name": "Owner W3",
            "business_name": "Bakery W3",
            "business_slug": slug_a,
            "privacy_consent_accepted": true
        })),
    ).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();

    // Create 2 media assets
    let (st, m1) = call_json(&app, "POST", "/api/v1/media/upload-url", Some(&tok_a), Some(&tid_a),
        Some(json!({ "media_kind": "PRODUCT_IMAGE", "ext": "webp", "mime_type": "image/webp", "size_bytes": 1000, "title": "Foto 1" }))).await;
    assert_eq!(st, StatusCode::OK, "{m1}");
    let m1_id = m1["data"]["asset_id"].as_str().unwrap().to_owned();
    let m1_url = m1["data"]["public_url"].as_str().unwrap().to_owned();

    let (st, m2) = call_json(&app, "POST", "/api/v1/media/upload-url", Some(&tok_a), Some(&tid_a),
        Some(json!({ "media_kind": "PRODUCT_IMAGE", "ext": "webp", "mime_type": "image/webp", "size_bytes": 2000, "title": "Foto 2" }))).await;
    assert_eq!(st, StatusCode::OK, "{m2}");
    let m2_id = m2["data"]["asset_id"].as_str().unwrap().to_owned();
    let m2_url = m2["data"]["public_url"].as_str().unwrap().to_owned();

    // Create product & save multi-image gallery with m2 primary
    let (st, cats) = call_json(&app, "GET", "/api/v1/masters/categories?per_page=5", Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK);
    let cat_id = cats["data"][0]["id"].as_str().unwrap().to_owned();
    let (st, prod) = call_json(&app, "POST", "/api/v1/products", Some(&tok_a), Some(&tid_a),
        Some(json!({ "category_id": cat_id, "name": "Gallery Cake", "slug": format!("gallery-cake-{suffix}"), "is_published_storefront": true }))).await;
    assert_eq!(st, StatusCode::CREATED, "{prod}");
    let prod_id = prod["data"]["id"].as_str().unwrap().to_owned();

    let (st, put_res) = call_json(&app, "PUT", &format!("/api/v1/products/{prod_id}/images"), Some(&tok_a), Some(&tid_a),
        Some(json!({
            "items": [
                { "media_asset_id": m1_id, "sort_order": 1, "is_primary": false },
                { "media_asset_id": m2_id, "sort_order": 0, "is_primary": true }
            ]
        }))).await;
    assert_eq!(st, StatusCode::OK, "{put_res}");
    assert_eq!(put_res["data"].as_array().unwrap().len(), 2);
    assert_eq!(put_res["data"][0]["media_asset_id"], m2_id);
    assert_eq!(put_res["data"][0]["is_primary"], true);

    // Public storefront returns gallery_images ordered primary first
    let (st, pub_res) = call_json(&app, "GET", &format!("/api/v1/public/tenants/{slug_a}/products"), None, None, None).await;
    assert_eq!(st, StatusCode::OK, "{pub_res}");
    let gallery = pub_res["data"][0]["gallery_images"].as_array().unwrap();
    assert_eq!(gallery.len(), 2);
    assert_eq!(gallery[0], m2_url);
    assert_eq!(gallery[1], m1_url);

    // Usage audit blocks deleting m1 (used in product_images gallery!) with 409 Conflict
    let (st, del_m1) = call_json(&app, "DELETE", &format!("/api/v1/media/{m1_id}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{del_m1}");

    // Asset versioning: create v2 from m2 -> auto-snapshots v1 -> rollback to v1
    let (st, v2) = call_json(&app, "POST", &format!("/api/v1/media/{m1_id}/versions"), Some(&tok_a), Some(&tid_a),
        Some(json!({ "source_asset_id": m2_id, "changelog": "Revisi warna foto" }))).await;
    assert_eq!(st, StatusCode::OK, "{v2}");
    assert_eq!(v2["data"]["version_no"], 2);
    assert_eq!(v2["data"]["public_url"], m2_url);

    let (st, vers) = call_json(&app, "GET", &format!("/api/v1/media/{m1_id}/versions"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{vers}");
    assert_eq!(vers["data"].as_array().unwrap().len(), 2);
    let v1_id = vers["data"][1]["id"].as_str().unwrap().to_owned();

    let (st, rb) = call_json(&app, "POST", &format!("/api/v1/media/{m1_id}/versions/{v1_id}/rollback"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{rb}");
    assert_eq!(rb["data"]["version_no"], 1);
    assert_eq!(rb["data"]["public_url"], m1_url);
}
