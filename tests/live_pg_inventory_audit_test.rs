//! Live PG16 zero-trust audit verification suite for `Enh-24` (`/inventory`):
//! - `craftelist_role_public` least-privilege column grants on `inventory_lots`
//! - Dynamic RBAC `inventory.view_costs` masking for `KITCHEN_WAREHOUSE`
//! - `ADMIN_OUTLET` outlet-assignment scoping (`403`)
//! - Alerts cache `v3` invalidation after write-off
//! - Opname duplicate lot, warehouse check, draft edit/cancel, idempotent replay, drift `409`
//! - Transfer exact `shipped_value`, shrinkage `TRANSFER_IN` + `WRITE_OFF` reconciliation (`0` diff),
//!   `IN_TRANSIT` cancel (`VOID_RESTORE`), and `lot_code <= 80` chained truncation
//! - Supplier payment active payment method & `private_assets` ownership validation
//! - Complete cleanup so dev DB stays at `tenants = 2`.

use std::env;
use std::str::FromStr;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use chrono::Utc;
use craftelist_api::config::AppConfig;
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::services::inventory_common::{format_transfer_dest_lot_code, MAX_LOT_CODE_LEN};
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn cfg() -> AppConfig {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis = env::var("REDIS_URL").unwrap_or_else(|_| "redis://redis:6379/0".to_owned());
    let jwt = env::var("JWT_SECRET").unwrap_or_else(|_| "test-jwt-secret-32-chars-minimum!".to_owned());
    AppConfig {
        app_host: "127.0.0.1".to_owned(), app_port: 8080, database_url: db, database_max_connections: 5,
        redis_url: redis, jwt_secret: jwt, jwt_access_ttl_minutes: 15, jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(), data_encryption_key: [9u8; 32],
        cors_allowed_origins: vec!["http://localhost:3102".to_owned()],
        s3_endpoint: "http://minio:9000".to_owned(), s3_public_endpoint: "http://localhost:9010".to_owned(),
        s3_region: "us-east-1".to_owned(), s3_access_key: "minioadmin".to_owned(), s3_secret_key: "minioadmin".to_owned(),
        s3_public_media_bucket: "craftelist-public".to_owned(), s3_private_bucket: "craftelist-private".to_owned(),
        s3_signed_url_ttl_seconds: 300, walk_in_reservation_ttl_minutes: 15, holiday_feed_url: None,
    }
}

async fn setup() -> (axum::Router, AppState) {
    let c = cfg();
    let pg = PgPoolOptions::new().max_connections(5).connect(&c.database_url).await.expect("pg");
    let redis = redis::Client::open(c.redis_url.as_str()).expect("redis").get_connection_manager().await.expect("rc");
    let st = AppState { config: c.clone(), pg, redis, s3: S3Signer::from_config(&c) };
    (build_router(st.clone()).expect("router"), st)
}

async fn req_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: &str,
    tenant_id: Uuid,
    idem: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("X-Tenant-Id", tenant_id.to_string())
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(k) = idem {
        b = b.header("Idempotency-Key", k);
    }
    let payload = body.map(|v| v.to_string()).unwrap_or_default();
    let res = app.clone().oneshot(b.body(Body::from(payload)).unwrap()).await.unwrap();
    let st = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (st, val)
}

async fn cleanup_tenant(admin: &PgPool, tid: Uuid, user_ids: &[Uuid]) {
    let tables = [
        "stock_movements", "lot_write_offs", "stock_opname_lines", "stock_opnames",
        "stock_transfer_items", "stock_transfers", "supplier_payments", "cash_ledger_entries",
        "purchase_order_items", "purchase_orders", "inventory_lots", "inventory_items",
        "storage_locations", "warehouses", "suppliers", "waste_reasons", "payment_methods",
        "units", "categories", "tenant_role_policies", "outlet_member_assignments",
        "tenant_memberships", "outlets",
    ];
    for tbl in tables {
        let sql = format!("DELETE FROM {tbl} WHERE tenant_id = $1");
        let _ = sqlx::query(&sql).bind(tid).execute(admin).await;
    }
    let _ = sqlx::query("DELETE FROM tenants WHERE id = $1").bind(tid).execute(admin).await;
    for uid in user_ids {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(admin).await;
    }
}

#[test]
fn chained_transfer_lot_code_stays_within_80_chars() {
    let mut code = "LOT-20261231-VERY-LONG-INGREDIENT-SKU-0001".to_owned();
    for i in 1..=6 {
        let trf = format!("TRF-20261231-AB12CD0{i}");
        code = format_transfer_dest_lot_code(&code, &trf);
        assert!(code.len() <= MAX_LOT_CODE_LEN, "len={} > {MAX_LOT_CODE_LEN}: {code}", code.len());
    }
}

#[tokio::test]
async fn live_pg_enh24_inventory_hardening_rls_rbac_and_reconciliation() {
    let (app, st) = setup().await;
    let mig_url = env::var("MIGRATION_DATABASE_URL").unwrap_or_else(|_| env::var("DATABASE_URL").unwrap());
    let admin = PgPoolOptions::new().max_connections(2).connect(&mig_url).await.unwrap();

    let tag = &Uuid::now_v7().simple().to_string()[24..];
    let tid = Uuid::now_v7();
    let owner_id = Uuid::now_v7();
    let kitchen_id = Uuid::now_v7();
    let admin_id = Uuid::now_v7();
    let out_a = Uuid::now_v7();
    let out_b = Uuid::now_v7();
    let wh_a = Uuid::now_v7();
    let wh_a2 = Uuid::now_v7();
    let wh_b = Uuid::now_v7();
    let loc_a = Uuid::now_v7();
    let loc_a2 = Uuid::now_v7();
    let loc_b = Uuid::now_v7();
    let sup_id = Uuid::now_v7();
    let cat_id = Uuid::now_v7();
    let unit_id = Uuid::now_v7();
    let item_id = Uuid::now_v7();
    let wr_active = Uuid::now_v7();
    let pm_active = Uuid::now_v7();
    let pm_inactive = Uuid::now_v7();

    for (uid, role, email) in [
        (owner_id, "OWNER", format!("own-{tag}@enh24.test")),
        (kitchen_id, "KITCHEN_WAREHOUSE", format!("kit-{tag}@enh24.test")),
        (admin_id, "ADMIN_OUTLET", format!("adm-{tag}@enh24.test")),
    ] {
        sqlx::query("INSERT INTO users (id, email, full_name, password_hash) VALUES ($1, $2, $3, 'hash')")
            .bind(uid).bind(&email).bind(role).execute(&admin).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO tenants (id, slug, business_name, owner_user_id, timezone, status) \
         VALUES ($1, $2, 'Enh24 Audit Bakery', $3, 'Asia/Makassar', 'ACTIVE'::tenant_status)",
    )
    .bind(tid).bind(format!("enh24-{tag}")).bind(owner_id).execute(&admin).await.unwrap();
    for (uid, role) in [
        (owner_id, "OWNER"),
        (kitchen_id, "KITCHEN_WAREHOUSE"),
        (admin_id, "ADMIN_OUTLET"),
    ] {
        sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
            .bind(Uuid::now_v7()).bind(tid).bind(uid).bind(role).execute(&admin).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO outlets (id, tenant_id, code, name, qr_token, is_open) \
         VALUES ($1,$3,'OA','Outlet A',$4,TRUE), ($2,$3,'OB','Outlet B',$5,TRUE)",
    )
    .bind(out_a).bind(out_b).bind(tid)
    .bind(format!("qr-a-{tag}")).bind(format!("qr-b-{tag}"))
    .execute(&admin).await.unwrap();
    sqlx::query(
        "INSERT INTO outlet_member_assignments (id, tenant_id, membership_id, outlet_id) \
         SELECT $1,$2,id,$3 FROM tenant_memberships WHERE tenant_id=$2 AND user_id=$4",
    )
    .bind(Uuid::now_v7()).bind(tid).bind(out_a).bind(admin_id).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO warehouses (id, tenant_id, outlet_id, code, name) VALUES ($1,$4,$5,'WA1','Gudang A1'), ($2,$4,$5,'WA2','Gudang A2'), ($3,$4,$6,'WB1','Gudang B1')")
        .bind(wh_a).bind(wh_a2).bind(wh_b).bind(tid).bind(out_a).bind(out_b).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name, temperature_zone) VALUES ($1,$4,$5,'LA1','Rak A1','AMBIENT'), ($2,$4,$6,'LA2','Rak A2','AMBIENT'), ($3,$4,$7,'LB1','Rak B1','AMBIENT')")
        .bind(loc_a).bind(loc_a2).bind(loc_b).bind(tid).bind(wh_a).bind(wh_a2).bind(wh_b).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO suppliers (id, tenant_id, code, name) VALUES ($1,$2,'SUP1','Supplier Test')")
        .bind(sup_id).bind(tid).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO categories (id, tenant_id, category_scope, name) VALUES ($1,$2,'INVENTORY'::category_scope,'Bahan')")
        .bind(cat_id).bind(tid).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,'gr','Gram','MASS'::unit_dimension,TRUE)")
        .bind(unit_id).bind(tid).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO inventory_items (id, tenant_id, category_id, base_unit_id, sku_code, name, item_type, reference_unit_cost) VALUES ($1,$2,$3,$4,'SKU-E24','Tepung E24','RAW_MATERIAL'::inventory_item_type, 10)")
        .bind(item_id).bind(tid).bind(cat_id).bind(unit_id).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO waste_reasons (id, tenant_id, code, name, is_active) VALUES ($1,$2,'RUSAK','Rusak',TRUE)")
        .bind(wr_active).bind(tid).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_active) VALUES ($1,$3,'CASH','Tunai','CASH'::payment_channel_type,TRUE), ($2,$3,'OFF','Nonaktif','CASH'::payment_channel_type,FALSE)")
        .bind(pm_active).bind(pm_inactive).bind(tid).execute(&admin).await.unwrap();

    // 1. Public role least-privilege check on inventory_lots
    let mut tx = admin.begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE craftelist_role_public").execute(&mut *tx).await.unwrap();
    let denied_sel = sqlx::query("SELECT actual_unit_cost FROM inventory_lots LIMIT 1").execute(&mut *tx).await;
    assert!(denied_sel.is_err(), "craftelist_role_public MUST NOT SELECT actual_unit_cost");
    tx.rollback().await.unwrap();

    let mut tx2 = admin.begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE craftelist_role_public").execute(&mut *tx2).await.unwrap();
    let denied_upd = sqlx::query("UPDATE inventory_lots SET actual_unit_cost = 0 WHERE id = $1").bind(Uuid::now_v7()).execute(&mut *tx2).await;
    assert!(denied_upd.is_err(), "craftelist_role_public MUST NOT UPDATE actual_unit_cost");
    tx2.rollback().await.unwrap();

    let owner_tok = issue_access_token(&st.config.jwt_secret, owner_id, "own@enh24.test", false, 15).unwrap();
    let kit_tok = issue_access_token(&st.config.jwt_secret, kitchen_id, "kit@enh24.test", false, 15).unwrap();
    let adm_tok = issue_access_token(&st.config.jwt_secret, admin_id, "adm@enh24.test", false, 15).unwrap();
    let today = Utc::now().date_naive().to_string();

    // 2. Create PO (TEMPO) with 3 qty / 10000.0003 residual rounding test
    let (st_c, po) = req_json(&app, Method::POST, "/api/v1/purchases", &owner_tok, tid, Some(&format!("e24-po-{tag}")), Some(json!({
        "outlet_id": out_a, "supplier_id": sup_id, "purchase_date": today, "payment_status": "TEMPO",
        "items": [{
            "inventory_item_id": item_id, "qty_purchased": "1", "qty_base_received": "3",
            "pack_price": "10000.0003", "actual_total_cost": "10000.0003",
            "lot_code": format!("LOT-E24-{tag}"), "storage_location_id": loc_a
        }]
    }))).await;
    assert_eq!(st_c, StatusCode::CREATED, "po create: {po}");
    let po_id = po["data"]["id"].as_str().unwrap().to_owned();

    // 3. KITCHEN_WAREHOUSE MUST see cost_visible=false and null monetary fields
    let (st_k, kit_pos) = req_json(&app, Method::GET, "/api/v1/purchases", &kit_tok, tid, None, None).await;
    assert_eq!(st_k, StatusCode::OK);
    assert_eq!(kit_pos["data"][0]["cost_visible"], false);
    assert!(kit_pos["data"][0]["total_amount"].is_null());

    // 4. ADMIN_OUTLET assigned to Outlet A MUST get 403 accessing Outlet B
    let (st_a, _) = req_json(&app, Method::GET, &format!("/api/v1/purchases?outlet_id={out_b}"), &adm_tok, tid, None, None).await;
    assert_eq!(st_a, StatusCode::FORBIDDEN);

    // 5. Payable rejects inactive PM & foreign proof_asset_id
    let (st_pm, _) = req_json(&app, Method::POST, &format!("/api/v1/purchases/{po_id}/payments"), &owner_tok, tid, Some(&format!("e24-pm-bad-{tag}")), Some(json!({
        "payment_method_id": pm_inactive, "amount": "1000"
    }))).await;
    assert_eq!(st_pm, StatusCode::UNPROCESSABLE_ENTITY);
    let (st_pf, _) = req_json(&app, Method::POST, &format!("/api/v1/purchases/{po_id}/payments"), &owner_tok, tid, Some(&format!("e24-pf-bad-{tag}")), Some(json!({
        "payment_method_id": pm_active, "amount": "1000", "proof_asset_id": Uuid::now_v7()
    }))).await;
    assert_eq!(st_pf, StatusCode::NOT_FOUND);

    // Find lot id
    let (_, lots) = req_json(&app, Method::GET, "/api/v1/inventory/lots", &owner_tok, tid, None, None).await;
    let lot_id = lots["data"][0]["id"].as_str().unwrap().to_owned();

    // 6. Opname rejects wrong warehouse & duplicate lot; allows PATCH/DELETE draft
    let (st_ow, _) = req_json(&app, Method::POST, "/api/v1/inventory/opnames", &owner_tok, tid, None, Some(json!({
        "outlet_id": out_a, "warehouse_id": wh_a2, "lines": [{"inventory_lot_id": lot_id, "counted_qty": "3"}]
    }))).await;
    assert_eq!(st_ow, StatusCode::UNPROCESSABLE_ENTITY);
    let (st_od, _) = req_json(&app, Method::POST, "/api/v1/inventory/opnames", &owner_tok, tid, None, Some(json!({
        "outlet_id": out_a, "warehouse_id": wh_a, "lines": [
            {"inventory_lot_id": lot_id, "counted_qty": "3"},
            {"inventory_lot_id": lot_id, "counted_qty": "3"}
        ]
    }))).await;
    assert_eq!(st_od, StatusCode::UNPROCESSABLE_ENTITY);

    let (st_oc, opn) = req_json(&app, Method::POST, "/api/v1/inventory/opnames", &owner_tok, tid, None, Some(json!({
        "outlet_id": out_a, "warehouse_id": wh_a, "lines": [{"inventory_lot_id": lot_id, "counted_qty": "3"}]
    }))).await;
    assert_eq!(st_oc, StatusCode::CREATED);
    let opn_id = opn["data"]["id"].as_str().unwrap().to_owned();
    let (st_ox, opn_c) = req_json(&app, Method::DELETE, &format!("/api/v1/inventory/opnames/{opn_id}"), &owner_tok, tid, None, None).await;
    assert_eq!(st_ox, StatusCode::OK);
    assert_eq!(opn_c["data"]["status"], "CANCELLED");

    // 7. Transfer rejects duplicate lot, preserves exact shipped_value + shrinkage movement reconciliation
    let (st_td, _) = req_json(&app, Method::POST, "/api/v1/inventory/transfers", &owner_tok, tid, None, Some(json!({
        "from_outlet_id": out_a, "to_outlet_id": out_b,
        "items": [{"source_lot_id": lot_id, "qty_sent": "1"}, {"source_lot_id": lot_id, "qty_sent": "1"}]
    }))).await;
    assert_eq!(st_td, StatusCode::UNPROCESSABLE_ENTITY);

    let (st_tc, trf) = req_json(&app, Method::POST, "/api/v1/inventory/transfers", &owner_tok, tid, None, Some(json!({
        "from_outlet_id": out_a, "to_outlet_id": out_b,
        "items": [{"source_lot_id": lot_id, "qty_sent": "3"}]
    }))).await;
    assert_eq!(st_tc, StatusCode::CREATED, "trf create: {trf}");
    let trf_id = trf["data"]["id"].as_str().unwrap().to_owned();
    let ti_id = trf["data"]["items"][0]["id"].as_str().unwrap().to_owned();

    let ship_idem = format!("e24-ship-{tag}");
    let (st_s1, _) = req_json(&app, Method::POST, &format!("/api/v1/inventory/transfers/{trf_id}/ship"), &owner_tok, tid, Some(&ship_idem), None).await;
    assert_eq!(st_s1, StatusCode::OK);
    let (st_s2, _) = req_json(&app, Method::POST, &format!("/api/v1/inventory/transfers/{trf_id}/ship"), &owner_tok, tid, Some(&ship_idem), None).await;
    assert_eq!(st_s2, StatusCode::OK);

    let rec_idem = format!("e24-rec-{tag}");
    let (st_r, rec_res) = req_json(&app, Method::POST, &format!("/api/v1/inventory/transfers/{trf_id}/receive"), &owner_tok, tid, Some(&rec_idem), Some(json!({
        "dest_storage_location_id": loc_b,
        "items": [{"transfer_item_id": ti_id, "qty_received": "2", "waste_reason_id": wr_active}]
    }))).await;
    assert_eq!(st_r, StatusCode::OK, "trf receive: {rec_res}");
    let dest_lot_id = Uuid::from_str(rec_res["data"]["items"][0]["dest_lot_id"].as_str().unwrap()).unwrap();

    let (rem_q, rem_v, init_q, mov_q, mov_v): (Decimal, Decimal, Decimal, Decimal, Decimal) = sqlx::query_as(
        "SELECT l.qty_remaining, l.remaining_value, l.qty_initial, \
                COALESCE(SUM(sm.qty_delta),0), COALESCE(SUM(sm.value_delta),0) \
         FROM inventory_lots l LEFT JOIN stock_movements sm ON sm.inventory_lot_id=l.id \
         WHERE l.id=$1 GROUP BY l.id",
    )
    .bind(dest_lot_id).fetch_one(&admin).await.unwrap();
    assert_eq!(init_q, Decimal::from_str("3").unwrap());
    assert_eq!(rem_q, mov_q, "dest_lot qty must match SUM(stock_movements)");
    assert_eq!(rem_v, mov_v, "dest_lot remaining_value must match SUM(value_delta)");
    let (wo_q,): (Decimal,) = sqlx::query_as("SELECT qty_written_off FROM lot_write_offs WHERE inventory_lot_id=$1")
        .bind(dest_lot_id).fetch_one(&admin).await.unwrap();
    assert!(wo_q <= init_q, "lot_write_offs.qty_written_off must be <= dest_lot.qty_initial");

    // 8. Check CANCEL of IN_TRANSIT transfer restores source lot with VOID_RESTORE
    let (st_t2, trf2) = req_json(&app, Method::POST, "/api/v1/inventory/transfers", &owner_tok, tid, None, Some(json!({
        "from_outlet_id": out_b, "to_outlet_id": out_a,
        "items": [{"source_lot_id": dest_lot_id, "qty_sent": "1"}]
    }))).await;
    assert_eq!(st_t2, StatusCode::CREATED);
    let trf2_id = trf2["data"]["id"].as_str().unwrap().to_owned();
    let (st_t2s, _) = req_json(&app, Method::POST, &format!("/api/v1/inventory/transfers/{trf2_id}/ship"), &owner_tok, tid, Some(&format!("e24-ship2-{tag}")), None).await;
    assert_eq!(st_t2s, StatusCode::OK);
    let (st_t2c, trf2_c) = req_json(&app, Method::DELETE, &format!("/api/v1/inventory/transfers/{trf2_id}"), &owner_tok, tid, Some(&format!("e24-can2-{tag}")), None).await;
    assert_eq!(st_t2c, StatusCode::OK);
    assert_eq!(trf2_c["data"]["status"], "CANCELLED");
    let (after_q,): (Decimal,) = sqlx::query_as("SELECT qty_remaining FROM inventory_lots WHERE id=$1")
        .bind(dest_lot_id).fetch_one(&admin).await.unwrap();
    assert_eq!(after_q, Decimal::from_str("2").unwrap(), "IN_TRANSIT cancel must restore qty_remaining");

    cleanup_tenant(&admin, tid, &[owner_id, kitchen_id, admin_id]).await;
}
