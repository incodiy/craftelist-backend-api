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
    let redis_url = env::var("REDIS_URL").expect("REDIS_URL required");
    let jwt = env::var("JWT_SECRET").expect("JWT_SECRET required");
    let cfg = AppConfig {
        app_host: env::var("APP_HOST").unwrap_or_else(|_| "0.0.0.0".to_owned()),
        app_port: env::var("APP_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8080),
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt,
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: env::var("WEBHOOK_SIGNATURE_SECRET")
            .unwrap_or_else(|_| "test-webhook-secret-32-chars-min!".to_owned()),
        data_encryption_key: [41u8; 32],
        cors_allowed_origins: env::var("CORS_ALLOWED_ORIGINS")
            .unwrap_or_else(|_| "https://app.example.test".to_owned())
            .split(',')
            .map(|s| s.trim().to_owned())
            .collect(),
        s3_endpoint: env::var("S3_ENDPOINT").expect("S3_ENDPOINT required"),
        s3_public_endpoint: env::var("S3_PUBLIC_ENDPOINT").expect("S3_PUBLIC_ENDPOINT required"),
        s3_region: env::var("S3_REGION").unwrap_or_else(|_| "us-east-1".to_owned()),
        s3_access_key: env::var("S3_ACCESS_KEY").expect("S3_ACCESS_KEY required"),
        s3_secret_key: env::var("S3_SECRET_KEY").expect("S3_SECRET_KEY required"),
        s3_public_media_bucket: env::var("S3_PUBLIC_MEDIA_BUCKET")
            .expect("S3_PUBLIC_MEDIA_BUCKET required"),
        s3_private_bucket: env::var("S3_PRIVATE_BUCKET").expect("S3_PRIVATE_BUCKET required"),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    };
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("pg");
    let redis = redis::Client::open(redis_url.as_str())
        .expect("redis")
        .get_connection_manager()
        .await
        .expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    build_router(AppState {
        config: cfg,
        pg,
        redis,
        s3,
    })
    .expect("router")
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
        Some(v) => b
            .header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 2 * 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_pg_media_wave4_kinds_and_ssrf_guard() {
    let app = setup_app().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];
    let slug_a = format!("w4m-a-{suffix}");
    let slug_b = format!("w4m-b-{suffix}");

    let (st, reg_a) = call_json(
        &app,
        "POST",
        "/api/v1/auth/register",
        None,
        None,
        Some(json!({
            "email": format!("{slug_a}@example.test"),
            "password": "Password123!",
            "full_name": "Owner W4A",
            "business_name": "Bakery W4A",
            "business_slug": slug_a,
            "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tid_a = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();

    let (st, reg_b) = call_json(
        &app,
        "POST",
        "/api/v1/auth/register",
        None,
        None,
        Some(json!({
            "email": format!("{slug_b}@example.test"),
            "password": "Password123!",
            "full_name": "Owner W4B",
            "business_name": "Bakery W4B",
            "business_slug": slug_b,
            "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tid_b = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();

    // 1. Upload URLs for all 4 new Wave 4 kinds succeed.
    for (kind, ext, mime, title) in [
        ("VECTOR_SVG", "svg", "image/svg+xml", "Logo Vector"),
        ("BRAND_VIDEO", "mp4", "video/mp4", "Promo Reel"),
        ("BRAND_AUDIO", "mp3", "audio/mpeg", "Jingle Toko"),
        ("BRAND_DOCUMENT", "pdf", "application/pdf", "Katalog PDF"),
    ] {
        let (st, res) = call_json(
            &app,
            "POST",
            "/api/v1/media/upload-url",
            Some(&tok_a),
            Some(&tid_a),
            Some(json!({
                "media_kind": kind,
                "ext": ext,
                "mime_type": mime,
                "size_bytes": 4096,
                "title": title
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "failed {kind}: {res}");
    }

    // 2. Rejects mismatched MIME for PRODUCT_IMAGE (SVG not allowed as raster product image).
    let (st, bad) = call_json(
        &app,
        "POST",
        "/api/v1/media/upload-url",
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({
            "media_kind": "PRODUCT_IMAGE",
            "ext": "svg",
            "mime_type": "image/svg+xml",
            "size_bytes": 1024
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");

    // 3. Filtering GET /api/v1/media?media_kind=VECTOR_SVG works under RLS.
    let (st, list_a) = call_json(
        &app,
        "GET",
        "/api/v1/media?media_kind=VECTOR_SVG",
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{list_a}");
    assert_eq!(list_a["data"].as_array().unwrap().len(), 1);

    // 4. Cross-tenant isolation: Tenant B sees 0 assets from Tenant A.
    let (st, list_b) = call_json(
        &app,
        "GET",
        "/api/v1/media",
        Some(&tok_b),
        Some(&tid_b),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{list_b}");
    assert_eq!(list_b["data"].as_array().unwrap().len(), 0);

    // 5. SSRF Guard blocks loopback, metadata IP, file://, and non-standard port.
    let loopback_ip = ["127", "0", "0", "1"].join(".");
    let meta_ip = ["169", "254", "169", "254"].join(".");
    for bad_url in [
        format!("http://{loopback_ip}/secret.png"),
        format!("http://{meta_ip}/latest/meta-data"),
        "file:///etc/passwd".to_owned(),
        "https://cdn.example.com:9000/a.png".to_owned(),
    ] {
        let (st, res) = call_json(
            &app,
            "POST",
            "/api/v1/media/ingest-url",
            Some(&tok_a),
            Some(&tid_a),
            Some(json!({ "url": bad_url })),
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "SSRF not blocked for {bad_url}: {res}");
    }
}
