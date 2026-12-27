use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use craftelist_api::config::AppConfig;
use craftelist_api::db::create_pg_pool;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};

async fn send(
    router: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    tenant_id: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if let Some(tid) = tenant_id {
        b = b.header("X-Tenant-Id", tid);
    }
    let req_body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let res = router.clone().oneshot(b.body(req_body).expect("req")).await.expect("oneshot");
    let st = res.status();
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.expect("body");
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_pg_masters_audit_guards() {
    let Ok(db_url) = std::env::var("DATABASE_URL") else { return };
    if db_url.is_empty() { return; }
    let cfg = AppConfig::from_env().expect("cfg");
    let pg = create_pg_pool(&cfg).await.expect("pg");
    let redis = redis::Client::open(cfg.redis_url.as_str())
        .expect("redis")
        .get_connection_manager()
        .await
        .expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let router = build_router(AppState { pg, config: cfg, s3, redis }).expect("router");

    let sfx = Uuid::new_v4().simple().to_string()[..8].to_owned();
    let (st, reg) = send(
        &router, Method::POST, "/api/v1/auth/register", None, None,
        Some(json!({
            "email": format!("ma-{sfx}@test.local"),
            "password": format!("StrongPass!{sfx}"),
            "full_name": "Master Audit",
            "business_name": format!("MA {sfx}"),
            "business_slug": format!("ma-{sfx}"),
            "privacy_consent_accepted": true
        })),
    ).await;
    assert_eq!(st, StatusCode::OK, "register: {reg}");
    let tok = reg["data"]["tokens"]["access_token"].as_str().expect("tok").to_owned();
    let tid = reg["data"]["tenant_id"].as_str().expect("tid").to_owned();

    // Create unit -> 201, duplicate -> 409, invalid enum -> 422
    let (st, u1) = send(&router, Method::POST, "/api/v1/masters/units", Some(&tok), Some(&tid),
        Some(json!({ "code": format!("u{sfx}"), "name": "Unit Audit", "dimension": "MASS", "is_base_unit": true }))).await;
    assert_eq!(st, StatusCode::CREATED, "unit 201: {u1}");
    let uid = u1["data"]["id"].as_str().expect("uid").to_owned();

    let (st, _) = send(&router, Method::POST, "/api/v1/masters/units", Some(&tok), Some(&tid),
        Some(json!({ "code": format!("u{sfx}"), "name": "Dup", "dimension": "MASS" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "duplicate unit must be 409");

    let (st, _) = send(&router, Method::POST, "/api/v1/masters/units", Some(&tok), Some(&tid),
        Some(json!({ "code": format!("x{sfx}"), "name": "Bad", "dimension": "INVALID" }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "bad enum must be 422");

    // Partial PATCH preserves is_base_unit
    let (st, up) = send(&router, Method::PATCH, &format!("/api/v1/masters/units/{uid}"), Some(&tok), Some(&tid),
        Some(json!({ "name": "Unit Renamed" }))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(up["data"]["is_base_unit"].as_bool(), Some(true));

    // Self-conversion rejected 422
    let (st, _) = send(&router, Method::POST, "/api/v1/masters/unit-conversions", Some(&tok), Some(&tid),
        Some(json!({ "from_unit_id": uid, "to_unit_id": uid, "factor": "1" }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "self conversion 422");

    // Payment method persists bank fields & detail GET works
    let (st, pm) = send(&router, Method::POST, "/api/v1/masters/payment-methods", Some(&tok), Some(&tid),
        Some(json!({ "code": format!("TRF-{sfx}"), "name": "Transfer BCA", "channel_type": "MANUAL_TRANSFER", "requires_manual_verification": true, "account_number": "1234567890", "account_holder": "CV Bakery" }))).await;
    assert_eq!(st, StatusCode::CREATED, "pm 201: {pm}");
    let pmid = pm["data"]["id"].as_str().expect("pmid");
    let (st, pm_get) = send(&router, Method::GET, &format!("/api/v1/masters/payment-methods/{pmid}"), Some(&tok), Some(&tid), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pm_get["data"]["account_number"].as_str(), Some("1234567890"));
}
