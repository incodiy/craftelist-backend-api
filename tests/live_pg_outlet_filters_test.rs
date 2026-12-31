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
        data_encryption_key: [13u8; 32],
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
async fn live_pg_global_outlet_filters_work_and_isolate_tenants() {
    let app = setup_app().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];
    let slug_a = format!("of-a-{suffix}");
    let email_a = format!("{slug_a}@example.test");
    let (st, reg_a) = call_json(
        &app, "POST", "/api/v1/auth/register", None, None,
        Some(json!({ "email": email_a, "password": "Password123!", "full_name": "Owner A", "business_name": "Bakery A", "business_slug": slug_a, "privacy_consent_accepted": true })),
    ).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();

    // Create 2 outlets under Tenant A
    let (st, o1) = call_json(&app, "POST", "/api/v1/outlets", Some(&tok_a), Some(&tid_a),
        Some(json!({ "code": "O1", "name": "Cabang Satu" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{o1}");
    let o1_id = o1["data"]["id"].as_str().unwrap().to_owned();
    let (st, o2) = call_json(&app, "POST", "/api/v1/outlets", Some(&tok_a), Some(&tid_a),
        Some(json!({ "code": "O2", "name": "Cabang Dua" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{o2}");
    let o2_id = o2["data"]["id"].as_str().unwrap().to_owned();

    // Warehouses: central kitchen (outlet_id = NULL), W1 (O1), W2 (O2)
    let (st, w_ck) = call_json(&app, "POST", "/api/v1/masters/warehouses", Some(&tok_a), Some(&tid_a),
        Some(json!({ "code": "CK", "name": "Central Kitchen", "is_central_kitchen": true }))).await;
    assert_eq!(st, StatusCode::CREATED, "{w_ck}");
    let w_ck_id = w_ck["data"]["id"].as_str().unwrap().to_owned();
    let (st, w1) = call_json(&app, "POST", "/api/v1/masters/warehouses", Some(&tok_a), Some(&tid_a),
        Some(json!({ "code": "W1", "name": "Gudang O1", "outlet_id": o1_id }))).await;
    assert_eq!(st, StatusCode::CREATED, "{w1}");
    let w1_id = w1["data"]["id"].as_str().unwrap().to_owned();
    let (st, w2) = call_json(&app, "POST", "/api/v1/masters/warehouses", Some(&tok_a), Some(&tid_a),
        Some(json!({ "code": "W2", "name": "Gudang O2", "outlet_id": o2_id }))).await;
    assert_eq!(st, StatusCode::CREATED, "{w2}");
    let w2_id = w2["data"]["id"].as_str().unwrap().to_owned();

    // Verify warehouses filter keeps Central Kitchen + matching outlet only
    let (st, res) = call_json(&app, "GET", &format!("/api/v1/masters/warehouses?per_page=50&outlet_id={o1_id}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let codes: Vec<&str> = res["data"].as_array().unwrap().iter().map(|r| r["code"].as_str().unwrap()).collect();
    assert!(codes.contains(&"CK") && codes.contains(&"W1") && !codes.contains(&"W2"), "got {codes:?}");

    // Storage locations under CK, W1, W2
    for (wid, code) in [(&w_ck_id, "L-CK"), (&w1_id, "L-1"), (&w2_id, "L-2")] {
        let (st, r) = call_json(&app, "POST", "/api/v1/masters/storage-locations", Some(&tok_a), Some(&tid_a),
            Some(json!({ "warehouse_id": wid, "code": code, "name": code }))).await;
        assert_eq!(st, StatusCode::CREATED, "{r}");
    }
    let (st, res) = call_json(&app, "GET", &format!("/api/v1/masters/storage-locations?per_page=50&outlet_id={o1_id}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let lcodes: Vec<&str> = res["data"].as_array().unwrap().iter().map(|r| r["code"].as_str().unwrap()).collect();
    assert!(lcodes.contains(&"L-CK") && lcodes.contains(&"L-1") && !lcodes.contains(&"L-2"), "got {lcodes:?}");

    // Staff members: global Owner (no assignments), Staff O1, Staff O2
    let (st, m1) = call_json(&app, "POST", "/api/v1/tenant/members", Some(&tok_a), Some(&tid_a),
        Some(json!({ "email": format!("s1-{slug_a}@example.test"), "full_name": "Staf O1", "role": "CASHIER", "password": "Password123!", "outlet_ids": [o1_id] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{m1}");
    let (st, m2) = call_json(&app, "POST", "/api/v1/tenant/members", Some(&tok_a), Some(&tid_a),
        Some(json!({ "email": format!("s2-{slug_a}@example.test"), "full_name": "Staf O2", "role": "CASHIER", "password": "Password123!", "outlet_ids": [o2_id] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{m2}");
    let (st, res) = call_json(&app, "GET", &format!("/api/v1/tenant/members?per_page=50&outlet_id={o1_id}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let names: Vec<&str> = res["data"].as_array().unwrap().iter().map(|r| r["full_name"].as_str().unwrap()).collect();
    assert!(names.contains(&"Owner A") && names.contains(&"Staf O1") && !names.contains(&"Staf O2"), "got {names:?}");

    // Cross-tenant isolation: filtering by foreign outlet_id returns only global items (never foreign rows)
    let slug_b = format!("of-b-{suffix}");
    let (st, reg_b) = call_json(
        &app, "POST", "/api/v1/auth/register", None, None,
        Some(json!({ "email": format!("{slug_b}@example.test"), "password": "Password123!", "full_name": "Owner B", "business_name": "Bakery B", "business_slug": slug_b, "privacy_consent_accepted": true })),
    ).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();
    let (st, ob) = call_json(&app, "POST", "/api/v1/outlets", Some(&tok_b), Some(&tid_b),
        Some(json!({ "code": "OB", "name": "Cabang B" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{ob}");
    let ob_id = ob["data"]["id"].as_str().unwrap().to_owned();

    let (st, res) = call_json(&app, "GET", &format!("/api/v1/purchases?per_page=50&outlet_id={ob_id}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert_eq!(res["data"].as_array().unwrap().len(), 0);
}
