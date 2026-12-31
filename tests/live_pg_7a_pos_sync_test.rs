use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use chrono::{Duration, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

fn test_config() -> AppConfig {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis = env::var("REDIS_URL").unwrap_or_else(|_| "redis://redis:6379/0".to_owned());
    let jwt =
        env::var("JWT_SECRET").unwrap_or_else(|_| "test-jwt-secret-32-chars-minimum!".to_owned());
    AppConfig {
        app_host: "127.0.0.1".to_owned(),
        app_port: 8080,
        database_url: db,
        database_max_connections: 5,
        redis_url: redis,
        jwt_secret: jwt,
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(),
        data_encryption_key: [7u8; 32],
        cors_allowed_origins: vec!["http://localhost:3102".to_owned()],
        s3_endpoint: "http://minio:9000".to_owned(),
        s3_public_endpoint: "http://minio:9000".to_owned(),
        s3_region: "us-east-1".to_owned(),
        s3_access_key: "minioadmin".to_owned(),
        s3_secret_key: "minioadmin".to_owned(),
        s3_public_media_bucket: "craftelist-public".to_owned(),
        s3_private_bucket: "craftelist-private".to_owned(),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    }
}

async fn setup_app() -> (axum::Router, AppState) {
    let cfg = test_config();
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&cfg.database_url)
        .await
        .expect("pg");
    let redis = redis::Client::open(cfg.redis_url.as_str())
        .expect("redis")
        .get_connection_manager()
        .await
        .expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let state = AppState {
        config: cfg,
        pg,
        redis,
        s3,
    };
    let app = build_router(state.clone()).expect("router");
    (app, state)
}

async fn json_req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    tok: &str,
    tid: Uuid,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {tok}"))
        .header("X-Tenant-Id", tid.to_string());
    let req = match body {
        Some(v) => b
            .header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (st, val)
}

struct Fixture {
    tenant_id: Uuid,
    owner_id: Uuid,
    outlet_id: Uuid,
    variant_id: Uuid,
    pm_cash_id: Uuid,
    token: String,
}

async fn seed_tenant_fixture(
    st: &AppState,
    label: &str,
    lot_qty: i64,
    tax_enabled: bool,
    tax_pct: i64,
    svc_pct: i64,
) -> Fixture {
    let tag = Uuid::new_v4().simple().to_string();
    let tid = Uuid::now_v7();
    let uid = Uuid::now_v7();
    let oid = Uuid::now_v7();
    let cat_id = Uuid::now_v7();
    let unit_id = Uuid::now_v7();
    let wh_id = Uuid::now_v7();
    let loc_id = Uuid::now_v7();
    let item_id = Uuid::now_v7();
    let prod_id = Uuid::now_v7();
    let var_id = Uuid::now_v7();
    let pm_id = Uuid::now_v7();
    let lot_id = Uuid::now_v7();
    let slug = format!("sync-{label}-{tag}");
    let email = format!("owner-{label}-{tag}@craftelist.test");

    with_auth_tx(&st.pg, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO users (id, email, full_name, password_hash, platform_role) \
             VALUES ($1,$2,'Owner Test','hash','USER'::platform_role)",
        )
        .bind(uid)
        .bind(&email)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone, tax_enabled, tax_rate_pct, service_charge_pct) \
             VALUES ($1,$2,$3,$4,'ACTIVE'::tenant_status,'Asia/Jakarta',$5,$6,$7)",
        )
        .bind(tid)
        .bind(&slug)
        .bind(format!("Bakery {label}"))
        .bind(uid)
        .bind(tax_enabled)
        .bind(Decimal::from(tax_pct))
        .bind(Decimal::from(svc_pct))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) \
             VALUES ($1,$2,$3,'OWNER'::tenant_member_role,TRUE)",
        )
        .bind(Uuid::now_v7())
        .bind(tid)
        .bind(uid)
        .execute(&mut *tx)
        .await
        .unwrap();
        Ok(((), tx))
    })
    .await
    .unwrap();

    with_tenant_tx(&st.pg, tid, uid, move |mut tx| async move {
        let qr = format!("qr-{label}-{}", &tag[..8]);
        sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, address, city, is_open, qr_token) VALUES ($1,$2,'OUT1','Main','Jl Test','Bandung',TRUE,$3)")
            .bind(oid).bind(tid).bind(&qr).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO categories (id, tenant_id, name, category_scope) VALUES ($1,$2,'Bakery','BOTH'::category_scope)")
            .bind(cat_id).bind(tid).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,'pcs','Pieces','COUNT'::unit_dimension,TRUE)")
            .bind(unit_id).bind(tid).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO warehouses (id, tenant_id, outlet_id, code, name) VALUES ($1,$2,$3,'WH1','Gudang')")
            .bind(wh_id).bind(tid).bind(oid).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name) VALUES ($1,$2,$3,'LOC1','Etalase')")
            .bind(loc_id).bind(tid).bind(wh_id).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO inventory_items (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, reference_unit_cost) \
             VALUES ($1,$2,'FG-1','Roti Susu','FINISHED_GOOD'::inventory_item_type,$3,$4,4000)",
        )
        .bind(item_id).bind(tid).bind(cat_id).bind(unit_id).execute(&mut *tx).await.unwrap();
        let qty_d = Decimal::from(lot_qty);
        let val_d = qty_d * Decimal::from(4000);
        sqlx::query(
            "INSERT INTO inventory_lots \
                (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                 source_type, expiry_date, qty_initial, qty_remaining, initial_total_value, remaining_value, actual_unit_cost) \
             VALUES ($1,$2,$3,$4,$5,'LOT-1','PRODUCTION'::inventory_lot_source_type,CURRENT_DATE+30,$6,$6,$7,$7,4000)",
        )
        .bind(lot_id).bind(tid).bind(oid).bind(loc_id).bind(item_id).bind(qty_d).bind(val_d)
        .execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO products (id, tenant_id, category_id, name, slug, is_ready_stock_enabled) \
             VALUES ($1,$2,$3,'Roti Susu','roti-susu',TRUE)",
        )
        .bind(prod_id).bind(tid).bind(cat_id).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO product_variants \
                (id, tenant_id, product_id, linked_inventory_item_id, sku_code, name, selling_price, product_fulfillment_mode) \
             VALUES ($1,$2,$3,$4,'SKU-ROTI','Reguler',10000,'MADE_TO_STOCK'::product_fulfillment_mode)",
        )
        .bind(var_id).bind(tid).bind(prod_id).bind(item_id).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, is_active) \
             VALUES ($1,$2,'CASH','Tunai','CASH'::payment_channel_type,TRUE,TRUE)",
        )
        .bind(pm_id).bind(tid).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    })
    .await
    .unwrap();

    let token = issue_access_token(&st.config.jwt_secret, uid, "USER", false, 30).unwrap();
    Fixture {
        tenant_id: tid,
        owner_id: uid,
        outlet_id: oid,
        variant_id: var_id,
        pm_cash_id: pm_id,
        token,
    }
}

#[tokio::test]
async fn t_7a_01_batch_50_events_local_void_and_zero_dup_replay() {
    let (app, st) = setup_app().await;
    let fx = seed_tenant_fixture(&st, "ac3", 100, false, 0, 0).await;
    let shift_id = Uuid::now_v7();
    let sale1_cid = Uuid::now_v7();
    let mut events = Vec::with_capacity(50);

    // #1: SHIFT_OPEN
    events.push(json!({
        "client_event_id": Uuid::now_v7(),
        "event_type": "SHIFT_OPEN",
        "local_receipt_seq": 1,
        "payload": { "client_shift_id": shift_id, "opening_cash": "100000" }
    }));

    // #2..#48: 47 ORDER_SALE events (each qty=1 @ Rp 10.000)
    for seq in 2..=48i64 {
        let cid = if seq == 2 { sale1_cid } else { Uuid::now_v7() };
        events.push(json!({
            "client_event_id": cid,
            "event_type": "ORDER_SALE",
            "local_receipt_seq": seq,
            "payload": {
                "cashier_shift_id": shift_id,
                "channel": "DESKTOP_POS",
                "order_type": "WALK_IN",
                "fulfillment_type": "PICKUP",
                "items": [{ "product_variant_id": fx.variant_id, "qty": "1" }],
                "payments": [{ "payment_method_id": fx.pm_cash_id, "amount": "10000" }]
            }
        }));
    }

    // #49: ORDER_LOCAL_VOID paired to sale #1
    events.push(json!({
        "client_event_id": Uuid::now_v7(),
        "event_type": "ORDER_LOCAL_VOID",
        "local_receipt_seq": 49,
        "paired_sale_client_id": sale1_cid,
        "payload": { "reason_notes": "Salah tekan menu" }
    }));

    // #50: SHIFT_CLOSE (expected = 100000 + 46*10000 = 560000)
    events.push(json!({
        "client_event_id": Uuid::now_v7(),
        "event_type": "SHIFT_CLOSE",
        "local_receipt_seq": 50,
        "payload": { "shift_id": shift_id, "actual_counted_cash": "560000" }
    }));
    assert_eq!(events.len(), 50);

    let batch = json!({ "device_id": "POS-DT-01", "outlet_id": fx.outlet_id, "events": events });
    let (status, body) = json_req(
        &app,
        "POST",
        "/api/v1/pos/sync/batch",
        &fx.token,
        fx.tenant_id,
        Some(batch.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "batch failed: {body}");
    let results = body["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 50);
    for r in results {
        assert_eq!(r["sync_status"], "APPLIED", "unexpected status: {r}");
    }
    let first_ids: Vec<String> = results
        .iter()
        .map(|r| r["server_entity_id"].as_str().unwrap().to_owned())
        .collect();

    // Replay exact same 50 events -> all DUPLICATE_IGNORED with identical IDs
    let (st2, body2) = json_req(
        &app,
        "POST",
        "/api/v1/pos/sync/batch",
        &fx.token,
        fx.tenant_id,
        Some(batch),
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "replay failed: {body2}");
    let res2 = body2["data"]["results"].as_array().unwrap();
    assert_eq!(res2.len(), 50);
    for (i, r) in res2.iter().enumerate() {
        assert_eq!(r["sync_status"], "DUPLICATE_IGNORED");
        assert_eq!(r["server_entity_id"].as_str().unwrap(), first_ids[i]);
    }

    // Verify DB row counts (no duplicates) & append-only voided_order_id link
    let (receipts, orders, void_links): (i64, i64, i64) = with_tenant_tx(
        &st.pg,
        fx.tenant_id,
        fx.owner_id,
        move |mut tx| async move {
            let r: (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM pos_sync_receipts WHERE tenant_id=$1")
                    .bind(fx.tenant_id)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            let o: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM orders WHERE tenant_id=$1")
                .bind(fx.tenant_id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            let v: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM orders WHERE tenant_id=$1 AND voided_order_id IS NOT NULL",
            )
            .bind(fx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            Ok(((r.0, o.0, v.0), tx))
        },
    )
    .await
    .unwrap();
    assert_eq!(receipts, 50);
    assert_eq!(orders, 48); // 47 sales + 1 append-only void record
    assert_eq!(void_links, 1);

    // > 50 events must be rejected with 422
    let mut big = events;
    big.push(json!({ "client_event_id": Uuid::now_v7(), "event_type": "SHIFT_OPEN", "local_receipt_seq": 51, "payload": { "opening_cash": "0" } }));
    let (st_big, _) = json_req(
        &app,
        "POST",
        "/api/v1/pos/sync/batch",
        &fx.token,
        fx.tenant_id,
        Some(json!({ "device_id": "POS-DT-01", "outlet_id": fx.outlet_id, "events": big })),
    )
    .await;
    assert_eq!(st_big, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn t_7a_02_sp01_stock_conflict_pull_and_rls_isolation() {
    let (app, st) = setup_app().await;
    let fx_a = seed_tenant_fixture(&st, "sp01a", 1, true, 10, 5).await;
    let fx_b = seed_tenant_fixture(&st, "sp01b", 10, false, 0, 0).await;

    // Seed active promo for Tenant A
    with_tenant_tx(&st.pg, fx_a.tenant_id, fx_a.owner_id, move |mut tx| async move {
        let now = Utc::now();
        sqlx::query(
            "INSERT INTO promotions (id, tenant_id, code, promo_type, discount_value, min_order_amount, valid_from, valid_until, is_active) \
             VALUES ($1,$2,'POS7A10','PERCENT'::promo_type,10,0,$3,$4,TRUE)",
        )
        .bind(Uuid::now_v7()).bind(fx_a.tenant_id).bind(now - Duration::hours(1)).bind(now + Duration::days(7))
        .execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();

    // SP-01: Request qty=5 when lot only has 1 -> APPLIED_WITH_CONFLICT (NOT blocked)
    let ev = json!({
        "device_id": "POS-DT-02",
        "outlet_id": fx_a.outlet_id,
        "events": [{
            "client_event_id": Uuid::now_v7(),
            "event_type": "ORDER_SALE",
            "local_receipt_seq": 1,
            "payload": {
                "items": [{ "product_variant_id": fx_a.variant_id, "qty": "5" }],
                "payments": [{ "payment_method_id": fx_a.pm_cash_id, "amount": "57500" }]
            }
        }]
    });
    let (st_sync, body_sync) = json_req(
        &app,
        "POST",
        "/api/v1/pos/sync/batch",
        &fx_a.token,
        fx_a.tenant_id,
        Some(ev),
    )
    .await;
    assert_eq!(st_sync, StatusCode::OK, "SP-01 failed: {body_sync}");
    let r0 = &body_sync["data"]["results"][0];
    assert_eq!(r0["sync_status"], "APPLIED_WITH_CONFLICT");
    assert!(r0["conflict_detail"]
        .as_str()
        .unwrap()
        .starts_with("SP-01:"));

    let oid: Uuid = r0["server_entity_id"].as_str().unwrap().parse().unwrap();
    let (offline_created, offline_conflict): (bool, bool) =
        with_tenant_tx(&st.pg, fx_a.tenant_id, fx_a.owner_id, move |mut tx| async move {
            let row: (bool, bool) = sqlx::query_as("SELECT offline_created, offline_stock_conflict FROM orders WHERE id=$1 AND tenant_id=$2")
                .bind(oid).bind(fx_a.tenant_id).fetch_one(&mut *tx).await.unwrap();
            Ok((row, tx))
        }).await.unwrap();
    assert!(offline_created && offline_conflict);

    // Delta pull includes products, payment_methods, lots, tax rates, & active promo
    let pull_uri = format!("/api/v1/pos/sync/pull?outlet_id={}", fx_a.outlet_id);
    let (st_pull, bp) = json_req(&app, "GET", &pull_uri, &fx_a.token, fx_a.tenant_id, None).await;
    assert_eq!(st_pull, StatusCode::OK, "pull failed: {bp}");
    assert_eq!(bp["data"]["products"].as_array().unwrap().len(), 1);
    assert_eq!(bp["data"]["payment_methods"].as_array().unwrap().len(), 1);
    assert_eq!(bp["data"]["lots"].as_array().unwrap().len(), 1);
    assert_eq!(bp["data"]["tax_enabled"], true);
    assert_eq!(bp["data"]["promotions"][0]["code"], "POS7A10");
    let cursor = bp["data"]["next_cursor"].as_str().unwrap();
    let (st_pull2, _) = json_req(
        &app,
        "GET",
        &format!("{pull_uri}&cursor={}", urlencoding_simple(cursor)),
        &fx_a.token,
        fx_a.tenant_id,
        None,
    )
    .await;
    assert_eq!(st_pull2, StatusCode::OK);

    // Cross-tenant RLS: Tenant B cannot pull Tenant A's outlet
    let (st_x, _) = json_req(&app, "GET", &pull_uri, &fx_b.token, fx_b.tenant_id, None).await;
    assert_eq!(st_x, StatusCode::NOT_FOUND);
}

fn urlencoding_simple(s: &str) -> String {
    s.replace('+', "%2B").replace(':', "%3A")
}
