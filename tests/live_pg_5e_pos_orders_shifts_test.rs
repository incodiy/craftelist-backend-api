use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

use craftelist_api::config::AppConfig;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};

async fn setup_app() -> Router {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set");
    let cfg = AppConfig {
        app_host: "0.0.0.0".to_owned(),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: "live_pg_5e_jwt_secret_at_least_32_characters_long_001".to_owned(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 30,
        webhook_signature_secret: "live_pg_5e_webhook_secret_at_least_32_characters_002".to_owned(),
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
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("pg");
    let redis =
        redis::aio::ConnectionManager::new(redis::Client::open(redis_url).expect("redis url"))
            .await
            .expect("redis");
    let s3 = S3Signer::from_config(&cfg);
    build_router(AppState {
        config: cfg,
        pg,
        redis,
        s3,
    })
    .expect("router")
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
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .header("X-Tenant-Id", tid);
    if let Some(k) = idem {
        b = b.header("Idempotency-Key", k);
    }
    let req = if let Some(val) = body {
        b.header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(val.to_string()))
            .expect("body")
    } else {
        b.body(Body::empty()).expect("empty")
    };
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .expect("bytes");
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, json)
}

struct Fixture {
    tok: String,
    tid: String,
    outlet_id: String,
    variant_id: String,
    fg_item_id: String,
    cash_pm_id: String,
    manual_pm_id: String,
    loc_id: String,
    sup_id: String,
}

async fn setup_fixture(router: &Router, label: &str) -> Fixture {
    let email = format!("f5-{label}-{}@craftelist.test", Uuid::now_v7().simple());
    let slug = format!("f5-{label}-{}", &Uuid::now_v7().simple().to_string()[20..]);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/register")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({
                "email": email, "password": "TestPassword_5e!", "full_name": "Owner F5",
                "business_name": format!("Bakery {label}"), "business_slug": slug,
                "privacy_consent_accepted": true
            })
            .to_string(),
        ))
        .expect("reg");
    let resp = router.clone().oneshot(req).await.expect("reg resp");
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    let reg: Value = serde_json::from_slice(&bytes).expect("json");
    let tok = reg["data"]["tokens"]["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tid = reg["data"]["tenant_id"].as_str().unwrap().to_owned();

    let (_, o) = send(
        router,
        Method::POST,
        "/api/v1/outlets",
        &tok,
        &tid,
        None,
        Some(json!({
            "code": "OUT-1", "name": "Outlet Utama", "address": "Jl. Uji No. 1", "city": "Bandung"
        })),
    )
    .await;
    let outlet_id = o["data"]["id"].as_str().unwrap().to_owned();

    let (_, cats) = send(
        router,
        Method::GET,
        "/api/v1/masters/categories",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let cat_id = cats["data"][0]["id"].as_str().unwrap().to_owned();
    let (_, units) = send(
        router,
        Method::GET,
        "/api/v1/masters/units",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let unit_id = units["data"][0]["id"].as_str().unwrap().to_owned();
    let (_, locs) = send(
        router,
        Method::GET,
        "/api/v1/masters/storage-locations",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let loc_id = locs["data"][0]["id"].as_str().unwrap().to_owned();
    let (_, sup) = send(
        router,
        Method::POST,
        "/api/v1/masters/suppliers",
        &tok,
        &tid,
        None,
        Some(json!({
            "code": "SUP-F5", "name": "Supplier F5"
        })),
    )
    .await;
    let sup_id = sup["data"]["id"].as_str().unwrap().to_owned();
    let (_, pms) = send(
        router,
        Method::GET,
        "/api/v1/masters/payment-methods",
        &tok,
        &tid,
        None,
        None,
    )
    .await;
    let cash_pm_id = pms["data"][0]["id"].as_str().unwrap().to_owned();
    let (_, man_pm) = send(
        router,
        Method::POST,
        "/api/v1/masters/payment-methods",
        &tok,
        &tid,
        None,
        Some(json!({
            "code": "TRF-MAN", "name": "Transfer Manual", "channel_type": "MANUAL_TRANSFER",
            "is_offline_allowed": false, "requires_manual_verification": true
        })),
    )
    .await;
    let manual_pm_id = man_pm["data"]["id"].as_str().unwrap().to_owned();

    let (_, raw_item) = send(
        router,
        Method::POST,
        "/api/v1/inventory-items",
        &tok,
        &tid,
        None,
        Some(json!({
            "sku_code": "RAW-F5", "name": "Tepung F5", "item_type": "RAW_MATERIAL",
            "category_id": cat_id, "base_unit_id": unit_id, "reference_unit_cost": "100"
        })),
    )
    .await;
    let raw_id = raw_item["data"]["id"].as_str().expect("raw item id");

    let (pst, prod) = send(router, Method::POST, "/api/v1/products/with-recipe", &tok, &tid, None, Some(json!({
        "product": { "category_id": cat_id, "name": "Brownies F5", "slug": "brownies-f5", "is_preorder_enabled": true, "is_ready_stock_enabled": true, "is_published_storefront": true },
        "sku_code": "BRW-F5", "variant_name": "Reguler", "base_unit_id": unit_id, "selling_price": "50000", "po_quota_weight": 2,
        "recipe": { "name": "Resep F5", "expected_yield_qty": "1", "ingredients": [{ "inventory_item_id": raw_id, "qty_per_base_recipe": "100", "scales_with_yield": true, "is_packaging": false }] }
    }))).await;
    assert_eq!(pst, StatusCode::CREATED, "prod with recipe: {prod}");
    let variant_id = prod["data"]["variants"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let fg_item_id = prod["data"]["variants"][0]["linked_inventory_item_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Seed 20 finished goods via purchase so Walk-In POS FEFO deduction succeeds cleanly
    let today = Utc::now().date_naive().to_string();
    let (st, po) = send(router, Method::POST, "/api/v1/purchases", &tok, &tid, Some(&format!("po-seed-{}", Uuid::now_v7().simple())), Some(json!({
        "outlet_id": outlet_id, "supplier_id": sup_id, "purchase_date": today, "payment_status": "LUNAS", "payment_method_id": cash_pm_id,
        "items": [{ "inventory_item_id": fg_item_id, "qty_purchased": "20", "qty_base_received": "20",
            "pack_price": "20000", "actual_total_cost": "400000", "lot_code": "FG-LOT-1",
            "storage_location_id": loc_id, "expiry_date": (Utc::now().date_naive() + Duration::days(30)).to_string() }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "seed fg lot: {po}");

    Fixture {
        tok,
        tid,
        outlet_id,
        variant_id,
        fg_item_id,
        cash_pm_id,
        manual_pm_id,
        loc_id,
        sup_id,
    }
}

#[tokio::test]
async fn t_5e_01_shift_open_close_and_sp08_variance_guard() {
    let r = setup_app().await;
    let f = setup_fixture(&r, "sh").await;

    let (st, sh) = send(
        &r,
        Method::POST,
        "/api/v1/shifts/open",
        &f.tok,
        &f.tid,
        Some("shift-open-001"),
        Some(json!({
            "outlet_id": f.outlet_id, "opening_cash": "100000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "open shift: {sh}");
    let sid = sh["data"]["id"].as_str().unwrap();

    // Duplicate OPEN rejected 409
    let (st, _) = send(
        &r,
        Method::POST,
        "/api/v1/shifts/open",
        &f.tok,
        &f.tid,
        Some("shift-open-002"),
        Some(json!({
            "outlet_id": f.outlet_id, "opening_cash": "50000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // SP-08: variance != 0 without reason -> 422
    let (st, _) = send(
        &r,
        Method::POST,
        &format!("/api/v1/shifts/{sid}/close"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "actual_counted_cash": "95000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // With reason -> 200 CLOSED
    let (st, closed) = send(
        &r,
        Method::POST,
        &format!("/api/v1/shifts/{sid}/close"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "actual_counted_cash": "95000", "variance_reason": "Uang kembalian selisih"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "close shift: {closed}");
    assert_eq!(closed["data"]["status"], "CLOSED");
    assert_eq!(closed["data"]["cash_variance"], "-5000.0000");

    // Re-closing -> 409
    let (st, _) = send(
        &r,
        Method::POST,
        &format!("/api/v1/shifts/{sid}/close"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "actual_counted_cash": "100000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
}

#[tokio::test]
async fn t_5e_02_walkin_pos_requires_open_shift_and_deducts_fefo() {
    let r = setup_app().await;
    let f = setup_fixture(&r, "pos").await;

    // Without OPEN shift -> 409
    let (st, _) = send(&r, Method::POST, "/api/v1/orders", &f.tok, &f.tid, Some("pos-no-shift-01"), Some(json!({
        "outlet_id": f.outlet_id, "channel": "WEB_POS", "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": f.variant_id, "qty": "2" }]
    }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (_, sh) = send(
        &r,
        Method::POST,
        "/api/v1/shifts/open",
        &f.tok,
        &f.tid,
        Some("shift-pos-001"),
        Some(json!({
            "outlet_id": f.outlet_id, "opening_cash": "100000"
        })),
    )
    .await;
    let sid = sh["data"]["id"].as_str().unwrap();

    let (st, ord) = send(&r, Method::POST, "/api/v1/orders", &f.tok, &f.tid, Some("pos-sale-001"), Some(json!({
        "outlet_id": f.outlet_id, "cashier_shift_id": sid, "channel": "WEB_POS",
        "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": f.variant_id, "qty": "2", "notes": "<script>x</script>Potong 4" }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "walkin order: {ord}");
    let oid = ord["data"]["id"].as_str().unwrap();
    assert_eq!(ord["data"]["total_amount"], "100000.0000");
    assert_eq!(ord["data"]["items"][0]["notes"], "Potong 4");

    // Full cash payment -> READY (when max prep_time_minutes == 0), then transition to COMPLETED
    let (st, _) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments"),
        &f.tok,
        &f.tid,
        Some("pos-pay-001"),
        Some(json!({
            "payment_method_id": f.cash_pm_id, "payment_kind": "FULL", "amount": "100000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (_, mid) = send(
        &r,
        Method::GET,
        &format!("/api/v1/orders/{oid}"),
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    assert_eq!(mid["data"]["status"], "READY");

    let (st_done, done_ord) = send(
        &r,
        Method::PATCH,
        &format!("/api/v1/orders/{oid}/status"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "target_status": "COMPLETED" })),
    )
    .await;
    assert_eq!(st_done, StatusCode::OK, "complete walkin: {done_ord}");
    assert_eq!(done_ord["data"]["status"], "COMPLETED");
    let cogs: Decimal = done_ord["data"]["total_direct_cogs_snapshot"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(cogs, Decimal::from(40000));
}

#[tokio::test]
async fn t_5e_03_preorder_weighted_quota_manual_verify_and_settlement() {
    let r = setup_app().await;
    let f = setup_fixture(&r, "po").await;
    let tomorrow = (Utc::now().date_naive() + Duration::days(1)).to_string();

    let (_, sh) = send(
        &r,
        Method::POST,
        "/api/v1/shifts/open",
        &f.tok,
        &f.tid,
        Some("shift-po-001"),
        Some(json!({ "outlet_id": f.outlet_id, "opening_cash": "100000" })),
    )
    .await;
    let _sid = sh["data"]["id"].as_str().expect("open shift for PO");

    // Limit 4 units; variant weight = 2 -> qty 3 needs 6 -> 409
    let (st, _) = send(
        &r,
        Method::PUT,
        "/api/v1/po-quotas",
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "outlet_id": f.outlet_id, "target_date": tomorrow, "quota_limit": 4
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send(
        &r,
        Method::POST,
        "/api/v1/orders",
        &f.tok,
        &f.tid,
        Some("po-overbook-01"),
        Some(json!({
            "outlet_id": f.outlet_id, "channel": "WEB_POS", "order_type": "PRE_ORDER",
            "fulfillment_type": "PICKUP", "pickup_date": tomorrow,
            "items": [{ "product_variant_id": f.variant_id, "qty": "3" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Qty 2 (weight 4) fits exact limit
    let (st, po) = send(
        &r,
        Method::POST,
        "/api/v1/orders",
        &f.tok,
        &f.tid,
        Some("po-ok-001"),
        Some(json!({
            "outlet_id": f.outlet_id, "channel": "WEB_POS", "order_type": "PRE_ORDER",
            "fulfillment_type": "PICKUP", "pickup_date": tomorrow,
            "items": [{ "product_variant_id": f.variant_id, "qty": "2" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "po ok: {po}");
    let oid = po["data"]["id"].as_str().unwrap();
    assert!(po["data"]["reservation_expires_at"].is_string());

    // Manual DP -> AWAITING_VERIFICATION
    let (st, pay) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments"),
        &f.tok,
        &f.tid,
        Some("po-dp-001"),
        Some(json!({
            "payment_method_id": f.manual_pm_id, "payment_kind": "DEPOSIT_DP", "amount": "50000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "manual dp: {pay}");
    let pid = pay["data"]["id"].as_str().unwrap();

    // Approve -> CONFIRMED + deposit_liability_amount=50000
    let (st, appv) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments/{pid}/verify"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "decision": "APPROVE"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "verify: {appv}");
    assert_eq!(appv["data"]["status"], "CONFIRMED");
    assert_eq!(appv["data"]["deposit_liability_amount"], "50000.0000");

    // Illegal jump CONFIRMED -> COMPLETED while unpaid -> 409
    let (st, _) = send(
        &r,
        Method::PATCH,
        &format!("/api/v1/orders/{oid}/status"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({
            "target_status": "COMPLETED"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Legal transitions + BALANCE_SETTLEMENT -> COMPLETED
    let (st, _) = send(
        &r,
        Method::PATCH,
        &format!("/api/v1/orders/{oid}/status"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "target_status": "IN_PRODUCTION" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send(
        &r,
        Method::PATCH,
        &format!("/api/v1/orders/{oid}/status"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "target_status": "READY" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send(&r, Method::POST, &format!("/api/v1/orders/{oid}/payments"), &f.tok, &f.tid, Some("po-settle-001"), Some(json!({
        "payment_method_id": f.cash_pm_id, "payment_kind": "BALANCE_SETTLEMENT", "amount": "50000"
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, done) = send(
        &r,
        Method::PATCH,
        &format!("/api/v1/orders/{oid}/status"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "target_status": "COMPLETED" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "complete po: {done}");
    assert_eq!(
        done["data"]["deposit_liability_amount"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::Decimal::ZERO
    );
}

#[tokio::test]
async fn t_5e_04_void_sp09_and_cross_tenant_rls_isolation() {
    let r = setup_app().await;
    let a = setup_fixture(&r, "rlsa").await;
    let b = setup_fixture(&r, "rlsb").await;

    let (_, sh) = send(
        &r,
        Method::POST,
        "/api/v1/shifts/open",
        &a.tok,
        &a.tid,
        Some("shift-v-001"),
        Some(json!({
            "outlet_id": a.outlet_id, "opening_cash": "50000"
        })),
    )
    .await;
    let sid = sh["data"]["id"].as_str().unwrap();

    let (_, ord) = send(
        &r,
        Method::POST,
        "/api/v1/orders",
        &a.tok,
        &a.tid,
        Some("ord-void-001"),
        Some(json!({
            "outlet_id": a.outlet_id, "cashier_shift_id": sid, "channel": "WEB_POS",
            "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
            "items": [{ "product_variant_id": a.variant_id, "qty": "2" }]
        })),
    )
    .await;
    let oid = ord["data"]["id"].as_str().unwrap();

    // Cross-tenant B cannot read Tenant A order -> 404
    let (st, _) = send(
        &r,
        Method::GET,
        &format!("/api/v1/orders/{oid}"),
        &b.tok,
        &b.tid,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // SP-09 DAMAGED_FOOD_RETURN -> VOIDED WITHOUT restoring lot stock (20 - 2 = 18)
    let (st, voided) = send(&r, Method::POST, &format!("/api/v1/orders/{oid}/void-or-refund"), &a.tok, &a.tid, Some("void-sp09-001"), Some(json!({
        "action": "VOID", "void_reason_kind": "DAMAGED_FOOD_RETURN", "reason": "Terjatuh saat serah terima"
    }))).await;
    assert_eq!(st, StatusCode::OK, "void sp09: {voided}");
    assert_eq!(voided["data"]["status"], "VOIDED");

    let (_, lots) = send(
        &r,
        Method::GET,
        &format!("/api/v1/inventory/lots?outlet_id={}", a.outlet_id),
        &a.tok,
        &a.tid,
        None,
        None,
    )
    .await;
    let fg_rem: Decimal = lots["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["inventory_item_id"] == a.fg_item_id)
        .unwrap()["qty_remaining"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(fg_rem, Decimal::from(18));

    // Keep unused fixture fields referenced cleanly
    assert!(!a.loc_id.is_empty() && !a.sup_id.is_empty());
}

#[tokio::test]
async fn t_5e_05_preorder_fefo_completion_cogs_and_manual_balance_no_regression() {
    let r = setup_app().await;
    let f = setup_fixture(&r, "fefo").await;
    let tomorrow = (Utc::now().date_naive() + Duration::days(1)).to_string();

    let (_, _sh) = send(
        &r,
        Method::POST,
        "/api/v1/shifts/open",
        &f.tok,
        &f.tid,
        Some("shift-fefo-001"),
        Some(json!({ "outlet_id": f.outlet_id, "opening_cash": "100000" })),
    )
    .await;

    // P0-2: quota_limit=0 means closed (not unlimited), so explicitly configure daily PO quota.
    let (qst, qres) = send(
        &r,
        Method::PUT,
        "/api/v1/po-quotas",
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "outlet_id": f.outlet_id, "target_date": tomorrow, "quota_limit": 20 })),
    )
    .await;
    assert_eq!(qst, StatusCode::OK, "setup po quota: {qres}");

    // Create PO qty 2 (total 100,000, fg cost 20,000/unit -> expected COGS 40,000 on COMPLETED)
    let (st, po) = send(
        &r,
        Method::POST,
        "/api/v1/orders",
        &f.tok,
        &f.tid,
        Some("po-fefo-001"),
        Some(json!({
            "outlet_id": f.outlet_id, "channel": "WEB_POS", "order_type": "PRE_ORDER",
            "fulfillment_type": "PICKUP", "pickup_date": tomorrow,
            "items": [{ "product_variant_id": f.variant_id, "qty": "2" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "po fefo: {po}");
    let oid = po["data"]["id"].as_str().unwrap();

    // Idempotent replay of DP payment returns same payment id
    let (st1, p1) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments"),
        &f.tok,
        &f.tid,
        Some("po-fefo-dp-idem"),
        Some(json!({
            "payment_method_id": f.cash_pm_id, "payment_kind": "DEPOSIT_DP", "amount": "50000"
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "dp1: {p1}");
    let (st2, p2) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments"),
        &f.tok,
        &f.tid,
        Some("po-fefo-dp-idem"),
        Some(json!({
            "payment_method_id": f.cash_pm_id, "payment_kind": "DEPOSIT_DP", "amount": "50000"
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "dp2 replay: {p2}");
    assert_eq!(p1["data"]["id"], p2["data"]["id"]);

    // Overpayment rejected 409
    let (st, _) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments"),
        &f.tok,
        &f.tid,
        Some("po-fefo-overpay"),
        Some(json!({
            "payment_method_id": f.cash_pm_id, "payment_kind": "BALANCE_SETTLEMENT", "amount": "90000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Advance CONFIRMED -> IN_PRODUCTION -> READY
    let (st, _) = send(
        &r,
        Method::PATCH,
        &format!("/api/v1/orders/{oid}/status"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "target_status": "IN_PRODUCTION" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send(
        &r,
        Method::PATCH,
        &format!("/api/v1/orders/{oid}/status"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "target_status": "READY" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Manual balance settlement while READY must NOT regress status to AWAITING_VERIFICATION or CONFIRMED
    let (st, man) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments"),
        &f.tok,
        &f.tid,
        Some("po-fefo-man-bal"),
        Some(json!({
            "payment_method_id": f.manual_pm_id, "payment_kind": "BALANCE_SETTLEMENT", "amount": "50000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "man bal: {man}");
    let man_pid = man["data"]["id"].as_str().unwrap();

    let (_, mid) = send(
        &r,
        Method::GET,
        &format!("/api/v1/orders/{oid}"),
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    assert_eq!(mid["data"]["status"], "READY");

    let (st, ver) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments/{man_pid}/verify"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "decision": "APPROVE", "notes": "Transfer pelunasan valid" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "ver bal: {ver}");
    assert_eq!(ver["data"]["status"], "READY");
    assert_eq!(ver["data"]["paid_amount"], "100000.0000");

    // Complete PO -> deducts FEFO (20 - 2 = 18) and updates total_direct_cogs_snapshot = 40000
    let (st, done) = send(
        &r,
        Method::PATCH,
        &format!("/api/v1/orders/{oid}/status"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "target_status": "COMPLETED" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "complete po fefo: {done}");
    let cogs: Decimal = done["data"]["total_direct_cogs_snapshot"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(cogs, Decimal::from(40000));

    let (_, lots) = send(
        &r,
        Method::GET,
        &format!("/api/v1/inventory/lots?outlet_id={}", f.outlet_id),
        &f.tok,
        &f.tid,
        None,
        None,
    )
    .await;
    let rem: Decimal = lots["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["inventory_item_id"] == f.fg_item_id)
        .unwrap()["qty_remaining"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(rem, Decimal::from(18));

    // COMPLETED -> VOIDED with DAMAGED_FOOD_RETURN must be rejected 409 (ADR-017)
    let (st, _) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/void-or-refund"),
        &f.tok,
        &f.tid,
        Some("void-bad-reason-01"),
        Some(json!({
            "action": "VOID", "void_reason_kind": "DAMAGED_FOOD_RETURN", "reason": "Salah pakai void"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
}

#[tokio::test]
async fn t_5e_06_close_shift_excludes_voided_orders() {
    let r = setup_app().await;
    let f = setup_fixture(&r, "shvoid").await;

    let (_, sh) = send(
        &r,
        Method::POST,
        "/api/v1/shifts/open",
        &f.tok,
        &f.tid,
        Some("shift-void-001"),
        Some(json!({ "outlet_id": f.outlet_id, "opening_cash": "100000" })),
    )
    .await;
    let sid = sh["data"]["id"].as_str().unwrap();

    // Paid walk-in order (50,000) then VOIDED (INPUT_ERROR_UNHANDLED) while shift OPEN
    let (_, ord) = send(
        &r,
        Method::POST,
        "/api/v1/orders",
        &f.tok,
        &f.tid,
        Some("ord-shvoid-001"),
        Some(json!({
            "outlet_id": f.outlet_id, "cashier_shift_id": sid, "channel": "WEB_POS",
            "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
            "items": [{ "product_variant_id": f.variant_id, "qty": "1" }]
        })),
    )
    .await;
    let oid = ord["data"]["id"].as_str().unwrap();
    let (st, _) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments"),
        &f.tok,
        &f.tid,
        Some("pay-shvoid-001"),
        Some(json!({
            "payment_method_id": f.cash_pm_id, "payment_kind": "FULL", "amount": "50000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, _) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/void-or-refund"),
        &f.tok,
        &f.tid,
        Some("void-shvoid-001"),
        Some(json!({
            "action": "VOID", "void_reason_kind": "INPUT_ERROR_UNHANDLED", "reason": "Salah klik"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Expected cash must remain 100000 (excluding the VOIDED order's 50000 payment)
    let (st, closed) = send(
        &r,
        Method::POST,
        &format!("/api/v1/shifts/{sid}/close"),
        &f.tok,
        &f.tid,
        None,
        Some(json!({ "actual_counted_cash": "100000" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "close shift after void: {closed}");
    assert_eq!(closed["data"]["expected_cash"], "100000.0000");
    assert_eq!(
        closed["data"]["cash_variance"]
            .as_str()
            .unwrap()
            .parse::<Decimal>()
            .unwrap(),
        Decimal::ZERO
    );
}
