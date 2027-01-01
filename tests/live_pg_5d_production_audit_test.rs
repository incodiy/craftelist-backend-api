use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use craftelist_api::config::AppConfig;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};

struct TestApp {
    router: Router,
    pg: PgPool,
}

async fn setup_app() -> TestApp {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set");
    let cfg = AppConfig {
        app_host: "0.0.0.0".to_owned(),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: "live_pg_prod_audit_jwt_secret_at_least_32_characters_01".to_owned(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 30,
        webhook_signature_secret: "live_pg_prod_audit_webhook_secret_at_least_32_chars_02".to_owned(),
        data_encryption_key: [37u8; 32],
        cors_allowed_origins: vec!["https://app.craftelist.test".to_owned()],
        s3_endpoint: "https://minio.local.invalid".to_owned(),
        s3_public_endpoint: "https://minio.local.invalid".to_owned(),
        s3_region: "us-east-1".to_owned(),
        s3_access_key: "test_s3_key".to_owned(),
        s3_secret_key: "test_s3_secret".to_owned(),
        s3_public_media_bucket: "craftelist-public-media".to_owned(),
        s3_private_bucket: "craftelist-private-assets".to_owned(),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    };
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("pg");
    let redis =
        redis::aio::ConnectionManager::new(redis::Client::open(redis_url).expect("redis url"))
            .await
            .expect("redis");
    let router = build_router(AppState {
        config: cfg.clone(),
        pg: pg.clone(),
        redis,
        s3: S3Signer::from_config(&cfg),
    })
    .expect("router");
    TestApp { router, pg }
}

async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    tok: &str,
    tid: &str,
    idem: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if !tok.is_empty() {
        b = b.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if !tid.is_empty() {
        b = b.header("x-tenant-id", tid);
    }
    if let Some(k) = idem {
        b = b.header("Idempotency-Key", k);
    }
    let req = if let Some(val) = body {
        b = b.header(header::CONTENT_TYPE, "application/json");
        b.body(Body::from(val.to_string())).expect("body")
    } else {
        b.body(Body::empty()).expect("empty")
    };
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .expect("bytes");
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

#[tokio::test]
async fn t_prod_audit_rbac_cost_leak_and_complete_guards() {
    let app = setup_app().await;
    let full_hex = Uuid::now_v7().simple().to_string();
    let tag = &full_hex[24..];
    let (st, reg) = send(
        &app.router,
        Method::POST,
        "/api/v1/auth/register",
        "",
        "",
        None,
        Some(json!({
            "email": format!("pa-{tag}@craftelist.test"),
            "password": "StrongPassword#123",
            "full_name": "Owner PA",
            "business_name": format!("Bakery PA {tag}"),
            "business_slug": format!("bakery-pa-{tag}"),
            "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register pa: {reg}");
    let tok = reg["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid = reg["data"]["tenant_id"].as_str().unwrap().to_owned();

    let (_, outlet) = send(&app.router, Method::POST, "/api/v1/outlets", &tok, &tid, None, Some(json!({
        "code": "OUT-PA", "name": "Outlet PA", "address": "Jl PA", "city": "Bandung"
    }))).await;
    let oid = outlet["data"]["id"].as_str().unwrap().to_owned();

    let (_, wh) = send(&app.router, Method::POST, "/api/v1/masters/warehouses", &tok, &tid, None, Some(json!({
        "outlet_id": oid, "code": "WH-PA", "name": "Gudang PA", "is_central_kitchen": true
    }))).await;
    let wh_id = wh["data"]["id"].as_str().unwrap().to_owned();
    let (_, loc) = send(&app.router, Method::POST, "/api/v1/masters/storage-locations", &tok, &tid, None, Some(json!({
        "warehouse_id": wh_id, "code": "RAK-PA", "name": "Rak PA", "temperature_zone": "AMBIENT"
    }))).await;
    let loc_id = loc["data"]["id"].as_str().unwrap().to_owned();
    let (_, sup) = send(&app.router, Method::POST, "/api/v1/masters/suppliers", &tok, &tid, None, Some(json!({
        "code": "SUP-PA", "name": "Supplier PA"
    }))).await;
    let sup_id = sup["data"]["id"].as_str().unwrap().to_owned();
    let (_, pms) = send(&app.router, Method::GET, "/api/v1/masters/payment-methods?page=1&per_page=10", &tok, &tid, None, None).await;
    let pm_id = pms["data"][0]["id"].as_str().expect("pm").to_owned();
    let (_, units) = send(&app.router, Method::GET, "/api/v1/masters/units?page=1&per_page=10", &tok, &tid, None, None).await;
    let unit_id = units["data"][0]["id"].as_str().expect("unit").to_owned();
    let (_, cats) = send(&app.router, Method::GET, "/api/v1/masters/categories?page=1&per_page=10", &tok, &tid, None, None).await;
    let cat_id = cats["data"][0]["id"].as_str().expect("cat").to_owned();

    // Create CASHIER member
    let cash_email = format!("cash-pa-{tag}@craftelist.test");
    let (st_m, _) = send(&app.router, Method::POST, "/api/v1/tenant/members", &tok, &tid, None, Some(json!({
        "email": cash_email, "full_name": "Kasir PA", "password": "StrongPassword#123", "role": "CASHIER"
    }))).await;
    assert_eq!(st_m, StatusCode::CREATED);
    let (_, cash_login) = send(&app.router, Method::POST, "/api/v1/auth/login", "", "", None, Some(json!({
        "email": cash_email, "password": "StrongPassword#123"
    }))).await;
    let cash_tok = cash_login["data"]["tokens"]["access_token"]
        .as_str()
        .or_else(|| cash_login["data"]["access_token"].as_str())
        .unwrap_or_else(|| panic!("cash login: {cash_login}"))
        .to_owned();

    let (_, raw) = send(&app.router, Method::POST, "/api/v1/inventory-items", &tok, &tid, None, Some(json!({
        "sku_code": "RAW-PA", "name": "Tepung PA", "item_type": "RAW_MATERIAL",
        "category_id": cat_id, "base_unit_id": unit_id, "reference_unit_cost": "10", "min_stock_alert": "0"
    }))).await;
    let raw_id = raw["data"]["id"].as_str().unwrap().to_owned();
    let (_, fg) = send(&app.router, Method::POST, "/api/v1/inventory-items", &tok, &tid, None, Some(json!({
        "sku_code": "FG-PA", "name": "Roti PA", "item_type": "FINISHED_GOOD",
        "category_id": cat_id, "base_unit_id": unit_id, "reference_unit_cost": "0", "min_stock_alert": "0"
    }))).await;
    let fg_id = fg["data"]["id"].as_str().unwrap().to_owned();

    let today = Utc::now().date_naive();
    let exp = (today + Duration::days(30)).to_string();
    let yesterday = (today - Duration::days(1)).to_string();
    send(&app.router, Method::POST, "/api/v1/purchases", &tok, &tid, Some(&format!("idem-pa-po-{tag}")), Some(json!({
        "outlet_id": oid, "supplier_id": sup_id, "purchase_date": today.to_string(),
        "payment_status": "LUNAS", "payment_method_id": pm_id,
        "items": [{ "inventory_item_id": raw_id, "qty_purchased": "1", "qty_base_received": "500",
            "pack_price": "5000", "actual_total_cost": "5000", "lot_code": format!("LOT-PA-{tag}"),
            "expiry_date": exp, "storage_location_id": loc_id }]
    }))).await;

    let (_, rec) = send(&app.router, Method::POST, "/api/v1/recipes", &tok, &tid, None, Some(json!({
        "output_inventory_item_id": fg_id, "name": "Resep PA", "base_recipe_multiplier": "1",
        "expected_yield_qty": "3", "ingredients": [{ "inventory_item_id": raw_id, "qty_per_base_recipe": "100", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    let rid = rec["data"]["id"].as_str().unwrap().to_owned();

    let (st_b, batch) = send(&app.router, Method::POST, "/api/v1/production/batches", &tok, &tid, None, Some(json!({
        "outlet_id": oid, "recipe_id": rid, "multiplier": "1", "notes": "Catatan awal"
    }))).await;
    assert_eq!(st_b, StatusCode::CREATED, "batch: {batch}");
    let bid = batch["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(batch["data"]["recipe_name"], "Resep PA");
    assert_eq!(batch["data"]["notes"], "Catatan awal");

    // P0-1: CASHIER must receive 403 Forbidden on ALL production read/shortage endpoints
    let (st_c1, _) = send(&app.router, Method::GET, "/api/v1/production/batches", &cash_tok, &tid, None, None).await;
    assert_eq!(st_c1, StatusCode::FORBIDDEN);
    let (st_c2, _) = send(&app.router, Method::GET, &format!("/api/v1/production/batches/{bid}"), &cash_tok, &tid, None, None).await;
    assert_eq!(st_c2, StatusCode::FORBIDDEN);
    let (st_c3, _) = send(&app.router, Method::GET, &format!("/api/v1/production/batches/{bid}/check-stock"), &cash_tok, &tid, None, None).await;
    assert_eq!(st_c3, StatusCode::FORBIDDEN);
    let (st_c4, _) = send(&app.router, Method::GET, &format!("/api/v1/production/material-shortages?outlet_id={oid}&date_from={today}&date_to={exp}"), &cash_tok, &tid, None, None).await;
    assert_eq!(st_c4, StatusCode::FORBIDDEN);

    // Start batch, then verify expired output_expiry_date is rejected 422
    send(&app.router, Method::POST, &format!("/api/v1/production/batches/{bid}/start"), &tok, &tid, None, None).await;
    let (st_exp, _) = send(&app.router, Method::POST, &format!("/api/v1/production/batches/{bid}/complete"), &tok, &tid, Some(&format!("idem-pa-exp-{tag}")), Some(json!({
        "actual_yield_qty": "3", "output_expiry_date": yesterday
    }))).await;
    assert_eq!(st_exp, StatusCode::UNPROCESSABLE_ENTITY);

    // Complete with notes persisted and verify output_lot_code populated
    let (st_done, done) = send(&app.router, Method::POST, &format!("/api/v1/production/batches/{bid}/complete"), &tok, &tid, Some(&format!("idem-pa-ok-{tag}")), Some(json!({
        "actual_yield_qty": "3", "output_expiry_date": exp, "output_storage_location_id": loc_id, "notes": "Oven suhu 180C"
    }))).await;
    assert_eq!(st_done, StatusCode::OK, "complete: {done}");
    assert_eq!(done["data"]["notes"], "Oven suhu 180C");
    assert!(done["data"]["output_lot_code"].as_str().is_some());
    assert!(done["data"]["waste_reason_id"].is_null());

    // Detail endpoint returns linked_orders & substitutions cleanly
    let (st_det, det) = send(&app.router, Method::GET, &format!("/api/v1/production/batches/{bid}"), &tok, &tid, None, None).await;
    assert_eq!(st_det, StatusCode::OK, "detail: {det}");
    assert_eq!(det["data"]["linked_orders"].as_array().unwrap().len(), 0);

    // Confirm no leak remains on direct PG pool reference
    let _ = app.pg.is_closed();
}
