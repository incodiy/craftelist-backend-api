use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use craftelist_api::config::AppConfig;
use craftelist_api::db::build_pg_pool;
use craftelist_api::storage::ObjectStorage;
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
    let res = router
        .clone()
        .oneshot(b.body(req_body).expect("req"))
        .await
        .expect("oneshot");
    let status = res.status();
    let bytes = res.into_body().collect().await.expect("body").to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn live_pg_outlets_audit_guards() {
    let Ok(db_url) = std::env::var("DATABASE_URL") else {
        return;
    };
    if db_url.is_empty() {
        return;
    }
    let cfg = AppConfig::from_env().expect("config");
    let pg = build_pg_pool(&cfg.database_url).await.expect("pg");
    let storage = ObjectStorage::new(&cfg).expect("storage");
    let router = build_router(AppState {
        pg,
        cfg: cfg.clone(),
        storage,
        redis: None,
    });
    let sfx = Uuid::new_v4().simple().to_string()[..8].to_owned();
    let email = format!("outlet-audit-{sfx}@test.local");
    let pw = format!("StrongPass!{sfx}");
    let (st, reg) = send(
        &router,
        Method::POST,
        "/api/v1/auth/register",
        None,
        None,
        Some(json!({
            "email": email,
            "password": pw,
            "full_name": "Outlet Audit Owner",
            "business_name": format!("Bakery {sfx}"),
            "business_slug": format!("oa-{sfx}"),
            "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "register: {reg}");
    let tok = reg["data"]["tokens"]["access_token"].as_str().expect("tok").to_owned();
    let tid = reg["data"]["tenant_id"].as_str().expect("tid").to_owned();

    let (st, created) = send(
        &router,
        Method::POST,
        "/api/v1/outlets",
        Some(&tok),
        Some(&tid),
        Some(json!({
            "code": format!("OA-{sfx}"),
            "name": "Outlet Audit 1",
            "address": "Jl. Audit No. 1",
            "city": "Bandung",
            "district": "Coblong",
            "latitude": "-6.8901234",
            "longitude": "107.6123456",
            "daily_po_quota": 30,
            "po_cutoff_time": "15:30",
            "po_reservation_ttl_minutes": 60
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create 201: {created}");
    let oid = created["data"]["id"].as_str().expect("oid").to_owned();
    let orig_qr = created["data"]["qr_token"].as_str().expect("qr").to_owned();

    // Duplicate code -> 409 Conflict (not 500)
    let (st, _) = send(
        &router,
        Method::POST,
        "/api/v1/outlets",
        Some(&tok),
        Some(&tid),
        Some(json!({ "code": format!("OA-{sfx}"), "name": "Dup Outlet" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "duplicate code must be 409");

    // Partial PATCH must preserve coordinates, district & PO rules (Anti-Silent-Reset)
    let (st, patched) = send(
        &router,
        Method::PATCH,
        &format!("/api/v1/outlets/{oid}"),
        Some(&tok),
        Some(&tid),
        Some(json!({ "name": "Outlet Audit Renamed" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "partial patch: {patched}");
    assert_eq!(patched["data"]["latitude"].as_str(), Some("-6.8901234"));
    assert_eq!(patched["data"]["longitude"].as_str(), Some("107.6123456"));
    assert_eq!(patched["data"]["district"].as_str(), Some("Coblong"));
    assert_eq!(patched["data"]["daily_po_quota"].as_i64(), Some(30));
    assert_eq!(patched["data"]["po_cutoff_time"].as_str(), Some("15:30"));

    // GET detail works
    let (st, detail) = send(
        &router,
        Method::GET,
        &format!("/api/v1/outlets/{oid}"),
        Some(&tok),
        Some(&tid),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "get detail: {detail}");

    // Foreign/non-existent warehouse rejected 422
    let (st, _) = send(
        &router,
        Method::PATCH,
        &format!("/api/v1/outlets/{oid}"),
        Some(&tok),
        Some(&tid),
        Some(json!({ "production_source_warehouse_id": Uuid::new_v4() })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "foreign warehouse 422");

    // Rotate QR token changes token
    let (st, rot) = send(
        &router,
        Method::POST,
        &format!("/api/v1/outlets/{oid}/rotate-qr"),
        Some(&tok),
        Some(&tid),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "rotate qr: {rot}");
    assert_ne!(rot["data"]["qr_token"].as_str(), Some(orig_qr.as_str()));

    // Clean outlet without open shift/active orders can be soft-deleted
    let (st, _) = send(
        &router,
        Method::DELETE,
        &format!("/api/v1/outlets/{oid}"),
        Some(&tok),
        Some(&tid),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "delete clean outlet");
}
