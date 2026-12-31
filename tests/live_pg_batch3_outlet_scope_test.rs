use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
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
        data_encryption_key: [19u8; 32],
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
    if method == "POST" {
        b = b.header("Idempotency-Key", format!("b3-{}", Uuid::now_v7()));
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
async fn live_pg_batch3_promotions_outlet_scope_and_all_outlet_shortage() {
    let app = setup_app().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];
    let slug_a = format!("b3-a-{suffix}");
    let (st, reg_a) = call_json(
        &app, "POST", "/api/v1/auth/register", None, None,
        Some(json!({
            "email": format!("{slug_a}@example.test"),
            "password": "Password123!",
            "full_name": "Owner B3",
            "business_name": "Bakery B3",
            "business_slug": slug_a,
            "privacy_consent_accepted": true
        })),
    ).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();

    let (st, o1) = call_json(&app, "POST", "/api/v1/outlets", Some(&tok_a), Some(&tid_a),
        Some(json!({ "code": "B3O1", "name": "Cabang B3 Satu" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{o1}");
    let o1_id = o1["data"]["id"].as_str().unwrap().to_owned();
    let (st, o2) = call_json(&app, "POST", "/api/v1/outlets", Some(&tok_a), Some(&tid_a),
        Some(json!({ "code": "B3O2", "name": "Cabang B3 Dua" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{o2}");
    let o2_id = o2["data"]["id"].as_str().unwrap().to_owned();

    // Register foreign tenant B to verify cross-tenant outlet_id rejection
    let slug_b = format!("b3-b-{suffix}");
    let (st, reg_b) = call_json(
        &app, "POST", "/api/v1/auth/register", None, None,
        Some(json!({
            "email": format!("{slug_b}@example.test"),
            "password": "Password123!",
            "full_name": "Owner Foreign",
            "business_name": "Foreign Bakery",
            "business_slug": slug_b,
            "privacy_consent_accepted": true
        })),
    ).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();
    let (st, ob) = call_json(&app, "POST", "/api/v1/outlets", Some(&tok_b), Some(&tid_b),
        Some(json!({ "code": "B3OB", "name": "Cabang Foreign" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{ob}");
    let ob_id = ob["data"]["id"].as_str().unwrap().to_owned();

    let vf = (Utc::now() - Duration::hours(1)).to_rfc3339();
    let vu = (Utc::now() + Duration::days(30)).to_rfc3339();

    // Cross-tenant outlet_id must be rejected with 422
    let (st, bad) = call_json(&app, "POST", "/api/v1/promotions", Some(&tok_a), Some(&tid_a),
        Some(json!({
            "outlet_id": ob_id,
            "code": "BADFOREIGN",
            "promo_type": "PERCENT",
            "discount_value": "10",
            "valid_from": vf,
            "valid_until": vu
        }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");

    // Create Global, O1-only, and O2-only promotions
    let (st, _pg) = call_json(&app, "POST", "/api/v1/promotions", Some(&tok_a), Some(&tid_a),
        Some(json!({ "code": "ALLCAB10", "promo_type": "PERCENT", "discount_value": "10", "valid_from": vf, "valid_until": vu }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, p1) = call_json(&app, "POST", "/api/v1/promotions", Some(&tok_a), Some(&tid_a),
        Some(json!({ "outlet_id": o1_id, "code": "O1ONLY15", "promo_type": "PERCENT", "discount_value": "15", "valid_from": vf, "valid_until": vu }))).await;
    assert_eq!(st, StatusCode::CREATED, "{p1}");
    let p1_id = p1["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(p1["data"]["outlet_name"], "Cabang B3 Satu");
    let (st, _p2) = call_json(&app, "POST", "/api/v1/promotions", Some(&tok_a), Some(&tid_a),
        Some(json!({ "outlet_id": o2_id, "code": "O2ONLY20", "promo_type": "PERCENT", "discount_value": "20", "valid_from": vf, "valid_until": vu }))).await;
    assert_eq!(st, StatusCode::CREATED);

    // Filter tenant list by O1: Global + O1 only (NOT O2)
    let (st, res) = call_json(&app, "GET", &format!("/api/v1/promotions?per_page=50&outlet_id={o1_id}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    let codes: Vec<&str> = res["data"].as_array().unwrap().iter().map(|r| r["code"].as_str().unwrap()).collect();
    assert!(codes.contains(&"ALLCAB10") && codes.contains(&"O1ONLY15") && !codes.contains(&"O2ONLY20"), "got {codes:?}");

    // All outlets list returns all 3
    let (st, res_all) = call_json(&app, "GET", "/api/v1/promotions?per_page=50", Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{res_all}");
    assert_eq!(res_all["data"].as_array().unwrap().len(), 3);

    // Public storefront endpoint filters by outlet_id cleanly
    let (st, pub_o1) = call_json(&app, "GET", &format!("/api/v1/public/tenants/{slug_a}/promotions?outlet_id={o1_id}"), None, None, None).await;
    assert_eq!(st, StatusCode::OK, "{pub_o1}");
    let pcodes: Vec<&str> = pub_o1["data"].as_array().unwrap().iter().map(|r| r["code"].as_str().unwrap()).collect();
    assert!(pcodes.contains(&"ALLCAB10") && pcodes.contains(&"O1ONLY15") && !pcodes.contains(&"O2ONLY20"), "got {pcodes:?}");

    // Anti-silent-reset PATCH: toggling is_active MUST preserve outlet_id
    let (st, patched) = call_json(&app, "PATCH", &format!("/api/v1/promotions/{p1_id}"), Some(&tok_a), Some(&tid_a),
        Some(json!({ "is_active": false }))).await;
    assert_eq!(st, StatusCode::OK, "{patched}");
    assert_eq!(patched["data"]["outlet_id"], o1_id);
    assert_eq!(patched["data"]["is_active"], false);

    // Explicit apply_all_outlets=true clears outlet_id to null
    let (st, cleared) = call_json(&app, "PATCH", &format!("/api/v1/promotions/{p1_id}"), Some(&tok_a), Some(&tid_a),
        Some(json!({ "apply_all_outlets": true, "is_active": true }))).await;
    assert_eq!(st, StatusCode::OK, "{cleared}");
    assert!(cleared["data"]["outlet_id"].is_null());

    // Enforce promo outlet scope on order creation (409 Conflict when using O2 promo on O1)
    let (st, cats) = call_json(&app, "GET", "/api/v1/masters/categories?per_page=10", Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{cats}");
    let cat_id = cats["data"].as_array().unwrap().iter()
        .find(|c| c["scope"] == "PRODUCT" || c["scope"] == "BOTH")
        .unwrap_or(&cats["data"][0])["id"].as_str().unwrap().to_owned();
    let (st, units) = call_json(&app, "GET", "/api/v1/masters/units?per_page=10", Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{units}");
    let unit_id = units["data"][0]["id"].as_str().unwrap().to_owned();
    let (st, inv) = call_json(&app, "POST", "/api/v1/inventory-items", Some(&tok_a), Some(&tid_a),
        Some(json!({
            "sku_code": "FG-B3-1",
            "name": "Cake B3 FG",
            "item_type": "FINISHED_GOOD",
            "category_id": cat_id,
            "base_unit_id": unit_id,
            "reference_unit_cost": "15000"
        }))).await;
    assert_eq!(st, StatusCode::CREATED, "{inv}");
    let inv_id = inv["data"]["id"].as_str().unwrap().to_owned();
    let (st, prod) = call_json(&app, "POST", "/api/v1/products", Some(&tok_a), Some(&tid_a),
        Some(json!({
            "category_id": cat_id,
            "name": "Cake B3",
            "slug": format!("cake-b3-{suffix}"),
            "is_preorder_enabled": true
        }))).await;
    assert_eq!(st, StatusCode::CREATED, "{prod}");
    let prod_id = prod["data"]["id"].as_str().unwrap().to_owned();
    let (st, var) = call_json(&app, "POST", &format!("/api/v1/products/{prod_id}/variants"), Some(&tok_a), Some(&tid_a),
        Some(json!({
            "sku_code": "CKB3-R",
            "name": "Reg",
            "linked_inventory_item_id": inv_id,
            "product_fulfillment_mode": "MADE_TO_ORDER_PO",
            "selling_price": "50000"
        }))).await;
    assert_eq!(st, StatusCode::CREATED, "{var}");
    let variant_id = var["data"]["id"].as_str().unwrap().to_owned();
    let pickup = (Utc::now() + Duration::days(2)).format("%Y-%m-%d").to_string();
    let (st, sh_open) = call_json(&app, "POST", "/api/v1/shifts/open", Some(&tok_a), Some(&tid_a),
        Some(json!({ "outlet_id": o1_id, "opening_cash": "100000" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{sh_open}");
    let shift_id = sh_open["data"]["id"].as_str().unwrap().to_owned();
    let (st, ord_err) = call_json(&app, "POST", "/api/v1/orders", Some(&tok_a), Some(&tid_a),
        Some(json!({
            "outlet_id": o1_id,
            "cashier_shift_id": shift_id,
            "channel": "WEB_POS",
            "order_type": "PRE_ORDER",
            "fulfillment_type": "PICKUP",
            "pickup_date": pickup,
            "promo_code": "O2ONLY20",
            "items": [{ "product_variant_id": variant_id, "qty": "1" }]
        }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{ord_err}");
    assert!(ord_err["message"].as_str().unwrap_or("").contains("tidak berlaku untuk outlet ini"), "{ord_err}");

    // Global promo works cleanly on O1
    let (st, ord_ok) = call_json(&app, "POST", "/api/v1/orders", Some(&tok_a), Some(&tid_a),
        Some(json!({
            "outlet_id": o1_id,
            "cashier_shift_id": shift_id,
            "channel": "WEB_POS",
            "order_type": "PRE_ORDER",
            "fulfillment_type": "PICKUP",
            "pickup_date": pickup,
            "promo_code": "ALLCAB10",
            "items": [{ "product_variant_id": variant_id, "qty": "1" }]
        }))).await;
    assert_eq!(st, StatusCode::CREATED, "{ord_ok}");
    assert_eq!(ord_ok["data"]["discount_amount"], "5000.0000");

    // All-outlet material shortages aggregate succeeds without outlet_id
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let next_wk = (Utc::now() + Duration::days(7)).format("%Y-%m-%d").to_string();
    let (st, sh_all) = call_json(&app, "GET", &format!("/api/v1/production/material-shortages?date_from={today}&date_to={next_wk}"), Some(&tok_a), Some(&tid_a), None).await;
    assert_eq!(st, StatusCode::OK, "{sh_all}");
    assert_eq!(sh_all["data"]["is_all_outlets"], true);
    assert_eq!(sh_all["data"]["outlet_count"], 2);
    assert!(sh_all["data"]["source_warehouse_id"].is_null());
}
