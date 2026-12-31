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
        data_encryption_key: [9u8; 32],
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

async fn send_json(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    tenant_id: Option<&str>,
    idem: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    if let Some(tid) = tenant_id {
        b = b.header("x-tenant-id", tid);
    }
    if let Some(k) = idem {
        b = b.header("idempotency-key", k);
    }
    let req = if let Some(val) = body {
        b.header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&val).unwrap()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (st, json)
}

#[tokio::test]
async fn pos_audit_cogs_redaction_sync_sterile_is_open_catalog_and_queue() {
    let app = setup_app().await;
    let suffix = Uuid::now_v7().simple().to_string();
    let short = &suffix[suffix.len() - 8..];
    let owner_email = format!("pos-owner-{short}@example.test");
    let cashier_email = format!("pos-cashier-{short}@example.test");
    let slug = format!("bakery-pos-{short}");

    // 1. Register tenant owner
    let (reg_st, reg_body) = send_json(
        &app, "POST", "/api/v1/auth/register", None, None, None,
        Some(json!({
            "email": owner_email, "password": "Password123!",
            "full_name": "Owner POS Audit", "business_name": format!("Bakery POS {short}"),
            "business_slug": slug, "privacy_consent_accepted": true
        })),
    ).await;
    assert_eq!(reg_st, StatusCode::CREATED, "{reg_body}");
    let owner_token = reg_body["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tenant_id = reg_body["data"]["tenant_id"].as_str().unwrap().to_owned();

    // 2. Setup master refs (ensure outlet exists)
    let (_, outlets) = send_json(&app, "GET", "/api/v1/outlets", Some(&owner_token), Some(&tenant_id), None, None).await;
    let outlet_id = if let Some(id) = outlets["data"][0]["id"].as_str() {
        id.to_owned()
    } else {
        let (oc_st, oc_body) = send_json(&app, "POST", "/api/v1/outlets", Some(&owner_token), Some(&tenant_id), None, Some(json!({
            "code": format!("O{short}"), "name": "Outlet Uji POS", "city": "Bandung", "is_open": true
        }))).await;
        assert_eq!(oc_st, StatusCode::CREATED, "{oc_body}");
        oc_body["data"]["id"].as_str().unwrap().to_owned()
    };
    let (cs, cats) = send_json(&app, "POST", "/api/v1/masters/categories", Some(&owner_token), Some(&tenant_id), None, Some(json!({ "category_scope": "BOTH", "name": "Roti" }))).await;
    assert_eq!(cs, StatusCode::CREATED, "{cats}");
    let cat_id = cats["data"]["id"].as_str().unwrap().to_owned();
    let (us, units) = send_json(&app, "POST", "/api/v1/masters/units", Some(&owner_token), Some(&tenant_id), None, Some(json!({ "code": format!("P{short}"), "name": "Pcs", "dimension": "COUNT", "is_base_unit": true }))).await;
    assert_eq!(us, StatusCode::CREATED, "{units}");
    let unit_id = units["data"]["id"].as_str().unwrap().to_owned();
    let (ws, whs) = send_json(&app, "POST", "/api/v1/masters/warehouses", Some(&owner_token), Some(&tenant_id), None, Some(json!({ "outlet_id": outlet_id, "code": format!("W{short}"), "name": "Gudang" }))).await;
    assert_eq!(ws, StatusCode::CREATED, "{whs}");
    let wh_id = whs["data"]["id"].as_str().unwrap().to_owned();
    let (ls, locs) = send_json(&app, "POST", "/api/v1/masters/storage-locations", Some(&owner_token), Some(&tenant_id), None, Some(json!({ "warehouse_id": wh_id, "code": "ETL", "name": "Etalase" }))).await;
    assert_eq!(ls, StatusCode::CREATED, "{locs}");
    let loc_id = locs["data"]["id"].as_str().unwrap().to_owned();
    let (pms_st, pms) = send_json(&app, "POST", "/api/v1/masters/payment-methods", Some(&owner_token), Some(&tenant_id), None, Some(json!({ "code": format!("CSH{short}"), "name": "Tunai", "channel_type": "CASH", "is_offline_allowed": true }))).await;
    assert_eq!(pms_st, StatusCode::CREATED, "{pms}");
    let pm_id = pms["data"]["id"].as_str().unwrap().to_owned();
    let (sps, sups) = send_json(&app, "POST", "/api/v1/masters/suppliers", Some(&owner_token), Some(&tenant_id), None, Some(json!({ "code": format!("SUP{short}"), "name": "Supplier" }))).await;
    assert_eq!(sps, StatusCode::CREATED, "{sups}");
    let sup_id = sups["data"]["id"].as_str().unwrap().to_owned();

    // 3. Create raw material + product w/ recipe + barcode & prep_time_minutes=12
    let (_, raw_res) = send_json(&app, "POST", "/api/v1/inventory-items", Some(&owner_token), Some(&tenant_id), None, Some(json!({
        "sku_code": format!("RM-{short}"), "name": "Tepung", "item_type": "RAW_MATERIAL",
        "category_id": cat_id, "base_unit_id": unit_id, "pack_size_base_qty": "1", "reference_unit_cost": "5000"
    }))).await;
    let raw_id = raw_res["data"]["id"].as_str().unwrap().to_owned();
    let (pr_st, prod_res) = send_json(&app, "POST", "/api/v1/products/with-recipe", Some(&owner_token), Some(&tenant_id), None, Some(json!({
        "product": { "category_id": cat_id, "name": "Roti Uji POS", "slug": format!("roti-uji-{short}"), "is_preorder_enabled": true, "is_ready_stock_enabled": true, "is_published_storefront": true },
        "sku_code": format!("SKU-{short}"), "variant_name": "Box", "base_unit_id": unit_id, "selling_price": "25000",
        "product_fulfillment_mode": "HYBRID", "po_quota_weight": 1,
        "recipe": { "name": "Resep Uji", "expected_yield_qty": "1", "ingredients": [{ "inventory_item_id": raw_id, "qty_per_base_recipe": "1", "scales_with_yield": true, "is_packaging": false }] }
    }))).await;
    assert_eq!(pr_st, StatusCode::CREATED, "{prod_res}");
    let prod_id = prod_res["data"]["id"].as_str().unwrap().to_owned();
    let var_id = prod_res["data"]["variants"][0]["id"].as_str().unwrap().to_owned();
    let fg_item_id = prod_res["data"]["variants"][0]["linked_inventory_item_id"].as_str().unwrap().to_owned();
    let barcode = format!("8991234{short}");
    let (pv_st, pv_body) = send_json(&app, "PATCH", &format!("/api/v1/products/{prod_id}/variants/{var_id}"), Some(&owner_token), Some(&tenant_id), None, Some(json!({ "barcode": barcode, "prep_time_minutes": 12 }))).await;
    assert_eq!(pv_st, StatusCode::OK, "{pv_body}");
    assert_eq!(pv_body["data"]["prep_time_minutes"], 12);

    // Anti-silent-reset check
    let (pv2_st, pv2_body) = send_json(&app, "PATCH", &format!("/api/v1/products/{prod_id}/variants/{var_id}"), Some(&owner_token), Some(&tenant_id), None, Some(json!({ "selling_price": "26000" }))).await;
    assert_eq!(pv2_st, StatusCode::OK, "{pv2_body}");
    assert_eq!(pv2_body["data"]["prep_time_minutes"], 12);

    // Purchase stock so WALK_IN FEFO has 10 pcs
    let (po_st, po_body) = send_json(&app, "POST", "/api/v1/purchases", Some(&owner_token), Some(&tenant_id), Some(&format!("idem-po-{short}")), Some(json!({
        "outlet_id": outlet_id, "supplier_id": sup_id,
        "purchase_date": "2026-12-26", "payment_status": "LUNAS", "paid_amount": "100000", "payment_method_id": pm_id,
        "items": [{
            "inventory_item_id": fg_item_id, "storage_location_id": loc_id, "lot_code": format!("LOT-{short}"),
            "qty_purchased": "10", "qty_base_received": "10", "pack_price": "10000", "actual_total_cost": "100000"
        }]
    }))).await;
    assert_eq!(po_st, StatusCode::CREATED, "{po_body}");

    // 4. Create CASHIER & login
    let (m_st, m_body) = send_json(&app, "POST", "/api/v1/tenant/members", Some(&owner_token), Some(&tenant_id), None, Some(json!({
        "email": cashier_email, "full_name": "Kasir Audit", "password": "Password123!", "role": "CASHIER"
    }))).await;
    assert_eq!(m_st, StatusCode::CREATED, "{m_body}");
    let (_, login_body) = send_json(&app, "POST", "/api/v1/auth/login", None, None, None, Some(json!({ "email": cashier_email, "password": "Password123!" }))).await;
    let cashier_token = login_body["data"]["access_token"].as_str().unwrap().to_owned();

    // 5. Server-side barcode lookup & live outlet stock
    let (cat_st, cat_body) = send_json(&app, "GET", &format!("/api/v1/products?barcode={barcode}&outlet_id={outlet_id}&fulfillment_mode=WALK_IN"), Some(&cashier_token), Some(&tenant_id), None, None).await;
    assert_eq!(cat_st, StatusCode::OK, "{cat_body}");
    assert_eq!(cat_body["data"].as_array().unwrap().len(), 1);
    assert_eq!(cat_body["data"][0]["variants"][0]["available_qty"].as_str().unwrap(), "10.0000");

    // 6. Shift open idempotent replay via client_id
    let shift_client_id = Uuid::now_v7().to_string();
    let (s1_st, s1_body) = send_json(&app, "POST", "/api/v1/shifts/open", Some(&cashier_token), Some(&tenant_id), Some(&format!("sh1-{short}")), Some(json!({ "client_id": shift_client_id, "outlet_id": outlet_id, "opening_cash": "100000" }))).await;
    assert_eq!(s1_st, StatusCode::CREATED, "{s1_body}");
    let (s2_st, s2_body) = send_json(&app, "POST", "/api/v1/shifts/open", Some(&cashier_token), Some(&tenant_id), Some(&format!("sh2-{short}")), Some(json!({ "client_id": shift_client_id, "outlet_id": outlet_id, "opening_cash": "100000" }))).await;
    assert_eq!(s2_st, StatusCode::OK, "{s2_body}");
    assert_eq!(s1_body["data"]["id"], s2_body["data"]["id"]);

    // 7. WALK_IN order + payment -> queue A-001 + COGS redacted for CASHIER, visible for OWNER
    let (o_st, o_body) = send_json(&app, "POST", "/api/v1/orders", Some(&cashier_token), Some(&tenant_id), Some(&format!("ord1-{short}")), Some(json!({
        "outlet_id": outlet_id, "channel": "WEB_POS", "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": var_id, "qty": "2" }]
    }))).await;
    assert_eq!(o_st, StatusCode::CREATED, "{o_body}");
    let order_id = o_body["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(o_body["data"]["queue_label"].as_str().unwrap(), "A-001");
    assert!(o_body["data"]["estimated_ready_at"].is_string());
    assert!(o_body["data"].get("total_direct_cogs_snapshot").is_none(), "CASHIER must not see COGS");

    let total_str = o_body["data"]["total_amount"].as_str().unwrap().to_owned();
    let (pay_st, pay_body) = send_json(&app, "POST", &format!("/api/v1/orders/{order_id}/payments"), Some(&cashier_token), Some(&tenant_id), Some(&format!("pay1-{short}")), Some(json!({ "payment_method_id": pm_id, "payment_kind": "FULL", "amount": total_str }))).await;
    assert_eq!(pay_st, StatusCode::CREATED, "{pay_body}");

    let (_, list_cashier) = send_json(&app, "GET", "/api/v1/orders?per_page=5", Some(&cashier_token), Some(&tenant_id), None, None).await;
    assert!(list_cashier["data"][0].get("total_direct_cogs_snapshot").is_none());
    let (_, list_owner) = send_json(&app, "GET", "/api/v1/orders?per_page=5", Some(&owner_token), Some(&tenant_id), None, None).await;
    assert!(list_owner["data"][0]["total_direct_cogs_snapshot"].is_string(), "OWNER must see COGS");

    // 8. Shift summary returns exact sales
    let (sum_st, sum_body) = send_json(&app, "GET", &format!("/api/v1/shifts/{shift_client_id}/summary"), Some(&cashier_token), Some(&tenant_id), None, None).await;
    assert_eq!(sum_st, StatusCode::OK, "{sum_body}");
    assert_eq!(sum_body["data"]["orders_count"], 1);
    assert_eq!(sum_body["data"]["cash_sales"], total_str);

    // 9. /pos/sync/pull omits cost/valuation fields (P0 #2)
    let (sync_st, sync_body) = send_json(&app, "GET", &format!("/api/v1/pos/sync/pull?outlet_id={outlet_id}"), Some(&cashier_token), Some(&tenant_id), None, None).await;
    assert_eq!(sync_st, StatusCode::OK, "{sync_body}");
    let lots = sync_body["data"]["lots"].as_array().unwrap();
    assert!(!lots.is_empty());
    assert!(lots[0].get("actual_unit_cost").is_none());
    assert!(lots[0].get("remaining_value").is_none());
    assert!(lots[0].get("initial_total_value").is_none());

    // 10. is_open=false blocks WALK_IN (409) but allows PRE_ORDER tomorrow
    let (cl_st, cl_body) = send_json(&app, "PATCH", &format!("/api/v1/outlets/{outlet_id}/status"), Some(&owner_token), Some(&tenant_id), None, Some(json!({ "is_open": false }))).await;
    assert_eq!(cl_st, StatusCode::OK, "{cl_body}");
    let (blk_st, _) = send_json(&app, "POST", "/api/v1/orders", Some(&cashier_token), Some(&tenant_id), Some(&format!("blk-{short}")), Some(json!({
        "outlet_id": outlet_id, "channel": "WEB_POS", "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": var_id, "qty": "1" }]
    }))).await;
    assert_eq!(blk_st, StatusCode::CONFLICT);
    let tomorrow = (chrono::Utc::now().date_naive() + chrono::Duration::days(1)).to_string();
    let (po_ok_st, po_ok_body) = send_json(&app, "POST", "/api/v1/orders", Some(&cashier_token), Some(&tenant_id), Some(&format!("po-tmr-{short}")), Some(json!({
        "outlet_id": outlet_id, "channel": "WEB_POS", "order_type": "PRE_ORDER", "fulfillment_type": "PICKUP",
        "pickup_date": tomorrow, "items": [{ "product_variant_id": var_id, "qty": "1" }]
    }))).await;
    assert_eq!(po_ok_st, StatusCode::CREATED, "{po_ok_body}");
    assert_eq!(po_ok_body["data"]["queue_label"].as_str().unwrap(), "P-001");

    // 11. Guest checkout + tracking + zero-PII queue board under migration 0024 column grants
    let (op_st, op_body) = send_json(&app, "PATCH", &format!("/api/v1/outlets/{outlet_id}/status"), Some(&owner_token), Some(&tenant_id), None, Some(json!({ "is_open": true }))).await;
    assert_eq!(op_st, StatusCode::OK, "{op_body}");
    let (pub_st, pub_body) = send_json(&app, "POST", &format!("/api/v1/public/tenants/{slug}/orders"), None, None, Some(&format!("pub-{short}")), Some(json!({
        "outlet_id": outlet_id, "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "customer_name": "Guest Rahasia", "customer_phone": "081234567890",
        "items": [{ "product_variant_id": var_id, "qty": "1" }]
    }))).await;
    assert_eq!(pub_st, StatusCode::CREATED, "{pub_body}");
    assert_eq!(pub_body["data"]["queue_label"].as_str().unwrap(), "A-002");
    let pub_order_no = pub_body["data"]["order_no"].as_str().unwrap();
    let pub_tok = pub_body["data"]["tracking_token"].as_str().unwrap();
    let (trk_st, trk_body) = send_json(&app, "GET", &format!("/api/v1/public/tenants/{slug}/orders/{pub_order_no}?token={pub_tok}"), None, None, None, None).await;
    assert_eq!(trk_st, StatusCode::OK, "{trk_body}");
    assert_eq!(trk_body["data"]["queue_label"].as_str().unwrap(), "A-002");

    let (qb_st, qb_body) = send_json(&app, "GET", &format!("/api/v1/public/tenants/{slug}/queue?outlet_id={outlet_id}"), None, None, None, None).await;
    assert_eq!(qb_st, StatusCode::OK, "{qb_body}");
    let qb_str = qb_body.to_string();
    assert!(!qb_str.contains("Guest Rahasia"), "Queue board must not leak customer PII");
    assert!(!qb_str.contains("081234567890"), "Queue board must not leak phone PII");

    println!("CLEANUP_TENANT_SLUG={slug}");
}
