use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use craftelist_api::config::AppConfig;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};

async fn setup_app() -> (Router, PgPool) {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL");
    let cfg = AppConfig {
        app_host: "0.0.0.0".to_owned(),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: "live_pg_prod_enh25_jwt_secret_at_least_32_characters_01".to_owned(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 30,
        webhook_signature_secret: "live_pg_prod_enh25_webhook_secret_at_least_32_chars".to_owned(),
        data_encryption_key: [41u8; 32],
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
    let pg = PgPoolOptions::new().max_connections(5).connect(&db_url).await.expect("pg");
    let mig_url = std::env::var("MIGRATION_DATABASE_URL").unwrap_or_else(|_| db_url.clone());
    let admin_pg = PgPoolOptions::new().max_connections(2).connect(&mig_url).await.expect("admin_pg");
    let redis = redis::aio::ConnectionManager::new(redis::Client::open(redis_url).expect("redis"))
        .await.expect("redis conn");
    let router = build_router(AppState {
        config: cfg.clone(),
        pg: pg.clone(),
        redis,
        s3: S3Signer::from_config(&cfg),
    }).expect("router");
    (router, admin_pg)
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
    if !tok.is_empty() { b = b.header(header::AUTHORIZATION, format!("Bearer {tok}")); }
    if !tid.is_empty() { b = b.header("x-tenant-id", tid); }
    if let Some(k) = idem { b = b.header("Idempotency-Key", k); }
    let req = match body {
        Some(val) => b.header(header::CONTENT_TYPE, "application/json").body(Body::from(val.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.expect("bytes");
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (st, val)
}

async fn cleanup_tenant(pg: &PgPool, tid: Uuid) {
    let mut tx = pg.begin().await.expect("tx");
    let tables = [
        "stock_movements", "lot_write_offs", "production_batch_orders", "production_batches",
        "order_item_modifiers", "order_items", "order_payments", "orders", "po_daily_quotas",
        "cashier_shifts", "purchase_order_items", "supplier_payments", "purchase_orders",
        "inventory_lots", "recipe_ingredients", "recipes", "product_modifier_options",
        "product_modifier_groups", "product_variants", "products", "inventory_item_substitution_groups",
        "inventory_items", "substitution_groups", "storage_locations", "warehouses", "suppliers",
        "payment_methods", "waste_reasons", "categories", "units", "outlet_member_assignments",
        "tenant_role_policies", "security_audit_logs", "tenant_memberships", "outlets",
        "expense_categories", "privacy_requests", "privacy_consents",
    ];
    for t in tables {
        let _ = sqlx::query(&format!("DELETE FROM {t} WHERE tenant_id = $1")).bind(tid).execute(&mut *tx).await;
    }
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1").bind(tid).execute(&mut *tx).await;
    let _ = tx.commit().await;
}

#[tokio::test]
async fn t_enh25_rbac_central_kitchen_modifier_isolation_and_crud() {
    let (router, pg) = setup_app().await;
    let full_hex = Uuid::now_v7().simple().to_string();
    let tag = &full_hex[24..];
    let (st, reg) = send(&router, Method::POST, "/api/v1/auth/register", "", "", None, Some(json!({
        "email": format!("e25-{tag}@craftelist.test"),
        "password": "StrongPassword#123",
        "full_name": "Owner E25",
        "business_name": format!("Bakery E25 {tag}"),
        "business_slug": format!("bakery-e25-{tag}"),
        "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "reg: {reg}");
    let tok = reg["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_str = reg["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid = Uuid::parse_str(&tid_str).unwrap();

    // Setup 2 outlets sharing central kitchen warehouse on outlet A
    let (_, o1) = send(&router, Method::POST, "/api/v1/outlets", &tok, &tid_str, None, Some(json!({
        "code": "OUT-A", "name": "Pusat A", "address": "Jl A", "city": "Bandung"
    }))).await;
    let o1_id = o1["data"]["id"].as_str().expect("o1").to_owned();
    let (_, o2) = send(&router, Method::POST, "/api/v1/outlets", &tok, &tid_str, None, Some(json!({
        "code": "OUT-B", "name": "Cabang B", "address": "Jl B", "city": "Bandung"
    }))).await;
    let o2_id = o2["data"]["id"].as_str().expect("o2").to_owned();
    let (_, wh) = send(&router, Method::POST, "/api/v1/masters/warehouses", &tok, &tid_str, None, Some(json!({
        "outlet_id": o1_id, "code": "CK-E25", "name": "Central Kitchen", "is_central_kitchen": true
    }))).await;
    let wh_id = wh["data"]["id"].as_str().expect("wh").to_owned();
    sqlx::query("UPDATE outlets SET production_source_warehouse_id = $1 WHERE tenant_id = $2")
        .bind(Uuid::parse_str(&wh_id).unwrap()).bind(tid).execute(&pg).await.unwrap();
    let (_, loc) = send(&router, Method::POST, "/api/v1/masters/storage-locations", &tok, &tid_str, None, Some(json!({
        "warehouse_id": wh_id, "code": "RAK-CK", "name": "Rak CK", "temperature_zone": "AMBIENT"
    }))).await;
    let loc_id = loc["data"]["id"].as_str().unwrap().to_owned();
    let (_, sup) = send(&router, Method::POST, "/api/v1/masters/suppliers", &tok, &tid_str, None, Some(json!({
        "code": "SUP-E25", "name": "Supplier E25"
    }))).await;
    let sup_id = sup["data"]["id"].as_str().unwrap().to_owned();
    let (_, pms) = send(&router, Method::GET, "/api/v1/masters/payment-methods?page=1&per_page=10", &tok, &tid_str, None, None).await;
    let pm_id = pms["data"][0]["id"].as_str().expect("pm").to_owned();
    let (_, units) = send(&router, Method::GET, "/api/v1/masters/units?page=1&per_page=10", &tok, &tid_str, None, None).await;
    let unit_id = units["data"][0]["id"].as_str().expect("unit").to_owned();
    let (_, cats) = send(&router, Method::GET, "/api/v1/masters/categories?page=1&per_page=10", &tok, &tid_str, None, None).await;
    let cat_id = cats["data"][0]["id"].as_str().expect("cat").to_owned();

    // Kitchen member assigned ONLY to outlet A (tests cost masking + outlet scope)
    let kit_email = format!("kit-{tag}@craftelist.test");
    let (st_k, _) = send(&router, Method::POST, "/api/v1/tenant/members", &tok, &tid_str, None, Some(json!({
        "email": kit_email, "full_name": "Chef E25", "password": "StrongPassword#123",
        "role": "KITCHEN_WAREHOUSE", "outlet_ids": [o1_id]
    }))).await;
    assert_eq!(st_k, StatusCode::CREATED);
    let (_, kit_log) = send(&router, Method::POST, "/api/v1/auth/login", "", "", None, Some(json!({
        "email": kit_email, "password": "StrongPassword#123"
    }))).await;
    let kit_tok = kit_log["data"]["tokens"]["access_token"]
        .as_str()
        .or_else(|| kit_log["data"]["access_token"].as_str())
        .unwrap_or_else(|| panic!("kit login: {kit_log}"))
        .to_owned();

    let (_, raw) = send(&router, Method::POST, "/api/v1/inventory-items", &tok, &tid_str, None, Some(json!({
        "sku_code": "FLR-25", "name": "Flour E25", "item_type": "RAW_MATERIAL",
        "category_id": cat_id, "base_unit_id": unit_id, "reference_unit_cost": "10", "min_stock_alert": "0"
    }))).await;
    let raw_id = raw["data"]["id"].as_str().unwrap().to_owned();
    let (_, fg) = send(&router, Method::POST, "/api/v1/inventory-items", &tok, &tid_str, None, Some(json!({
        "sku_code": "BRW-25", "name": "Brownie E25", "item_type": "FINISHED_GOOD",
        "category_id": cat_id, "base_unit_id": unit_id, "reference_unit_cost": "0", "min_stock_alert": "0",
        "default_shelf_life_days": 5
    }))).await;
    let fg_id = fg["data"]["id"].as_str().unwrap().to_owned();

    // Purchase stock into OUTLET A (Central Kitchen warehouse)
    let today = Utc::now().date_naive();
    let exp = (today + Duration::days(30)).to_string();
    let (st_po, _) = send(&router, Method::POST, "/api/v1/purchases", &tok, &tid_str, Some(&format!("idem-e25-po-{tag}")), Some(json!({
        "outlet_id": o1_id, "supplier_id": sup_id, "purchase_date": today.to_string(),
        "payment_status": "LUNAS", "payment_method_id": pm_id,
        "items": [{ "inventory_item_id": raw_id, "qty_purchased": "1", "qty_base_received": "1000",
            "pack_price": "10000", "actual_total_cost": "10000", "lot_code": format!("LOT-CK-{tag}"),
            "expiry_date": exp, "storage_location_id": loc_id }]
    }))).await;
    assert_eq!(st_po, StatusCode::CREATED);

    let (_, rec) = send(&router, Method::POST, "/api/v1/recipes", &tok, &tid_str, None, Some(json!({
        "output_inventory_item_id": fg_id, "name": "Resep E25", "base_recipe_multiplier": "4",
        "expected_yield_qty": "5",
        "ingredients": [{ "inventory_item_id": raw_id, "qty_per_base_recipe": "100", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    let rid = rec["data"]["id"].as_str().unwrap().to_owned();

    // Create batch on OUTLET B (shares Central Kitchen) with Idempotency-Key replay check
    let idem_create = format!("idem-e25-cr-{tag}");
    let (st_b1, b1) = send(&router, Method::POST, "/api/v1/production/batches", &tok, &tid_str, Some(&idem_create), Some(json!({
        "outlet_id": o2_id, "recipe_id": rid, "multiplier": "4", "notes": "Batch Dago"
    }))).await;
    assert_eq!(st_b1, StatusCode::CREATED, "b1: {b1}");
    let bid = b1["data"]["id"].as_str().unwrap().to_owned();
    let (st_b2, b2) = send(&router, Method::POST, "/api/v1/production/batches", &tok, &tid_str, Some(&idem_create), Some(json!({
        "outlet_id": o2_id, "recipe_id": rid, "multiplier": "4", "notes": "Batch Dago"
    }))).await;
    assert_eq!(st_b2, StatusCode::OK);
    assert_eq!(b2["data"]["id"], bid);

    // Kitchen assigned only to A gets 403 accessing B batch
    let (st_xo, _) = send(&router, Method::GET, &format!("/api/v1/production/batches/{bid}"), &kit_tok, &tid_str, None, None).await;
    assert_eq!(st_xo, StatusCode::FORBIDDEN);

    // Check stock on Outlet B sees Central Kitchen lot (4 * 100 = 400g required vs 1000g avail)
    let (st_chk, chk) = send(&router, Method::GET, &format!("/api/v1/production/batches/{bid}/check-stock"), &tok, &tid_str, None, None).await;
    assert_eq!(st_chk, StatusCode::OK, "chk: {chk}");
    assert_eq!(chk["data"]["all_sufficient"], true);
    assert_eq!(chk["data"]["default_shelf_life_days"], 5);

    // PATCH edit PLANNED batch works; DELETE PLANNED returns 409
    let (st_patch, patched) = send(&router, Method::PATCH, &format!("/api/v1/production/batches/{bid}"), &tok, &tid_str, None, Some(json!({
        "notes": "Batch Dago Revisi"
    }))).await;
    assert_eq!(st_patch, StatusCode::OK);
    assert_eq!(patched["data"]["notes"], "Batch Dago Revisi");
    let (st_del_bad, _) = send(&router, Method::DELETE, &format!("/api/v1/production/batches/{bid}"), &tok, &tid_str, None, None).await;
    assert_eq!(st_del_bad, StatusCode::CONFLICT);

    // Complete batch on Outlet B consuming Central Kitchen stock (400g * Rp10 = Rp4000 -> Rp800/unit)
    send(&router, Method::POST, &format!("/api/v1/production/batches/{bid}/start"), &tok, &tid_str, None, None).await;
    let (st_done, done) = send(&router, Method::POST, &format!("/api/v1/production/batches/{bid}/complete"), &tok, &tid_str, Some(&format!("idem-e25-done-{tag}")), Some(json!({
        "actual_yield_qty": "5", "output_expiry_date": exp, "output_storage_location_id": loc_id
    }))).await;
    assert_eq!(st_done, StatusCode::OK, "complete: {done}");
    assert_eq!(done["data"]["total_actual_material_cost"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(4000));
    assert_eq!(done["data"]["unit_direct_cogs"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(800));

    // Kitchen RBAC cost masking on Outlet A batch list
    let (st_kb, kb) = send(&router, Method::POST, "/api/v1/production/batches", &kit_tok, &tid_str, None, Some(json!({
        "outlet_id": o1_id, "recipe_id": rid, "multiplier": "2"
    }))).await;
    assert_eq!(st_kb, StatusCode::CREATED, "kb: {kb}");
    assert_eq!(kb["data"]["cost_visible"], false);
    assert!(kb["data"]["total_actual_material_cost"].is_null());
    assert!(kb["data"]["unit_direct_cogs"].is_null());

    // Cancel & soft-delete PLANNED kitchen batch works
    let kbid = kb["data"]["id"].as_str().unwrap();
    send(&router, Method::POST, &format!("/api/v1/production/batches/{kbid}/cancel"), &kit_tok, &tid_str, None, None).await;
    let (st_del_ok, _) = send(&router, Method::DELETE, &format!("/api/v1/production/batches/{kbid}"), &kit_tok, &tid_str, None, None).await;
    assert_eq!(st_del_ok, StatusCode::OK);

    // Summary endpoint reflects 1 completed batch cleanly
    let (st_sum, sum) = send(&router, Method::GET, "/api/v1/production/batches/summary", &tok, &tid_str, None, None).await;
    assert_eq!(st_sum, StatusCode::OK);
    assert_eq!(sum["data"]["completed_count"], 1);
    assert_eq!(sum["data"]["total_batches"], 1);

    cleanup_tenant(&pg, tid).await;
}
