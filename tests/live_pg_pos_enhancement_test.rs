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
        data_encryption_key: [11u8; 32],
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

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    tok: &str,
    tid: &str,
    idem: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri)
        .header("authorization", format!("Bearer {tok}"))
        .header("x-tenant-id", tid);
    if let Some(k) = idem { b = b.header("idempotency-key", k); }
    let req = if let Some(val) = body {
        b.header("content-type", "application/json").body(Body::from(val.to_string())).unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    (st, serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})))
}

async fn reg_tenant(app: &Router, label: &str) -> (String, String, String) {
    let suffix = Uuid::now_v7().simple().to_string();
    let short = &suffix[suffix.len() - 8..];
    let slug = format!("enh-{label}-{short}");
    let req = Request::builder().method("POST").uri("/api/v1/auth/register")
        .header("content-type", "application/json")
        .body(Body::from(json!({
            "email": format!("enh-{label}-{short}@example.test"), "password": "Password123!",
            "full_name": "Owner Enh", "business_name": format!("Enh {short}"),
            "business_slug": slug, "privacy_consent_accepted": true
        }).to_string())).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body: Value = serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    (body["data"]["tokens"]["access_token"].as_str().unwrap().to_owned(), body["data"]["tenant_id"].as_str().unwrap().to_owned(), slug)
}

#[tokio::test]
async fn pos_enhancement_sort_zones_couriers_schedule_and_delivery() {
    let app = setup_app().await;
    let (tok_a, tid_a, slug_a) = reg_tenant(&app, "a").await;
    let (tok_b, tid_b, slug_b) = reg_tenant(&app, "b").await;

    // Create 2 outlets in Tenant A
    let (_, o1) = send(&app, "POST", "/api/v1/outlets", &tok_a, &tid_a, None, Some(json!({ "code": "OA1", "name": "Outlet A1", "city": "Bandung", "is_open": true }))).await;
    let (_, o2) = send(&app, "POST", "/api/v1/outlets", &tok_a, &tid_a, None, Some(json!({ "code": "OA2", "name": "Outlet A2", "city": "Cimahi", "is_open": true }))).await;
    let o1_id = o1["data"]["id"].as_str().unwrap();
    let o2_id = o2["data"]["id"].as_str().unwrap();

    // Master refs
    let (_, cats) = send(&app, "GET", "/api/v1/masters/categories", &tok_a, &tid_a, None, None).await;
    let cat_id = cats["data"][0]["id"].as_str().unwrap();
    let (_, units) = send(&app, "GET", "/api/v1/masters/units", &tok_a, &tid_a, None, None).await;
    let unit_id = units["data"][0]["id"].as_str().unwrap();
    let (_, whs) = send(&app, "POST", "/api/v1/masters/warehouses", &tok_a, &tid_a, None, Some(json!({ "outlet_id": o1_id, "code": "WH1", "name": "Gudang" }))).await;
    let wh_id = whs["data"]["id"].as_str().unwrap();
    let (_, locs) = send(&app, "POST", "/api/v1/masters/storage-locations", &tok_a, &tid_a, None, Some(json!({ "warehouse_id": wh_id, "code": "LOC1", "name": "Rak" }))).await;
    let loc_id = locs["data"]["id"].as_str().unwrap();
    let (_, sup) = send(&app, "POST", "/api/v1/masters/suppliers", &tok_a, &tid_a, None, Some(json!({ "code": "SUP1", "name": "Supplier" }))).await;
    let sup_id = sup["data"]["id"].as_str().unwrap();
    let (_, pms) = send(&app, "GET", "/api/v1/masters/payment-methods", &tok_a, &tid_a, None, None).await;
    let pm_id = pms["data"][0]["id"].as_str().unwrap();

    // 1. Cross-outlet delivery zone filter (#12)
    let (z1s, _) = send(&app, "POST", "/api/v1/masters/delivery-zones", &tok_a, &tid_a, None, Some(json!({ "outlet_id": o1_id, "name": "Zone O1", "flat_fee": "10000" }))).await;
    let (z2s, _) = send(&app, "POST", "/api/v1/masters/delivery-zones", &tok_a, &tid_a, None, Some(json!({ "outlet_id": o2_id, "name": "Zone O2", "flat_fee": "20000" }))).await;
    assert_eq!(z1s, StatusCode::CREATED);
    assert_eq!(z2s, StatusCode::CREATED);
    let (_, dz_f) = send(&app, "GET", &format!("/api/v1/masters/delivery-zones?outlet_id={o1_id}"), &tok_a, &tid_a, None, None).await;
    assert_eq!(dz_f["data"].as_array().unwrap().len(), 1);
    assert_eq!(dz_f["data"][0]["name"], "Zone O1");

    // 2. Dynamic Master Couriers CRUD + RLS isolation + anti-silent-reset (#8)
    let (c_st, c_res) = send(&app, "POST", "/api/v1/masters/couriers", &tok_a, &tid_a, None, Some(json!({
        "outlet_id": o1_id, "code": "kur-1", "name": "Kurir Toko", "courier_kind": "INTERNAL",
        "default_fee": "15000", "estimated_minutes": 30, "contact_name": "Budi", "contact_phone": "081111"
    }))).await;
    assert_eq!(c_st, StatusCode::CREATED, "{c_res}");
    let cid = c_res["data"]["id"].as_str().unwrap();
    assert_eq!(c_res["data"]["code"], "KUR-1");

    let (cp_st, cp_res) = send(&app, "PATCH", &format!("/api/v1/masters/couriers/{cid}"), &tok_a, &tid_a, None, Some(json!({ "name": "Kurir Toko Express" }))).await;
    assert_eq!(cp_st, StatusCode::OK, "{cp_res}");
    assert_eq!(cp_res["data"]["default_fee"], "15000.0000");
    assert_eq!(cp_res["data"]["estimated_minutes"], 30);

    // Tenant B cannot see or mutate Tenant A courier
    let (_, c_b) = send(&app, "GET", "/api/v1/masters/couriers", &tok_b, &tid_b, None, None).await;
    assert!(c_b["data"].as_array().unwrap().is_empty());
    let (del_b, _) = send(&app, "DELETE", &format!("/api/v1/masters/couriers/{cid}"), &tok_b, &tid_b, None, None).await;
    assert_eq!(del_b, StatusCode::NOT_FOUND);

    // 3. In-stock-first SQL sort (#4) + po_lead_time_hours & recipe estimated_prep_minutes (#7)
    let (_, raw) = send(&app, "POST", "/api/v1/inventory-items", &tok_a, &tid_a, None, Some(json!({
        "sku_code": "RAW-E", "name": "Tepung", "item_type": "RAW_MATERIAL",
        "category_id": cat_id, "base_unit_id": unit_id, "reference_unit_cost": "100"
    }))).await;
    let raw_id = raw["data"]["id"].as_str().unwrap();

    // Product 1 (older) HAS stock; Product 2 (newer) has NO stock -> Product 1 MUST come FIRST!
    let (_, p_old) = send(&app, "POST", "/api/v1/products/with-recipe", &tok_a, &tid_a, None, Some(json!({
        "product": { "category_id": cat_id, "name": "Ada Stok", "slug": "ada-stok", "is_preorder_enabled": true, "is_ready_stock_enabled": true },
        "sku_code": "STK-OK", "variant_name": "Box", "base_unit_id": unit_id, "selling_price": "40000", "po_quota_weight": 1,
        "recipe": { "name": "Resep Ada", "expected_yield_qty": "1", "ingredients": [{ "inventory_item_id": raw_id, "qty_per_base_recipe": "10", "scales_with_yield": true, "is_packaging": false }] }
    }))).await;
    let p_old_id = p_old["data"]["id"].as_str().unwrap();
    let v_old_id = p_old["data"]["variants"][0]["id"].as_str().unwrap();
    let fg_old_id = p_old["data"]["variants"][0]["linked_inventory_item_id"].as_str().unwrap();
    let (_, _) = send(&app, "POST", "/api/v1/products/with-recipe", &tok_a, &tid_a, None, Some(json!({
        "product": { "category_id": cat_id, "name": "Stok Kosong Terbaru", "slug": "kosong-baru", "is_preorder_enabled": true, "is_ready_stock_enabled": true },
        "sku_code": "STK-ZERO", "variant_name": "Box", "base_unit_id": unit_id, "selling_price": "40000", "po_quota_weight": 1,
        "recipe": { "name": "Resep Kosong", "expected_yield_qty": "1", "ingredients": [{ "inventory_item_id": raw_id, "qty_per_base_recipe": "10", "scales_with_yield": true, "is_packaging": false }] }
    }))).await;

    let today = Utc::now().date_naive().to_string();
    let (pos_st, _) = send(&app, "POST", "/api/v1/purchases", &tok_a, &tid_a, Some("po-enh-1"), Some(json!({
        "outlet_id": o1_id, "supplier_id": sup_id, "purchase_date": today, "payment_status": "LUNAS", "payment_method_id": pm_id,
        "items": [{ "inventory_item_id": fg_old_id, "qty_purchased": "5", "qty_base_received": "5", "pack_price": "10000", "actual_total_cost": "50000", "lot_code": "LOT-ENH", "storage_location_id": loc_id }]
    }))).await;
    assert_eq!(pos_st, StatusCode::CREATED);

    let (_, sorted) = send(&app, "GET", &format!("/api/v1/products?outlet_id={o1_id}&fulfillment_mode=WALK_IN"), &tok_a, &tid_a, None, None).await;
    assert_eq!(sorted["data"][0]["slug"], "ada-stok", "In-stock product must appear before newer zero-stock product");

    // Set prep_time_minutes=15 & po_lead_time_hours=24 (anti-silent-reset)
    let (vp, vpr) = send(&app, "PATCH", &format!("/api/v1/products/{p_old_id}/variants/{v_old_id}"), &tok_a, &tid_a, None, Some(json!({ "prep_time_minutes": 15, "po_lead_time_hours": 24 }))).await;
    assert_eq!(vp, StatusCode::OK, "{vpr}");
    assert_eq!(vpr["data"]["po_lead_time_hours"], 24);
    let (_, vpr2) = send(&app, "PATCH", &format!("/api/v1/products/{p_old_id}/variants/{v_old_id}"), &tok_a, &tid_a, None, Some(json!({ "selling_price": "42000" }))).await;
    assert_eq!(vpr2["data"]["po_lead_time_hours"], 24);

    // 4. Open shift, Walk-In Delivery with courier fallback fee (15000) & IN_PRODUCTION status (#14)
    let (_, sh) = send(&app, "POST", "/api/v1/shifts/open", &tok_a, &tid_a, Some("sh-enh-1"), Some(json!({ "outlet_id": o1_id, "opening_cash": "50000" }))).await;
    let sid = sh["data"]["id"].as_str().unwrap();
    let (os, ord) = send(&app, "POST", "/api/v1/orders", &tok_a, &tid_a, Some("ord-enh-1"), Some(json!({
        "outlet_id": o1_id, "cashier_shift_id": sid, "channel": "WEB_POS",
        "order_type": "WALK_IN", "fulfillment_type": "DELIVERY", "courier_id": cid,
        "delivery_address": "Jl. Dago 10", "items": [{ "product_variant_id": v_old_id, "qty": "1" }]
    }))).await;
    assert_eq!(os, StatusCode::CREATED, "{ord}");
    let oid = ord["data"]["id"].as_str().unwrap();
    assert_eq!(ord["data"]["delivery_fee_amount"], "15000.0000");
    assert_eq!(ord["data"]["delivery_status"], "PENDING_DISPATCH");
    assert_eq!(ord["data"]["courier_name"], "Kurir Toko Express");

    // Full cash pay -> IN_PRODUCTION because prep_time_minutes=15 > 0 (#14)
    let total = ord["data"]["total_amount"].as_str().unwrap();
    let (_, _) = send(&app, "POST", &format!("/api/v1/orders/{oid}/payments"), &tok_a, &tid_a, Some("pay-enh-1"), Some(json!({ "payment_method_id": pm_id, "payment_kind": "FULL", "amount": total }))).await;
    let (_, chk) = send(&app, "GET", &format!("/api/v1/orders/{oid}"), &tok_a, &tid_a, None, None).await;
    assert_eq!(chk["data"]["status"], "IN_PRODUCTION");

    // Active courier DELETE blocked with 409
    let (del_blk, _) = send(&app, "DELETE", &format!("/api/v1/masters/couriers/{cid}"), &tok_a, &tid_a, None, None).await;
    assert_eq!(del_blk, StatusCode::CONFLICT);

    // Delivery tracking PATCH transitions PENDING_DISPATCH -> OUT_FOR_DELIVERY
    let (dl_st, dl_res) = send(&app, "PATCH", &format!("/api/v1/orders/{oid}/delivery"), &tok_a, &tid_a, None, Some(json!({
        "delivery_tracking_ref": "RESI-123", "delivery_status": "OUT_FOR_DELIVERY"
    }))).await;
    assert_eq!(dl_st, StatusCode::OK, "{dl_res}");
    assert_eq!(dl_res["data"]["delivery_status"], "OUT_FOR_DELIVERY");
    assert_eq!(dl_res["data"]["delivery_tracking_ref"], "RESI-123");

    // 5. PO schedule validation: start_date > serving_at rejected 422
    let tmr = Utc::now().date_naive() + Duration::days(1);
    let bad_start = Utc::now().date_naive() + Duration::days(3);
    let (bad_po, _) = send(&app, "POST", "/api/v1/orders", &tok_a, &tid_a, Some("po-bad-sched"), Some(json!({
        "outlet_id": o1_id, "channel": "WEB_POS", "order_type": "PRE_ORDER", "fulfillment_type": "PICKUP",
        "pickup_date": tmr.to_string(), "production_start_date": bad_start.to_string(),
        "items": [{ "product_variant_id": v_old_id, "qty": "1" }]
    }))).await;
    assert_eq!(bad_po, StatusCode::UNPROCESSABLE_ENTITY);

    println!("CLEANUP_TENANT_SLUGS={slug_a},{slug_b}");
}
