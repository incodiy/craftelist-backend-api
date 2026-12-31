use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use chrono::{Duration, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::worker::jobs::sweep_expired_reservations;
use craftelist_api::{build_router, AppState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

async fn setup() -> (axum::Router, AppState) {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL");
    let redis_url = env::var("REDIS_URL").expect("REDIS_URL");
    let jwt = env::var("JWT_SECRET").expect("JWT_SECRET");
    let cfg = AppConfig {
        app_host: "127.0.0.1".to_owned(),
        app_port: 8080,
        database_url: db.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt,
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(),
        data_encryption_key: [5u8; 32],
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
    };
    let pg = PgPoolOptions::new().max_connections(5).connect(&db).await.unwrap();
    let redis = redis::Client::open(redis_url.as_str()).unwrap().get_connection_manager().await.unwrap();
    let s3 = S3Signer::from_config(&cfg);
    let st = AppState { config: cfg, pg, redis, s3 };
    (build_router(st.clone()).unwrap(), st)
}

async fn req_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    tok: &str,
    tid: Uuid,
    idem: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {tok}"))
        .header("X-Tenant-Id", tid.to_string());
    if let Some(k) = idem {
        b = b.header("Idempotency-Key", k);
    }
    let req = if let Some(v) = body {
        b.header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})))
}

struct Fix {
    ta: Uuid,
    tb: Uuid,
    own_a: Uuid,
    csh1_a: Uuid,
    csh2_a: Uuid,
    own_b: Uuid,
    out_a: Uuid,
    fg_item_a: Uuid,
    var_ready_a: Uuid,
    var_po_only_a: Uuid,
    foreign_mod_id: Uuid,
    cash_pm: Uuid,
    qris_static_pm: Uuid,
    dyn_qris_pm: Uuid,
    inactive_pm: Uuid,
    shift1_id: Uuid,
    shift2_id: Uuid,
}

async fn seed(st: &AppState) -> Fix {
    let hex = Uuid::now_v7().simple().to_string();
    let sfx = &hex[hex.len() - 8..];
    let (ta, tb) = (Uuid::now_v7(), Uuid::now_v7());
    let (own_a, csh1_a, csh2_a, own_b) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (out_a, wh, loc, cat, unit) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (fg_item_a, prod_a, prod_other, var_ready_a, var_po_only_a) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (mg_other, foreign_mod_id) = (Uuid::now_v7(), Uuid::now_v7());
    let (cash_pm, qris_static_pm, dyn_qris_pm, inactive_pm) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (shift1_id, shift2_id) = (Uuid::now_v7(), Uuid::now_v7());
    let sfx_c = sfx.to_owned();

    with_auth_tx(&st.pg, move |mut tx| async move {
        for (u, em) in [
            (own_a, format!("oa-{sfx_c}@p0.local")),
            (csh1_a, format!("c1-{sfx_c}@p0.local")),
            (csh2_a, format!("c2-{sfx_c}@p0.local")),
            (own_b, format!("ob-{sfx_c}@p0.local")),
        ] {
            sqlx::query("INSERT INTO users (id,email,password_hash,full_name,platform_role) VALUES ($1,$2,'$argon2id$v=19$m=19456,t=2,p=1$t$t','U','USER')")
                .bind(u).bind(em).execute(&mut *tx).await?;
        }
        for (tid, sl, own) in [(ta, format!("p0a-{sfx_c}"), own_a), (tb, format!("p0b-{sfx_c}"), own_b)] {
            sqlx::query("INSERT INTO tenants (id,slug,business_name,owner_user_id,status) VALUES ($1,$2,'Bakery P0',$3,'ACTIVE')")
                .bind(tid).bind(sl).bind(own).execute(&mut *tx).await?;
        }
        for (tid, u, r) in [(ta, own_a, "OWNER"), (ta, csh1_a, "CASHIER"), (ta, csh2_a, "CASHIER"), (tb, own_b, "OWNER")] {
            sqlx::query("INSERT INTO tenant_memberships (id,tenant_id,user_id,role,is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(tid).bind(u).bind(r).execute(&mut *tx).await?;
        }
        Ok(((), tx))
    }).await.unwrap();

    let qr = format!("qrp0-{sfx}");
    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query("INSERT INTO outlets (id,tenant_id,code,name,address,city,is_open,auto_complete_walk_in_ready,qr_token) VALUES ($1,$2,'OP0','Outlet P0','Jl T','Bandung',TRUE,FALSE,$3)")
            .bind(out_a).bind(ta).bind(qr).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO warehouses (id,tenant_id,outlet_id,code,name) VALUES ($1,$2,$3,'WP0','Gudang')")
            .bind(wh).bind(ta).bind(out_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO storage_locations (id,tenant_id,warehouse_id,code,name,temperature_zone) VALUES ($1,$2,$3,'LP0','Rak','AMBIENT')")
            .bind(loc).bind(ta).bind(wh).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO categories (id,tenant_id,category_scope,name) VALUES ($1,$2,'BOTH','Cake')")
            .bind(cat).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO units (id,tenant_id,code,name,dimension,is_base_unit) VALUES ($1,$2,'pcs','Pcs','COUNT'::unit_dimension,TRUE)")
            .bind(unit).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO inventory_items (id,tenant_id,sku_code,name,item_type,category_id,base_unit_id,reference_unit_cost,min_stock_alert) VALUES ($1,$2,'FG-P0','Cake P0','FINISHED_GOOD',$3,$4,15000,3)")
            .bind(fg_item_a).bind(ta).bind(cat).bind(unit).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO inventory_lots (id,tenant_id,outlet_id,storage_location_id,inventory_item_id,source_type,lot_code,expiry_date,qty_initial,qty_remaining,actual_unit_cost,initial_total_value,remaining_value) VALUES ($1,$2,$3,$4,$5,'PRODUCTION','LOTP0',CURRENT_DATE+10,10,10,15000,150000,150000)")
            .bind(Uuid::now_v7()).bind(ta).bind(out_a).bind(loc).bind(fg_item_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO products (id,tenant_id,category_id,name,slug,is_preorder_enabled,is_ready_stock_enabled,is_published_storefront) VALUES ($1,$2,$3,'Cake Ready','cake-ready',TRUE,TRUE,TRUE),($4,$2,$3,'Other Cake','other-cake',TRUE,TRUE,TRUE)")
            .bind(prod_a).bind(ta).bind(cat).bind(prod_other).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO product_variants (id,tenant_id,product_id,sku_code,name,linked_inventory_item_id,product_fulfillment_mode,selling_price,prep_time_minutes,is_active) VALUES ($1,$2,$3,'RDY-1','Reg',$4,'HYBRID',50000,0,TRUE),($5,$2,$3,'PO-1','PO Only',$4,'MADE_TO_ORDER_PO',60000,0,TRUE)")
            .bind(var_ready_a).bind(ta).bind(prod_a).bind(fg_item_a).bind(var_po_only_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO modifier_groups (id,tenant_id,name,selection_mode,min_select,max_select,is_required) VALUES ($1,$2,'Other Toppings','SINGLE',0,1,FALSE)")
            .bind(mg_other).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO product_modifier_group_links (id,tenant_id,product_id,modifier_group_id) VALUES ($1,$2,$3,$4)")
            .bind(Uuid::now_v7()).bind(ta).bind(prod_other).bind(mg_other).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO product_modifiers (id,tenant_id,modifier_group_id,name,price_delta) VALUES ($1,$2,$3,'Gold Leaf',5000)")
            .bind(foreign_mod_id).bind(ta).bind(mg_other).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO payment_methods (id,tenant_id,code,name,channel_type,is_offline_allowed,requires_manual_verification,is_active) VALUES \
            ($1,$2,'CASH','Tunai','CASH'::payment_channel_type,TRUE,FALSE,TRUE),\
            ($3,$2,'QRIS','QRIS Statis','STATIC_QRIS'::payment_channel_type,TRUE,TRUE,TRUE),\
            ($4,$2,'DQ','Dyn QRIS','DYNAMIC_QRIS'::payment_channel_type,FALSE,FALSE,TRUE),\
            ($5,$2,'OFF','Nonaktif','CASH'::payment_channel_type,FALSE,FALSE,FALSE)")
            .bind(cash_pm).bind(ta).bind(qris_static_pm).bind(dyn_qris_pm).bind(inactive_pm).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO cashier_shifts (id,tenant_id,outlet_id,cashier_user_id,opened_at,opening_cash,status) VALUES ($1,$2,$3,$4,NOW(),100000,'OPEN'::cashier_shift_status),($5,$2,$3,$6,NOW(),200000,'OPEN'::cashier_shift_status)")
            .bind(shift1_id).bind(ta).bind(out_a).bind(csh1_a).bind(shift2_id).bind(csh2_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO tenant_customers (id,tenant_id,display_name,phone) VALUES ($1,$2,'Budi Demo','628123456789')")
            .bind(Uuid::now_v7()).bind(ta).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await.unwrap();

    Fix { ta, tb, own_a, csh1_a, csh2_a, own_b, out_a, fg_item_a, var_ready_a, var_po_only_a, foreign_mod_id, cash_pm, qris_static_pm, dyn_qris_pm, inactive_pm, shift1_id, shift2_id }
}

#[tokio::test]
async fn pos_p0_guards_tab_mode_shift_refund_expiry_and_rls() {
    let (app, st) = setup().await;
    let fx = seed(&st).await;
    let tok_own = issue_access_token(&st.config.jwt_secret, fx.own_a, "USER", false, 15).unwrap();
    let tok_c1 = issue_access_token(&st.config.jwt_secret, fx.csh1_a, "USER", false, 15).unwrap();
    let tok_c2 = issue_access_token(&st.config.jwt_secret, fx.csh2_a, "USER", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, fx.own_b, "USER", false, 15).unwrap();

    // P0-11: MADE_TO_ORDER_PO rejected on WALK_IN
    let (s_po, _) = req_json(&app, "POST", "/api/v1/orders", &tok_c1, fx.ta, Some("p0-11-bad"), Some(json!({
        "outlet_id": fx.out_a, "channel": "WEB_POS", "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": fx.var_po_only_a, "qty": "1" }]
    }))).await;
    assert_eq!(s_po, StatusCode::CONFLICT);

    // P0-11 check-availability + min_stock_alert + cross-tenant isolation
    let (s_av, b_av) = req_json(&app, "POST", "/api/v1/products/check-availability", &tok_c1, fx.ta, None, Some(json!({
        "outlet_id": fx.out_a, "order_type": "WALK_IN", "variant_ids": [fx.var_ready_a, fx.var_po_only_a]
    }))).await;
    assert_eq!(s_av, StatusCode::OK);
    let arr = b_av["data"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert!(arr.iter().any(|x| x["variant_id"] == fx.var_po_only_a.to_string() && x["mode_compatible"] == false));
    assert!(arr.iter().any(|x| x["variant_id"] == fx.var_ready_a.to_string() && x["min_stock_alert"] == "3.0000"));
    let (s_cust_b, b_cust_b) = req_json(&app, "GET", "/api/v1/customers?q=Budi", &tok_b, fx.tb, None, None).await;
    assert_eq!(s_cust_b, StatusCode::OK);
    assert_eq!(b_cust_b["data"].as_array().unwrap().len(), 0);

    // P0-6: foreign modifier rejected
    let (s_mod, _) = req_json(&app, "POST", "/api/v1/orders", &tok_c1, fx.ta, Some("p0-6-bad"), Some(json!({
        "outlet_id": fx.out_a, "channel": "WEB_POS", "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": fx.var_ready_a, "qty": "1", "modifier_ids": [fx.foreign_mod_id] }]
    }))).await;
    assert_eq!(s_mod, StatusCode::UNPROCESSABLE_ENTITY);

    // P0-13: cashier 1 cannot attach cashier 2's shift
    let (s_sh, _) = req_json(&app, "POST", "/api/v1/orders", &tok_c1, fx.ta, Some("p0-13-bad"), Some(json!({
        "outlet_id": fx.out_a, "cashier_shift_id": fx.shift2_id, "channel": "WEB_POS",
        "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": fx.var_ready_a, "qty": "1" }]
    }))).await;
    assert_eq!(s_sh, StatusCode::FORBIDDEN);

    // Create WALK_IN order under cashier 1 (qty=2, total=100000)
    let (s_ord, b_ord) = req_json(&app, "POST", "/api/v1/orders", &tok_c1, fx.ta, Some("p0-ord-1"), Some(json!({
        "outlet_id": fx.out_a, "channel": "WEB_POS", "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": fx.var_ready_a, "qty": "2" }]
    }))).await;
    assert_eq!(s_ord, StatusCode::CREATED);
    let oid = Uuid::parse_str(b_ord["data"]["id"].as_str().unwrap()).unwrap();
    assert!(b_ord["data"]["reservation_expires_at"].is_string());

    // P0-1: inactive PM and manual gateway channel rejected
    let (s_inact, _) = req_json(&app, "POST", &format!("/api/v1/orders/{oid}/payments"), &tok_c1, fx.ta, Some("p0-1-inact"), Some(json!({
        "payment_method_id": fx.inactive_pm, "payment_kind": "FULL", "amount": "100000"
    }))).await;
    assert_eq!(s_inact, StatusCode::UNPROCESSABLE_ENTITY);
    let (s_gw, _) = req_json(&app, "POST", &format!("/api/v1/orders/{oid}/payments"), &tok_c1, fx.ta, Some("p0-1-gw"), Some(json!({
        "payment_method_id": fx.dyn_qris_pm, "payment_kind": "FULL", "amount": "100000"
    }))).await;
    assert_eq!(s_gw, StatusCode::UNPROCESSABLE_ENTITY);

    // P0-2: WALK_IN + DEPOSIT_DP rejected & wrong FULL amount rejected
    let (s_dp, _) = req_json(&app, "POST", &format!("/api/v1/orders/{oid}/payments"), &tok_c1, fx.ta, Some("p0-2-dp"), Some(json!({
        "payment_method_id": fx.cash_pm, "payment_kind": "DEPOSIT_DP", "amount": "50000"
    }))).await;
    assert_eq!(s_dp, StatusCode::UNPROCESSABLE_ENTITY);
    let (s_full, _) = req_json(&app, "POST", &format!("/api/v1/orders/{oid}/payments"), &tok_c1, fx.ta, Some("p0-2-full"), Some(json!({
        "payment_method_id": fx.cash_pm, "payment_kind": "FULL", "amount": "90000"
    }))).await;
    assert_eq!(s_full, StatusCode::CONFLICT);

    // P0-4: Split payment (Cash 60k + STATIC_QRIS 40k counter_confirmed=true -> READY when auto_complete=false)
    let (s_p1, _) = req_json(&app, "POST", &format!("/api/v1/orders/{oid}/payments"), &tok_c1, fx.ta, Some("p0-split-1"), Some(json!({
        "payment_method_id": fx.cash_pm, "payment_kind": "BALANCE_SETTLEMENT", "amount": "60000"
    }))).await;
    assert_eq!(s_p1, StatusCode::CREATED);
    let (s_p2, b_p2) = req_json(&app, "POST", &format!("/api/v1/orders/{oid}/payments"), &tok_c1, fx.ta, Some("p0-split-2"), Some(json!({
        "payment_method_id": fx.qris_static_pm, "payment_kind": "BALANCE_SETTLEMENT", "amount": "40000", "counter_confirmed": true
    }))).await;
    assert_eq!(s_p2, StatusCode::CREATED);
    assert_eq!(b_p2["data"]["verification_status"], "AUTO_VERIFIED");
    assert_eq!(b_p2["data"]["confirmed_by_user_id"], fx.csh1_a.to_string());

    // Close shift 1 -> expected = 100000 + 60000 = 160000
    let (s_cs1, b_cs1) = req_json(&app, "POST", &format!("/api/v1/shifts/{}/close", fx.shift1_id), &tok_c1, fx.ta, None, Some(json!({
        "actual_counted_cash": "160000"
    }))).await;
    assert_eq!(s_cs1, StatusCode::OK);
    assert_eq!(b_cs1["data"]["expected_cash"], "160000.0000");

    // P0-12: VOID INPUT_ERROR_UNHANDLED rejected because shift 1 is CLOSED and stock was consumed
    let (s_vbad, _) = req_json(&app, "POST", &format!("/api/v1/orders/{oid}/void-or-refund"), &tok_own, fx.ta, Some("p0-12-void"), Some(json!({
        "action": "VOID", "void_reason_kind": "INPUT_ERROR_UNHANDLED", "reason": "Telat void"
    }))).await;
    assert_eq!(s_vbad, StatusCode::CONFLICT);

    // P0-3: Enable auto_complete_walk_in_ready -> new WALK_IN goes directly to COMPLETED
    let (s_upd, _) = req_json(&app, "PATCH", &format!("/api/v1/outlets/{}/status", fx.out_a), &tok_own, fx.ta, None, Some(json!({
        "auto_complete_walk_in_ready": true
    }))).await;
    assert_eq!(s_upd, StatusCode::OK);
    let (_, b_o2) = req_json(&app, "POST", "/api/v1/orders", &tok_c2, fx.ta, Some("p0-ord-2"), Some(json!({
        "outlet_id": fx.out_a, "channel": "WEB_POS", "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": fx.var_ready_a, "qty": "1" }]
    }))).await;
    let oid2 = Uuid::parse_str(b_o2["data"]["id"].as_str().unwrap()).unwrap();
    let (s_pay2, _) = req_json(&app, "POST", &format!("/api/v1/orders/{oid2}/payments"), &tok_c2, fx.ta, Some("p0-pay-2"), Some(json!({
        "payment_method_id": fx.cash_pm, "payment_kind": "FULL", "amount": "50000"
    }))).await;
    assert_eq!(s_pay2, StatusCode::CREATED);
    let (_, b_o2_det) = req_json(&app, "GET", &format!("/api/v1/orders/{oid2}"), &tok_c2, fx.ta, None, None).await;
    assert_eq!(b_o2_det["data"]["status"], "COMPLETED");

    // P0-9 & P0-12: Open an active shift for owner, then process proportional SPLIT refund (50k -> 30k Cash + 20k QRIS).
    // Assert refund is attributed to owner's active shift (NOT closed shift1_id!).
    let (s_own_sh, b_own_sh) = req_json(&app, "POST", "/api/v1/shifts/open", &tok_own, fx.ta, Some("p0-9-own-sh"), Some(json!({
        "outlet_id": fx.out_a, "opening_cash": "500000"
    }))).await;
    assert_eq!(s_own_sh, StatusCode::CREATED);
    let own_shift_id = b_own_sh["data"]["id"].as_str().unwrap().to_owned();

    let (s_ref, b_ref) = req_json(&app, "POST", &format!("/api/v1/orders/{oid}/void-or-refund"), &tok_own, fx.ta, Some("p0-12-ref"), Some(json!({
        "action": "REFUND", "void_reason_kind": "DAMAGED_FOOD_RETURN", "refund_amount": "50000", "reason": "Rusak"
    }))).await;
    assert_eq!(s_ref, StatusCode::OK);
    let refunds: Vec<&Value> = b_ref["data"]["payments"].as_array().unwrap().iter().filter(|p| p["payment_kind"] == "REFUND").collect();
    assert_eq!(refunds.len(), 2, "SPLIT refund must allocate proportionally across Cash & QRIS");
    let (_, s1_sum) = req_json(&app, "GET", &format!("/api/v1/shifts/{}/summary", fx.shift1_id), &tok_own, fx.ta, None, None).await;
    assert_eq!(s1_sum["data"]["cash_refunds"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::ZERO);
    let (_, own_sum) = req_json(&app, "GET", &format!("/api/v1/shifts/{own_shift_id}/summary"), &tok_own, fx.ta, None, None).await;
    assert_eq!(own_sum["data"]["cash_refunds"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(30_000));
    assert_eq!(own_sum["data"]["expected_cash"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(470_000));

    // P0-10: Unpaid WALK_IN expires via worker sweep & restores FEFO lot qty
    let (_, b_o3) = req_json(&app, "POST", "/api/v1/orders", &tok_c2, fx.ta, Some("p0-ord-3"), Some(json!({
        "outlet_id": fx.out_a, "channel": "WEB_POS", "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
        "items": [{ "product_variant_id": fx.var_ready_a, "qty": "2" }]
    }))).await;
    let oid3 = Uuid::parse_str(b_o3["data"]["id"].as_str().unwrap()).unwrap();
    let expired_at = Utc::now() - Duration::minutes(1);
    with_tenant_tx(&st.pg, fx.ta, fx.own_a, move |mut tx| async move {
        sqlx::query("UPDATE orders SET reservation_expires_at=$3 WHERE id=$1 AND tenant_id=$2")
            .bind(oid3).bind(fx.ta).bind(expired_at).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await.unwrap();
    let before_qty: Decimal = with_tenant_tx(&st.pg, fx.ta, fx.own_a, move |mut tx| async move {
        let (q,): (Decimal,) = sqlx::query_as("SELECT COALESCE(SUM(qty_remaining),0) FROM inventory_lots WHERE tenant_id=$1 AND inventory_item_id=$2")
            .bind(fx.ta).bind(fx.fg_item_a).fetch_one(&mut *tx).await?;
        Ok((q, tx))
    }).await.unwrap();
    let _ = sweep_expired_reservations(&st.pg).await.unwrap();
    let after_qty: Decimal = with_tenant_tx(&st.pg, fx.ta, fx.own_a, move |mut tx| async move {
        let (q,): (Decimal,) = sqlx::query_as("SELECT COALESCE(SUM(qty_remaining),0) FROM inventory_lots WHERE tenant_id=$1 AND inventory_item_id=$2")
            .bind(fx.ta).bind(fx.fg_item_a).fetch_one(&mut *tx).await?;
        Ok((q, tx))
    }).await.unwrap();
    assert_eq!(after_qty - before_qty, Decimal::from(2), "Expired WALK_IN must restore FEFO qty");
}
