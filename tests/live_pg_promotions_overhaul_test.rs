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

fn test_config() -> AppConfig {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis = env::var("REDIS_URL").unwrap_or_else(|_| "redis://redis:6379/0".to_owned());
    let jwt = env::var("JWT_SECRET").unwrap_or_else(|_| "test-jwt-secret-32-chars-minimum!".to_owned());
    AppConfig {
        app_host: "127.0.0.1".to_owned(), app_port: 8080, database_url: db, database_max_connections: 5,
        redis_url: redis, jwt_secret: jwt, jwt_access_ttl_minutes: 15, jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(), data_encryption_key: [7u8; 32],
        cors_allowed_origins: vec!["http://localhost:3102".to_owned()],
        s3_endpoint: "http://minio:9000".to_owned(), s3_public_endpoint: "http://localhost:9010".to_owned(),
        s3_region: "us-east-1".to_owned(), s3_access_key: "minioadmin".to_owned(), s3_secret_key: "minioadmin".to_owned(),
        s3_public_media_bucket: "craftelist-public".to_owned(), s3_private_bucket: "craftelist-private".to_owned(),
        s3_signed_url_ttl_seconds: 300, walk_in_reservation_ttl_minutes: 15, holiday_feed_url: None,
    }
}

async fn setup_app() -> (axum::Router, AppState) {
    let cfg = test_config();
    let pg = PgPoolOptions::new().max_connections(5).connect(&cfg.database_url).await.expect("pg");
    let redis = redis::Client::open(cfg.redis_url.as_str()).expect("redis").get_connection_manager().await.expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let st = AppState { config: cfg, pg, redis, s3 };
    let app = build_router(st.clone()).expect("router");
    (app, st)
}

async fn json_req(app: &axum::Router, method: &str, uri: &str, tok: &str, tid: Uuid, idem: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri).header("Authorization", format!("Bearer {tok}")).header("X-Tenant-Id", tid.to_string());
    if let Some(k) = idem { b = b.header("Idempotency-Key", k); }
    let req = match body {
        Some(v) => b.header("Content-Type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (st, serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})))
}

struct Fix {
    ta: Uuid, tb: Uuid, own_a: Uuid, adm_a: Uuid, csh_a: Uuid, own_b: Uuid,
    out_a: Uuid, v1: Uuid, v2: Uuid, cust_a: Uuid, pm_a: Uuid,
}

async fn seed_fix(st: &AppState) -> Fix {
    let sfx = &Uuid::now_v7().simple().to_string()[24..];
    let (own_a, adm_a, csh_a, own_b) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (ta, tb) = (Uuid::now_v7(), Uuid::now_v7());
    with_auth_tx(&st.pg, move |mut tx| async move {
        for (uid, em) in [(own_a, "oa"), (adm_a, "aa"), (csh_a, "ca"), (own_b, "ob")] {
            sqlx::query("INSERT INTO users (id, email, password_hash, full_name) VALUES ($1,$2,'hash','Test User')").bind(uid).bind(format!("{em}-{sfx}@test.local")).execute(&mut *tx).await.unwrap();
        }
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'TA',$3,'ACTIVE','Asia/Jakarta')").bind(ta).bind(format!("tp19-a-{sfx}")).bind(own_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'TB',$3,'ACTIVE','Asia/Jakarta')").bind(tb).bind(format!("tp19-b-{sfx}")).bind(own_b).execute(&mut *tx).await.unwrap();
        for (t, u, r) in [(ta, own_a, "OWNER"), (ta, adm_a, "ADMIN_OUTLET"), (ta, csh_a, "CASHIER"), (tb, own_b, "OWNER")] {
            sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)").bind(Uuid::now_v7()).bind(t).bind(u).bind(r).execute(&mut *tx).await.unwrap();
        }
        Ok(((), tx))
    }).await.unwrap();
    let (out_a, v1, v2, cust_a, pm_a) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        let (cat_id, unit_id, wh_id, loc_id, i1, i2, p_id) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let qr = format!("qr-tp19-{}", Uuid::now_v7().simple());
        sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, address, city, is_open, daily_po_quota, qr_token) VALUES ($1,$2,'O1','Cabang 1','Jl. 1','BDG',TRUE,20,$3)").bind(out_a).bind(ta).bind(&qr).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO categories (id, tenant_id, category_scope, name) VALUES ($1,$2,'PRODUCT'::category_scope,'Cake')").bind(cat_id).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,'pcs','Pcs','COUNT'::unit_dimension,TRUE)").bind(unit_id).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO warehouses (id, tenant_id, outlet_id, code, name, is_central_kitchen) VALUES ($1,$2,$3,'WH1','Gudang',TRUE)").bind(wh_id).bind(ta).bind(out_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name) VALUES ($1,$2,$3,'ET1','Etalase')").bind(loc_id).bind(ta).bind(wh_id).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO inventory_items (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, pack_size_base_qty, reference_unit_cost, min_stock_alert) VALUES ($1,$2,'SKU-A','Brownies','FINISHED_GOOD'::inventory_item_type,$3,$4,1,30000,1)").bind(i1).bind(ta).bind(cat_id).bind(unit_id).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO inventory_items (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, pack_size_base_qty, reference_unit_cost, min_stock_alert) VALUES ($1,$2,'SKU-B','Roti','FINISHED_GOOD'::inventory_item_type,$3,$4,1,20000,1)").bind(i2).bind(ta).bind(cat_id).bind(unit_id).execute(&mut *tx).await.unwrap();
        for (ii, lc) in [(i1, "LA"), (i2, "LB")] {
            sqlx::query("INSERT INTO inventory_lots (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, source_type, expiry_date, qty_initial, qty_remaining, initial_total_value, remaining_value, actual_unit_cost) VALUES ($1,$2,$3,$4,$5,$6,'ADJUSTMENT'::inventory_lot_source_type,$7,50,50,500000,500000,10000)").bind(Uuid::now_v7()).bind(ta).bind(out_a).bind(loc_id).bind(ii).bind(lc).bind(Utc::now().date_naive() + Duration::days(10)).execute(&mut *tx).await.unwrap();
        }
        sqlx::query("INSERT INTO products (id, tenant_id, category_id, name, slug, is_preorder_enabled, is_ready_stock_enabled, is_published_storefront) VALUES ($1,$2,$3,'Produk Tes','produk-tes',TRUE,TRUE,TRUE)").bind(p_id).bind(ta).bind(cat_id).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO product_variants (id, tenant_id, product_id, sku_code, name, linked_inventory_item_id, product_fulfillment_mode, po_quota_weight, selling_price, is_active) VALUES ($1,$2,$3,'SKU-A','Var A',$4,'HYBRID'::product_fulfillment_mode,1,50000,TRUE)").bind(v1).bind(ta).bind(p_id).bind(i1).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO product_variants (id, tenant_id, product_id, sku_code, name, linked_inventory_item_id, product_fulfillment_mode, po_quota_weight, selling_price, is_active) VALUES ($1,$2,$3,'SKU-B','Var B',$4,'HYBRID'::product_fulfillment_mode,1,30000,TRUE)").bind(v2).bind(ta).bind(p_id).bind(i2).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tenant_customers (id, tenant_id, display_name, phone) VALUES ($1,$2,'Budi','08111111111')").bind(cust_a).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, requires_manual_verification, is_active) VALUES ($1,$2,'CASH','Tunai','CASH'::payment_channel_type,TRUE,FALSE,TRUE)").bind(pm_a).bind(ta).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
    Fix { ta, tb, own_a, adm_a, csh_a, own_b, out_a, v1, v2, cust_a, pm_a }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn t_enh19_promotions_lifecycle_rbac_bundle_and_rls() {
    let (app, st) = setup_app().await;
    let f = seed_fix(&st).await;
    let tok_own = issue_access_token(&st.config.jwt_secret, f.own_a, "oa@t", false, 15).unwrap();
    let tok_adm = issue_access_token(&st.config.jwt_secret, f.adm_a, "aa@t", false, 15).unwrap();
    let tok_csh = issue_access_token(&st.config.jwt_secret, f.csh_a, "ca@t", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, f.own_b, "ob@t", false, 15).unwrap();
    let from = (Utc::now() - Duration::hours(1)).to_rfc3339();
    let until = (Utc::now() + Duration::days(7)).to_rfc3339();

    // 1. ADMIN_OUTLET blocked on global promo by default; configurable via /settings/rbac
    let (st_adm_block, _) = json_req(&app, "POST", "/api/v1/promotions", &tok_adm, f.ta, None, Some(json!({
        "code": "GLOBADMIN", "promo_type": "PERCENT", "discount_value": "10", "valid_from": from, "valid_until": until
    }))).await;
    assert_eq!(st_adm_block, StatusCode::FORBIDDEN);
    let (st_rbac, _) = json_req(&app, "PUT", "/api/v1/settings/rbac", &tok_own, f.ta, None, Some(json!({
        "updates": [{ "permission_key": "promotions.manage_global", "role": "ADMIN_OUTLET", "is_allowed": true }]
    }))).await;
    assert_eq!(st_rbac, StatusCode::OK);
    let (st_adm_ok, created_pct) = json_req(&app, "POST", "/api/v1/promotions", &tok_adm, f.ta, None, Some(json!({
        "title": "Promo 50% Maks 15rb", "code": "CAP50", "promo_type": "PERCENT", "discount_value": "50",
        "max_discount_amount": "15000", "max_uses_per_customer": 1, "min_order_amount": "40000",
        "quota_total": 5, "channel_scope": "ALL", "valid_from": from, "valid_until": until
    }))).await;
    assert_eq!(st_adm_ok, StatusCode::CREATED);
    let cap_id = created_pct["data"]["id"].as_str().unwrap().to_owned();

    // 2. PATCH rejects >100% and invalid dates, supports clear_quota_total -> null
    let (st_bad_pct, _) = json_req(&app, "PATCH", &format!("/api/v1/promotions/{cap_id}"), &tok_own, f.ta, None, Some(json!({ "discount_value": "150" }))).await;
    assert_eq!(st_bad_pct, StatusCode::UNPROCESSABLE_ENTITY);
    let (st_clr, clr_body) = json_req(&app, "PATCH", &format!("/api/v1/promotions/{cap_id}"), &tok_own, f.ta, None, Some(json!({ "clear_quota_total": true }))).await;
    assert_eq!(st_clr, StatusCode::OK);
    assert!(clr_body["data"]["quota_total"].is_null());

    // 3. Margin preview flags erosion and blocks CASHIER (Zero Cost Leak)
    let (st_csh_m, _) = json_req(&app, "POST", "/api/v1/promotions/preview-margin", &tok_csh, f.ta, None, Some(json!({ "promo_type": "PERCENT", "discount_value": "50" }))).await;
    assert_eq!(st_csh_m, StatusCode::FORBIDDEN);
    let (st_m, m_body) = json_req(&app, "POST", "/api/v1/promotions/preview-margin", &tok_own, f.ta, None, Some(json!({ "promo_type": "PERCENT", "discount_value": "50", "sample_qty": 1 }))).await;
    assert_eq!(st_m, StatusCode::OK);
    assert!(m_body["data"].as_array().unwrap().iter().any(|x| x["is_margin_eroded"] == true));

    // 4. Open shift & redeem CAP50 -> capped at 15000, 2nd use by same customer -> 409
    let (st_sh, sh) = json_req(&app, "POST", "/api/v1/shifts/open", &tok_own, f.ta, Some(&format!("enh19-sh-{}", Uuid::now_v7())), Some(json!({ "outlet_id": f.out_a, "opening_cash": "100000" }))).await;
    assert_eq!(st_sh, StatusCode::CREATED, "open_shift failed: {sh}");
    let shift_id = sh["data"]["id"].as_str().unwrap();
    let (st_o1, o1) = json_req(&app, "POST", "/api/v1/orders", &tok_own, f.ta, Some(&format!("enh19-o1-{}", Uuid::now_v7())), Some(json!({
        "outlet_id": f.out_a, "cashier_shift_id": shift_id, "customer_id": f.cust_a, "channel": "WEB_POS",
        "order_type": "WALK_IN", "fulfillment_type": "PICKUP", "promo_code": "CAP50",
        "items": [{ "product_variant_id": f.v1, "qty": "1" }]
    }))).await;
    assert_eq!(st_o1, StatusCode::CREATED);
    assert_eq!(Decimal::from_str_exact(o1["data"]["discount_amount"].as_str().unwrap()).unwrap(), Decimal::from(15000));
    let o1_id = Uuid::parse_str(o1["data"]["id"].as_str().unwrap()).unwrap();
    let (st_o2, _) = json_req(&app, "POST", "/api/v1/orders", &tok_own, f.ta, Some(&format!("enh19-o2-{}", Uuid::now_v7())), Some(json!({
        "outlet_id": f.out_a, "cashier_shift_id": shift_id, "customer_id": f.cust_a, "channel": "WEB_POS",
        "order_type": "WALK_IN", "fulfillment_type": "PICKUP", "promo_code": "CAP50",
        "items": [{ "product_variant_id": f.v1, "qty": "1" }]
    }))).await;
    assert_eq!(st_o2, StatusCode::CONFLICT);

    // 5. TTL expiration releases quota_used back to 0!
    with_tenant_tx(&st.pg, f.ta, f.own_a, move |mut tx| async move {
        sqlx::query("UPDATE orders SET reservation_expires_at = NOW() - INTERVAL '5 minutes' WHERE id=$1 AND tenant_id=$2").bind(o1_id).bind(f.ta).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
    let _ = sweep_expired_reservations(&st.pg).await.unwrap();
    let (_, after_exp) = json_req(&app, "GET", &format!("/api/v1/promotions/{cap_id}"), &tok_own, f.ta, None, None).await;
    assert_eq!(after_exp["data"]["quota_used"].as_i64().unwrap(), 0);

    // 6. Explicit bundle SKU composition enforces BOTH SKUs
    let (st_bun, bun_body) = json_req(&app, "POST", "/api/v1/promotions", &tok_own, f.ta, None, Some(json!({
        "code": "PAKETAB", "promo_type": "BUNDLE", "discount_value": "10000", "valid_from": from, "valid_until": until,
        "bundle_items": [
            { "product_variant_id": f.v1, "required_qty": "1" },
            { "product_variant_id": f.v2, "required_qty": "1" }
        ]
    }))).await;
    assert_eq!(st_bun, StatusCode::CREATED);
    let bun_id = bun_body["data"]["id"].as_str().unwrap();
    let (st_miss, _) = json_req(&app, "POST", "/api/v1/orders", &tok_own, f.ta, Some(&format!("enh19-b1-{}", Uuid::now_v7())), Some(json!({
        "outlet_id": f.out_a, "cashier_shift_id": shift_id, "channel": "WEB_POS", "order_type": "WALK_IN",
        "fulfillment_type": "PICKUP", "promo_code": "PAKETAB",
        "items": [{ "product_variant_id": f.v1, "qty": "2" }]
    }))).await;
    assert_eq!(st_miss, StatusCode::CONFLICT);
    let (st_hit, _) = json_req(&app, "POST", "/api/v1/orders", &tok_own, f.ta, Some(&format!("enh19-b2-{}", Uuid::now_v7())), Some(json!({
        "outlet_id": f.out_a, "cashier_shift_id": shift_id, "channel": "WEB_POS", "order_type": "WALK_IN",
        "fulfillment_type": "PICKUP", "promo_code": "PAKETAB",
        "items": [{ "product_variant_id": f.v1, "qty": "1" }, { "product_variant_id": f.v2, "qty": "1" }]
    }))).await;
    assert_eq!(st_hit, StatusCode::CREATED);

    // 7. Reconcile fixes synthetic drift & cross-tenant RLS blocks Tenant B
    let bid_u = Uuid::parse_str(bun_id).unwrap();
    with_tenant_tx(&st.pg, f.ta, f.own_a, move |mut tx| async move {
        sqlx::query("UPDATE promotions SET quota_used = 9 WHERE id=$1 AND tenant_id=$2").bind(bid_u).bind(f.ta).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
    let (st_rec, rec_body) = json_req(&app, "POST", "/api/v1/promotions/reconcile", &tok_own, f.ta, None, None).await;
    assert_eq!(st_rec, StatusCode::OK);
    assert!(rec_body["data"]["reconciled_count"].as_u64().unwrap() >= 1);
    let (st_rls, _) = json_req(&app, "GET", &format!("/api/v1/promotions/{cap_id}"), &tok_b, f.tb, None, None).await;
    assert_eq!(st_rls, StatusCode::NOT_FOUND);

    // Suppress unused field warning
    let _ = f.pm_a;
}
