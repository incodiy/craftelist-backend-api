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

struct TenantFixture {
    tok: String,
    tid: String,
    outlet_id: String,
    wh_id: String,
    loc_id: String,
    supplier_id: String,
    waste_reason_id: String,
    cat_id: String,
    unit_id: String,
    payment_method_id: String,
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
        jwt_secret: "live_pg_5d_jwt_secret_at_least_32_characters_long_001".to_owned(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 30,
        webhook_signature_secret: "live_pg_5d_webhook_secret_at_least_32_characters_002".to_owned(),
        data_encryption_key: [31u8; 32],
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

async fn create_tenant_fixture(app: &TestApp, label: &str) -> TenantFixture {
    let tag = &Uuid::now_v7().simple().to_string()[..8];
    let (st, reg) = send(
        &app.router,
        Method::POST,
        "/api/v1/auth/register",
        "",
        "",
        None,
        Some(json!({
            "email": format!("{label}-{tag}@craftelist.test"),
            "password": "PasswordKu!2026",
            "full_name": format!("Owner {label}"),
            "business_name": format!("Bakery {label} {tag}"),
            "business_slug": format!("bakery-{}-{tag}", label.replace('_', "-")),
            "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register {label}: {reg}");
    let tid = reg["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tok = reg["data"]["tokens"]["access_token"]
        .as_str()
        .unwrap()
        .to_owned();

    let (_, outlets) = send(
        &app.router,
        Method::GET,
        "/api/v1/outlets?page=1&per_page=10",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let outlet_id = if let Some(id) = outlets["data"][0]["id"].as_str() {
        id.to_owned()
    } else {
        let (st, c) = send(
            &app.router,
            Method::POST,
            "/api/v1/outlets",
            &tok,
            &tid,
            None,
            Some(json!({
                "code": "OUT-MAIN", "name": "Outlet Utama",
                "address": "Jl. Bakery No. 1", "city": "Jakarta"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED, "create outlet: {c}");
        c["data"]["id"].as_str().unwrap().to_owned()
    };
    let (_, whs) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/warehouses?page=1&per_page=10",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let wh_id = if let Some(id) = whs["data"][0]["id"].as_str() {
        id.to_owned()
    } else {
        let (st, c) = send(
            &app.router,
            Method::POST,
            "/api/v1/masters/warehouses",
            &tok,
            &tid,
            None,
            Some(json!({
                "outlet_id": outlet_id, "code": "WH-MAIN",
                "name": "Gudang Utama", "is_central_kitchen": true
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "create warehouse: {c}");
        c["data"]["id"].as_str().unwrap().to_owned()
    };
    let (_, locs) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/storage-locations?page=1&per_page=10",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let loc_id = if let Some(id) = locs["data"][0]["id"].as_str() {
        id.to_owned()
    } else {
        let (_, c) = send(&app.router, Method::POST, "/api/v1/masters/storage-locations", &tok, &tid, None, Some(json!({
            "warehouse_id": wh_id, "code": "RAK-A", "name": "Rak Utama", "temperature_zone": "AMBIENT"
        }))).await;
        c["data"]["id"].as_str().unwrap().to_owned()
    };
    let (_, sup) = send(
        &app.router,
        Method::POST,
        "/api/v1/masters/suppliers",
        &tok,
        &tid,
        None,
        Some(json!({
            "code": "SUP-1", "name": "Pemasok Bahan Utama"
        })),
    )
    .await;
    let supplier_id = sup["data"]["id"].as_str().unwrap().to_owned();
    let (_, wrs) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/waste-reasons?page=1&per_page=10",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let waste_reason_id = if let Some(id) = wrs["data"][0]["id"].as_str() {
        id.to_owned()
    } else {
        let (_, c) = send(&app.router, Method::POST, "/api/v1/masters/waste-reasons", &tok, &tid, None, Some(json!({
            "code": "GOSONG", "name": "Gosong Oven", "affects_pnl_expense": true, "is_active": true
        }))).await;
        c["data"]["id"].as_str().unwrap().to_owned()
    };
    let (_, cats) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/categories?page=1&per_page=10",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let cat_id = cats["data"][0]["id"].as_str().unwrap().to_owned();
    let (_, units) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/units?page=1&per_page=10",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let unit_id = units["data"][0]["id"].as_str().unwrap().to_owned();
    let (_, pms) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/payment-methods?page=1&per_page=10",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let payment_method_id = if let Some(id) = pms["data"][0]["id"].as_str() {
        id.to_owned()
    } else {
        let (_, c) = send(
            &app.router,
            Method::POST,
            "/api/v1/masters/payment-methods",
            &tok,
            &tid,
            None,
            Some(json!({
                "code": "TUNAI", "name": "Tunai", "channel_type": "CASH",
                "is_offline_allowed": true, "requires_manual_verification": false
            })),
        )
        .await;
        c["data"]["id"].as_str().unwrap().to_owned()
    };
    TenantFixture {
        tok,
        tid,
        outlet_id,
        wh_id,
        loc_id,
        supplier_id,
        waste_reason_id,
        cat_id,
        unit_id,
        payment_method_id,
    }
}

async fn new_item(
    app: &TestApp,
    f: &TenantFixture,
    sku: &str,
    name: &str,
    item_type: &str,
    cost: &str,
    min_alert: &str,
) -> String {
    let (st, res) = send(
        &app.router,
        Method::POST,
        "/api/v1/inventory-items",
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "sku_code": sku, "name": name, "item_type": item_type, "category_id": f.cat_id,
            "base_unit_id": f.unit_id, "pack_size_base_qty": "1", "reference_unit_cost": cost,
            "min_stock_alert": min_alert
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "item {sku}: {res}");
    res["data"]["id"].as_str().unwrap().to_owned()
}

struct BuyLotSpec<'a> {
    idem: &'a str,
    item_id: &'a str,
    lot_code: &'a str,
    qty: &'a str,
    total_cost: &'a str,
    exp: Option<String>,
    update_ref: bool,
}

async fn buy_lot(app: &TestApp, f: &TenantFixture, s: BuyLotSpec<'_>) -> (StatusCode, Value) {
    let today = Utc::now().date_naive().to_string();
    send(
        &app.router,
        Method::POST,
        "/api/v1/purchases",
        &f.tok,
        &f.tid,
        Some(s.idem),
        Some(json!({
            "outlet_id": f.outlet_id, "supplier_id": f.supplier_id, "purchase_date": today,
            "payment_status": "LUNAS", "payment_method_id": f.payment_method_id,
            "items": [{
                "inventory_item_id": s.item_id, "qty_purchased": "1", "qty_base_received": s.qty,
                "pack_price": s.total_cost, "actual_total_cost": s.total_cost,
                "update_reference_cost": s.update_ref, "lot_code": s.lot_code,
                "expiry_date": s.exp, "storage_location_id": f.loc_id
            }]
        })),
    )
    .await
}

async fn new_recipe(
    app: &TestApp,
    f: &TenantFixture,
    fg_id: &str,
    raw_id: &str,
    qty_per_base: &str,
) -> String {
    let (st, res) = send(&app.router, Method::POST, "/api/v1/recipes", &f.tok, &f.tid, None, Some(json!({
        "output_inventory_item_id": fg_id, "name": "Resep Uji 5D",
        "base_recipe_multiplier": "1", "expected_yield_qty": "1",
        "ingredients": [{ "inventory_item_id": raw_id, "qty_per_base_recipe": qty_per_base, "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "recipe: {res}");
    res["data"]["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn t_5d_01_purchase_idempotency_ref_cost_and_fefo_list() {
    let app = setup_app().await;
    let f = create_tenant_fixture(&app, "p5d1").await;
    let raw = new_item(&app, &f, "FLR-01", "Tepung", "RAW_MATERIAL", "10", "500").await;
    let later = (Utc::now().date_naive() + Duration::days(30)).to_string();
    let sooner = (Utc::now().date_naive() + Duration::days(5)).to_string();

    let (st1, po1) = buy_lot(
        &app,
        &f,
        BuyLotSpec {
            idem: "idem-po-0001",
            item_id: &raw,
            lot_code: "LOT-LATER",
            qty: "100",
            total_cost: "2000",
            exp: Some(later),
            update_ref: true,
        },
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "po1: {po1}");
    let (st_dup, po_dup) = buy_lot(
        &app,
        &f,
        BuyLotSpec {
            idem: "idem-po-0001",
            item_id: &raw,
            lot_code: "LOT-LATER",
            qty: "100",
            total_cost: "2000",
            exp: None,
            update_ref: true,
        },
    )
    .await;
    assert_eq!(st_dup, StatusCode::OK, "replay must 200: {po_dup}");
    assert_eq!(po1["data"]["id"], po_dup["data"]["id"]);

    let (st2, _) = buy_lot(
        &app,
        &f,
        BuyLotSpec {
            idem: "idem-po-0002",
            item_id: &raw,
            lot_code: "LOT-SOONER",
            qty: "100",
            total_cost: "2500",
            exp: Some(sooner),
            update_ref: true,
        },
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED);

    let (_, items) = send(
        &app.router,
        Method::GET,
        "/api/v1/inventory-items",
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    assert_eq!(
        items["data"][0]["reference_unit_cost"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::Decimal::from(25)
    );

    let (st, lots) = send(
        &app.router,
        Method::GET,
        "/api/v1/inventory/lots",
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let arr = lots["data"].as_array().unwrap();
    assert_eq!(arr.len(), 2, "replay must not duplicate lot");
    assert_eq!(arr[0]["lot_code"], "LOT-SOONER", "strict FEFO ordering");
}

#[tokio::test]
async fn t_5d_02_fefo_residual_absorption_ac2_and_expired_skip() {
    let app = setup_app().await;
    let f = create_tenant_fixture(&app, "p5d2").await;
    let raw = new_item(&app, &f, "CAC-01", "Cacao", "RAW_MATERIAL", "30", "0").await;
    let fg = new_item(
        &app,
        &f,
        "FG-AC2",
        "Brownies AC2",
        "FINISHED_GOOD",
        "0",
        "0",
    )
    .await;
    let expired_date = Utc::now().date_naive() - Duration::days(2);
    let valid = (Utc::now().date_naive() + Duration::days(10)).to_string();

    let (st_exp, _) = buy_lot(
        &app,
        &f,
        BuyLotSpec {
            idem: "idem-exp-0001",
            item_id: &raw,
            lot_code: "LOT-EXPIRED",
            qty: "500",
            total_cost: "5000",
            exp: Some(valid.clone()),
            update_ref: false,
        },
    )
    .await;
    assert_eq!(st_exp, StatusCode::CREATED);
    // Simulate time passing so LOT-EXPIRED becomes expired while keeping POST /purchases SP-02 strict.
    let mig_url = std::env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let admin = sqlx::PgPool::connect(&mig_url).await.unwrap();
    sqlx::query("UPDATE inventory_lots SET expiry_date=$1 WHERE tenant_id=$2::uuid AND lot_code='LOT-EXPIRED'")
        .bind(expired_date)
        .bind(&f.tid)
        .execute(&admin)
        .await
        .unwrap();
    buy_lot(
        &app,
        &f,
        BuyLotSpec {
            idem: "idem-val-0001",
            item_id: &raw,
            lot_code: "LOT-300G",
            qty: "300",
            total_cost: "10000",
            exp: Some(valid),
            update_ref: false,
        },
    )
    .await;
    let rid = new_recipe(&app, &f, &fg, &raw, "100").await;

    let mut total_batch_cost = rust_decimal::Decimal::ZERO;
    for i in 1..=3 {
        let (_, b) = send(
            &app.router,
            Method::POST,
            "/api/v1/production/batches",
            &f.tok,
            &f.tid,
            None,
            Some(json!({
                "outlet_id": f.outlet_id, "recipe_id": rid, "multiplier": "1"
            })),
        )
        .await;
        let bid = b["data"]["id"].as_str().unwrap();
        let (_, chk) = send(
            &app.router,
            Method::GET,
            &format!("/api/v1/production/batches/{bid}/check-stock"),
            &f.tok,
            &f.tid,
            None,
            None,
        )
        .await;
        assert_eq!(chk["data"]["all_sufficient"], true);
        let (_, _) = send(
            &app.router,
            Method::POST,
            &format!("/api/v1/production/batches/{bid}/start"),
            &f.tok,
            &f.tid,
            None,
            None,
        )
        .await;
        let (st, done) = send(
            &app.router,
            Method::POST,
            &format!("/api/v1/production/batches/{bid}/complete"),
            &f.tok,
            &f.tid,
            Some(&format!("idem-ac2-000{i}")),
            Some(json!({
                "actual_yield_qty": "1"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "complete #{i}: {done}");
        total_batch_cost += done["data"]["total_actual_material_cost"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap();
    }
    assert_eq!(
        total_batch_cost.to_string(),
        "10000.0000",
        "0g == Rp 0 zero penny drift"
    );

    let (_, lots) = send(
        &app.router,
        Method::GET,
        "/api/v1/inventory/lots",
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    let valid_lot = lots["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lot_code"] == "LOT-300G")
        .unwrap();
    assert_eq!(
        valid_lot["qty_remaining"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::Decimal::ZERO
    );
    assert_eq!(
        valid_lot["remaining_value"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::Decimal::ZERO
    );
    let exp_lot = lots["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lot_code"] == "LOT-EXPIRED")
        .unwrap();
    assert_eq!(
        exp_lot["qty_remaining"], "500.0000",
        "expired lot untouched"
    );
}

#[tokio::test]
async fn t_5d_03_production_lifecycle_and_409_guards() {
    let app = setup_app().await;
    let f = create_tenant_fixture(&app, "p5d3").await;
    let raw = new_item(&app, &f, "SGR-01", "Gula", "RAW_MATERIAL", "20", "0").await;
    let fg = new_item(&app, &f, "FG-LC", "Cake LC", "FINISHED_GOOD", "0", "0").await;
    buy_lot(
        &app,
        &f,
        BuyLotSpec {
            idem: "idem-lc-po01",
            item_id: &raw,
            lot_code: "LOT-GULA",
            qty: "200",
            total_cost: "4000",
            exp: None,
            update_ref: false,
        },
    )
    .await;
    let rid = new_recipe(&app, &f, &fg, &raw, "100").await;

    let (st, b) = send(
        &app.router,
        Method::POST,
        "/api/v1/production/batches",
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "outlet_id": f.outlet_id, "recipe_id": rid, "multiplier": "1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let bid = b["data"]["id"].as_str().unwrap();

    // Illegal jump PLANNED -> complete must 409
    let (st_ill, _) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/production/batches/{bid}/complete"),
        &f.tok,
        &f.tid,
        Some("idem-ill-0001"),
        Some(json!({
            "actual_yield_qty": "2"
        })),
    )
    .await;
    assert_eq!(st_ill, StatusCode::CONFLICT);

    let (st, _) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/production/batches/{bid}/start"),
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, done) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/production/batches/{bid}/complete"),
        &f.tok,
        &f.tid,
        Some("idem-lc-done1"),
        Some(json!({
            "actual_yield_qty": "2"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "complete: {done}");
    assert_eq!(done["data"]["status"], "COMPLETED");
    assert_eq!(done["data"]["unit_direct_cogs"], "1000.0000");
    assert!(done["data"]["output_lot_id"].as_str().is_some());

    // Illegal COMPLETED -> cancel must 409
    let (st_c, _) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/production/batches/{bid}/cancel"),
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    assert_eq!(st_c, StatusCode::CONFLICT);
}

#[tokio::test]
async fn t_5d_04_actual_yield_zero_ac5_single_source_waste() {
    let app = setup_app().await;
    let f = create_tenant_fixture(&app, "p5d4").await;
    let raw = new_item(&app, &f, "CHOC-1", "Cokelat", "RAW_MATERIAL", "80", "0").await;
    let fg = new_item(
        &app,
        &f,
        "FG-FAIL",
        "Brownies Gagal",
        "FINISHED_GOOD",
        "0",
        "0",
    )
    .await;
    buy_lot(
        &app,
        &f,
        BuyLotSpec {
            idem: "idem-fail-po1",
            item_id: &raw,
            lot_code: "LOT-CHOC",
            qty: "100",
            total_cost: "8000",
            exp: None,
            update_ref: false,
        },
    )
    .await;
    let rid = new_recipe(&app, &f, &fg, &raw, "50").await;

    let (_, b) = send(
        &app.router,
        Method::POST,
        "/api/v1/production/batches",
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "outlet_id": f.outlet_id, "recipe_id": rid, "multiplier": "1"
        })),
    )
    .await;
    let bid = b["data"]["id"].as_str().unwrap();
    send(
        &app.router,
        Method::POST,
        &format!("/api/v1/production/batches/{bid}/start"),
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;

    let (st_no_reason, _) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/production/batches/{bid}/complete"),
        &f.tok,
        &f.tid,
        Some("idem-y0-0001"),
        Some(json!({
            "actual_yield_qty": "0"
        })),
    )
    .await;
    assert_eq!(st_no_reason, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, done) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/production/batches/{bid}/complete"),
        &f.tok,
        &f.tid,
        Some("idem-y0-0002"),
        Some(json!({
            "actual_yield_qty": "0", "waste_reason_id": f.waste_reason_id
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "yield 0: {done}");
    assert_eq!(done["data"]["status"], "FAILED_WRITTEN_OFF");
    assert_eq!(done["data"]["waste_spoilage_expense"], "4000.0000");
    assert!(done["data"]["output_lot_id"].is_null());

    // Idempotent replay
    let (st_rep, rep) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/production/batches/{bid}/complete"),
        &f.tok,
        &f.tid,
        Some("idem-y0-0002"),
        Some(json!({
            "actual_yield_qty": "0", "waste_reason_id": f.waste_reason_id
        })),
    )
    .await;
    assert_eq!(st_rep, StatusCode::OK);
    assert_eq!(rep["data"]["waste_spoilage_expense"], "4000.0000");

    // Verify zero duplicate rows in lot_write_offs under tenant RLS
    let tid_uuid = Uuid::parse_str(&f.tid).unwrap();
    let wo_cnt: i64 = craftelist_api::db::rls_tx::with_tenant_tx(
        &app.pg,
        tid_uuid,
        tid_uuid,
        move |mut tx| async move {
            let cnt: (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM lot_write_offs WHERE tenant_id=$1")
                    .bind(tid_uuid)
                    .fetch_one(&mut *tx)
                    .await?;
            Ok((cnt.0, tx))
        },
    )
    .await
    .expect("wo count");
    assert_eq!(
        wo_cnt, 0,
        "ADR-017: yield=0 must NOT insert into lot_write_offs"
    );
}

#[tokio::test]
async fn t_5d_05_write_off_shortages_and_alerts() {
    let app = setup_app().await;
    let f = create_tenant_fixture(&app, "p5d5").await;
    let raw = new_item(&app, &f, "MLK-1", "Susu", "RAW_MATERIAL", "20", "500").await;
    let soon = (Utc::now().date_naive() + Duration::days(3)).to_string();
    buy_lot(
        &app,
        &f,
        BuyLotSpec {
            idem: "idem-wo-po1",
            item_id: &raw,
            lot_code: "LOT-SOON",
            qty: "100",
            total_cost: "2000",
            exp: Some(soon),
            update_ref: false,
        },
    )
    .await;

    let (_, lots) = send(
        &app.router,
        Method::GET,
        "/api/v1/inventory/lots?expiring_within_days=7",
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    let lot_id = lots["data"][0]["id"].as_str().unwrap();

    // Alerts include LOW_STOCK and EXPIRING_SOON
    let (st_al, alerts) = send(
        &app.router,
        Method::GET,
        "/api/v1/inventory/alerts",
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    assert_eq!(st_al, StatusCode::OK);
    let cats: Vec<&str> = alerts["data"]["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["category"].as_str().unwrap())
        .collect();
    assert!(cats.contains(&"LOW_STOCK"), "LOW_STOCK missing: {cats:?}");
    assert!(
        cats.contains(&"EXPIRING_SOON"),
        "EXPIRING_SOON missing: {cats:?}"
    );

    // Over-write-off rejected 422
    let (st_over, _) = send(&app.router, Method::POST, "/api/v1/inventory/lots/write-off", &f.tok, &f.tid, Some("idem-wo-over"), Some(json!({
        "inventory_lot_id": lot_id, "waste_reason_id": f.waste_reason_id, "qty_written_off": "150", "source_context": "SPOILAGE"
    }))).await;
    assert_eq!(st_over, StatusCode::UNPROCESSABLE_ENTITY);

    // Full write-off -> 0g == Rp 0
    let (st_wo, wo) = send(&app.router, Method::POST, "/api/v1/inventory/lots/write-off", &f.tok, &f.tid, Some("idem-wo-full"), Some(json!({
        "inventory_lot_id": lot_id, "waste_reason_id": f.waste_reason_id, "qty_written_off": "100", "source_context": "SPOILAGE"
    }))).await;
    assert_eq!(st_wo, StatusCode::CREATED, "wo: {wo}");
    assert_eq!(wo["data"]["value_written_off"], "2000.0000");

    // Material shortages endpoint
    let today = Utc::now().date_naive().to_string();
    let next_wk = (Utc::now().date_naive() + Duration::days(7)).to_string();
    let (st_sh, sh) = send(&app.router, Method::GET, &format!("/api/v1/production/material-shortages?outlet_id={}&date_from={today}&date_to={next_wk}", f.outlet_id), &f.tok, &f.tid, None, None).await;
    assert_eq!(st_sh, StatusCode::OK, "shortages: {sh}");
    assert_eq!(sh["data"]["source_warehouse_id"], f.wh_id);
}

#[tokio::test]
async fn t_5d_06_cross_tenant_rls_isolation() {
    let app = setup_app().await;
    let fa = create_tenant_fixture(&app, "p5da").await;
    let fb = create_tenant_fixture(&app, "p5db").await;
    let raw_a = new_item(
        &app,
        &fa,
        "SEC-1",
        "Secret Flour",
        "RAW_MATERIAL",
        "10",
        "0",
    )
    .await;
    buy_lot(
        &app,
        &fa,
        BuyLotSpec {
            idem: "idem-rls-a1",
            item_id: &raw_a,
            lot_code: "LOT-A-SECRET",
            qty: "50",
            total_cost: "500",
            exp: None,
            update_ref: false,
        },
    )
    .await;

    let (_, lots_b) = send(
        &app.router,
        Method::GET,
        "/api/v1/inventory/lots",
        &fb.tok,
        &fb.tid,
        None,
        None,
    )
    .await;
    assert!(lots_b["data"].as_array().unwrap().is_empty());
    let (_, pos_b) = send(
        &app.router,
        Method::GET,
        "/api/v1/purchases",
        &fb.tok,
        &fb.tid,
        None,
        None,
    )
    .await;
    assert!(pos_b["data"].as_array().unwrap().is_empty());
    let (_, batches_b) = send(
        &app.router,
        Method::GET,
        "/api/v1/production/batches",
        &fb.tok,
        &fb.tid,
        None,
        None,
    )
    .await;
    assert!(batches_b["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn t_5d_06_purchase_guards_and_zero_cost_ref_protection() {
    let app = setup_app().await;
    let f = create_tenant_fixture(&app, "p5d6").await;
    let fb = create_tenant_fixture(&app, "p5d6b").await;
    let raw = new_item(&app, &f, "SUG-06", "Gula Pasir", "RAW_MATERIAL", "20", "100").await;
    let today = Utc::now().date_naive().to_string();
    let yesterday = (Utc::now().date_naive() - Duration::days(1)).to_string();
    let exp = (Utc::now().date_naive() + Duration::days(30)).to_string();

    // 1. P0-1: LUNAS without payment_method_id must be rejected with 422
    let (st_no_pm, _) = send(&app.router, Method::POST, "/api/v1/purchases", &f.tok, &f.tid, Some("idem-p5d6-nopm"), Some(json!({
        "outlet_id": f.outlet_id, "supplier_id": f.supplier_id, "purchase_date": today,
        "payment_status": "LUNAS",
        "items": [{ "inventory_item_id": raw, "qty_purchased": "1", "qty_base_received": "100",
            "pack_price": "2000", "actual_total_cost": "2000", "lot_code": "LOT-NOPM-1",
            "expiry_date": exp, "storage_location_id": f.loc_id }]
    }))).await;
    assert_eq!(st_no_pm, StatusCode::UNPROCESSABLE_ENTITY);

    // 2. due_date < purchase_date rejected with 422
    let (st_due, _) = send(&app.router, Method::POST, "/api/v1/purchases", &f.tok, &f.tid, Some("idem-p5d6-due"), Some(json!({
        "outlet_id": f.outlet_id, "supplier_id": f.supplier_id, "purchase_date": today,
        "payment_status": "TEMPO", "due_date": yesterday,
        "items": [{ "inventory_item_id": raw, "qty_purchased": "1", "qty_base_received": "100",
            "pack_price": "2000", "actual_total_cost": "2000", "lot_code": "LOT-DUE-1",
            "expiry_date": exp, "storage_location_id": f.loc_id }]
    }))).await;
    assert_eq!(st_due, StatusCode::UNPROCESSABLE_ENTITY);

    // 3. Duplicate lot_code inside same PO rejected with 422
    let (st_dup_in, _) = send(&app.router, Method::POST, "/api/v1/purchases", &f.tok, &f.tid, Some("idem-p5d6-dupin"), Some(json!({
        "outlet_id": f.outlet_id, "supplier_id": f.supplier_id, "purchase_date": today,
        "payment_status": "TEMPO",
        "items": [
            { "inventory_item_id": raw, "qty_purchased": "1", "qty_base_received": "100", "pack_price": "2000", "actual_total_cost": "2000", "lot_code": "LOT-DUP-SAME", "expiry_date": exp, "storage_location_id": f.loc_id },
            { "inventory_item_id": raw, "qty_purchased": "1", "qty_base_received": "100", "pack_price": "2000", "actual_total_cost": "2000", "lot_code": "lot-dup-same", "expiry_date": exp, "storage_location_id": f.loc_id }
        ]
    }))).await;
    assert_eq!(st_dup_in, StatusCode::UNPROCESSABLE_ENTITY);

    // 4. Bonus/sample lot Rp 0 with update_reference_cost=true MUST keep reference_unit_cost = 20
    let (st_ok, po_ok) = buy_lot(&app, &f, BuyLotSpec { idem: "idem-p5d6-zero", item_id: &raw, lot_code: "LOT-UNIQ-06", qty: "100", total_cost: "0", exp: Some(exp.clone()), update_ref: true }).await;
    assert_eq!(st_ok, StatusCode::CREATED, "zero-cost lot: {po_ok}");
    let (_, items) = send(&app.router, Method::GET, "/api/v1/inventory-items?page=1&per_page=50", &f.tok, &f.tid, None, None).await;
    let sug = items["data"].as_array().unwrap().iter().find(|it| it["sku_code"] == "SUG-06").unwrap();
    assert_eq!(sug["reference_unit_cost"].as_str().unwrap().parse::<f64>().unwrap(), 20.0);

    // 5. Duplicate lot_code across two purchases rejected with 409 Conflict
    let (st_dup_db, _) = buy_lot(&app, &f, BuyLotSpec { idem: "idem-p5d6-dupdb", item_id: &raw, lot_code: "lot-uniq-06", qty: "50", total_cost: "1000", exp: Some(exp.clone()), update_ref: false }).await;
    assert_eq!(st_dup_db, StatusCode::CONFLICT);

    // 6. Storage location belonging to another non-central outlet rejected with 422
    let (_, out2) = send(&app.router, Method::POST, "/api/v1/outlets", &f.tok, &f.tid, None, Some(json!({ "code": "OUT-2", "name": "Cabang 2", "address": "Jl 2", "city": "Bandung" }))).await;
    let out2_id = out2["data"]["id"].as_str().unwrap();
    let (_, wh2) = send(&app.router, Method::POST, "/api/v1/masters/warehouses", &f.tok, &f.tid, None, Some(json!({ "outlet_id": out2_id, "code": "WH-2", "name": "Gudang 2", "is_central_kitchen": false }))).await;
    let wh2_id = wh2["data"]["id"].as_str().unwrap();
    let (_, loc2) = send(&app.router, Method::POST, "/api/v1/masters/storage-locations", &f.tok, &f.tid, None, Some(json!({ "warehouse_id": wh2_id, "code": "RAK-2", "name": "Rak 2", "temperature_zone": "AMBIENT" }))).await;
    let loc2_id = loc2["data"]["id"].as_str().unwrap();
    let (st_loc, _) = send(&app.router, Method::POST, "/api/v1/purchases", &f.tok, &f.tid, Some("idem-p5d6-loc"), Some(json!({
        "outlet_id": f.outlet_id, "supplier_id": f.supplier_id, "purchase_date": today,
        "payment_status": "TEMPO",
        "items": [{ "inventory_item_id": raw, "qty_purchased": "1", "qty_base_received": "10", "pack_price": "100", "actual_total_cost": "100", "lot_code": "LOT-BADLOC-1", "expiry_date": exp, "storage_location_id": loc2_id }]
    }))).await;
    assert_eq!(st_loc, StatusCode::UNPROCESSABLE_ENTITY);

    // 7. Cross-tenant supplier_id blocked (404)
    let (st_xt, _) = send(&app.router, Method::POST, "/api/v1/purchases", &f.tok, &f.tid, Some("idem-p5d6-xt"), Some(json!({
        "outlet_id": f.outlet_id, "supplier_id": fb.supplier_id, "purchase_date": today,
        "payment_status": "TEMPO",
        "items": [{ "inventory_item_id": raw, "qty_purchased": "1", "qty_base_received": "10", "pack_price": "100", "actual_total_cost": "100", "lot_code": "LOT-XT-1", "expiry_date": exp, "storage_location_id": f.loc_id }]
    }))).await;
    assert_eq!(st_xt, StatusCode::NOT_FOUND);
}
