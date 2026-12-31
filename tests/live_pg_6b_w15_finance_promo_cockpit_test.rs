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
        s3_public_endpoint: "http://localhost:9010".to_owned(),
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
    tok: Option<&str>,
    tid: Option<Uuid>,
    idem: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = tok {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    if let Some(id) = tid {
        b = b.header("X-Tenant-Id", id.to_string());
    }
    if let Some(k) = idem {
        b = b.header("Idempotency-Key", k);
    }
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
    (
        st,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
    )
}

struct Fix {
    ta: Uuid,
    slug_a: String,
    tb: Uuid,
    own_a: Uuid,
    csh_a: Uuid,
    own_b: Uuid,
    out_a: Uuid,
    var_a: Uuid,
    pm_a: Uuid,
}

async fn seed_fix(st: &AppState) -> Fix {
    let hex = Uuid::now_v7().simple().to_string();
    let sfx = hex[hex.len() - 8..].to_owned();
    let (own_a, csh_a, own_b) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (ta, tb, out_a) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (wh, loc, cat, unit) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (item, prod, var_a, pm_a) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let slug_a = format!("t6b-{sfx}");
    let slug_b = format!("t6b-b-{sfx}");
    let s1 = slug_a.clone();
    let sfx_c = sfx.clone();

    with_auth_tx(&st.pg, move |mut tx| async move {
        for (u, em) in [
            (own_a, format!("oa-{sfx_c}@t.local")),
            (csh_a, format!("ca-{sfx_c}@t.local")),
            (own_b, format!("ob-{sfx_c}@t.local")),
        ] {
            sqlx::query("INSERT INTO users (id,email,password_hash,full_name,platform_role) VALUES ($1,$2,'$argon2id$v=19$m=19456,t=2,p=1$t$t','U','USER')")
                .bind(u).bind(em).execute(&mut *tx).await?;
        }
        for (tid, sl, own) in [(ta, &s1, own_a), (tb, &slug_b, own_b)] {
            sqlx::query("INSERT INTO tenants (id,slug,business_name,owner_user_id,status) VALUES ($1,$2,'Bakery 6B',$3,'ACTIVE')")
                .bind(tid).bind(sl).bind(own).execute(&mut *tx).await?;
        }
        for (tid, u, r) in [(ta, own_a, "OWNER"), (ta, csh_a, "CASHIER"), (tb, own_b, "OWNER")] {
            sqlx::query("INSERT INTO tenant_memberships (id,tenant_id,user_id,role,is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(tid).bind(u).bind(r).execute(&mut *tx).await?;
        }
        Ok(((), tx))
    })
    .await
    .expect("auth");

    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query("INSERT INTO outlets (id,tenant_id,code,name,address,city,is_open,qr_token) VALUES ($1,$2,'O6B','Outlet 6B','Jl T','Bandung',TRUE,$3)")
            .bind(out_a).bind(ta).bind(format!("qr6b-{sfx}")).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO warehouses (id,tenant_id,outlet_id,code,name) VALUES ($1,$2,$3,'W6B','Gudang')")
            .bind(wh).bind(ta).bind(out_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO storage_locations (id,tenant_id,warehouse_id,code,name,temperature_zone) VALUES ($1,$2,$3,'L6B','Rak','AMBIENT')")
            .bind(loc).bind(ta).bind(wh).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO categories (id,tenant_id,category_scope,name) VALUES ($1,$2,'BOTH','Cake')")
            .bind(cat).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO units (id,tenant_id,code,name,dimension,is_base_unit) VALUES ($1,$2,'pcs','Pcs','COUNT'::unit_dimension,TRUE)")
            .bind(unit).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO inventory_items (id,tenant_id,sku_code,name,item_type,category_id,base_unit_id,reference_unit_cost) VALUES ($1,$2,'FG6B','Cake 6B','FINISHED_GOOD',$3,$4,30000)")
            .bind(item).bind(ta).bind(cat).bind(unit).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO inventory_lots (id,tenant_id,outlet_id,storage_location_id,inventory_item_id,source_type,lot_code,expiry_date,qty_initial,qty_remaining,actual_unit_cost,initial_total_value,remaining_value) VALUES ($1,$2,$3,$4,$5,'PRODUCTION','LOT6B',CURRENT_DATE+10,50,50,30000,1500000,1500000)")
            .bind(Uuid::now_v7()).bind(ta).bind(out_a).bind(loc).bind(item).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO products (id,tenant_id,category_id,name,slug,is_preorder_enabled,is_ready_stock_enabled,is_published_storefront) VALUES ($1,$2,$3,'Cake 6B','cake-6b',TRUE,TRUE,TRUE)")
            .bind(prod).bind(ta).bind(cat).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO product_variants (id,tenant_id,product_id,sku_code,name,linked_inventory_item_id,selling_price,is_active) VALUES ($1,$2,$3,'SKU6B','Reg',$4,50000,TRUE)")
            .bind(var_a).bind(ta).bind(prod).bind(item).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO payment_methods (id,tenant_id,code,name,channel_type,is_offline_allowed,requires_manual_verification,is_active) VALUES ($1,$2,'CASH','Tunai','CASH'::payment_channel_type,TRUE,FALSE,TRUE)")
            .bind(pm_a).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO cashier_shifts (id,tenant_id,outlet_id,cashier_user_id,opened_at,opening_cash,status) VALUES ($1,$2,$3,$4,NOW(),100000,'OPEN'::cashier_shift_status)")
            .bind(Uuid::now_v7()).bind(ta).bind(out_a).bind(own_a).execute(&mut *tx).await?;
        Ok(((), tx))
    })
    .await
    .expect("tenant");

    Fix {
        ta,
        slug_a,
        tb,
        own_a,
        csh_a,
        own_b,
        out_a,
        var_a,
        pm_a,
    }
}

#[tokio::test]
async fn t_6b_01_capex_roi_pnl_exclusion_and_rls() {
    let (app, st) = setup_app().await;
    let fx = seed_fix(&st).await;
    let tok_a = issue_access_token(&st.config.jwt_secret, fx.own_a, "USER", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, fx.own_b, "USER", false, 15).unwrap();
    let today = Utc::now().date_naive();

    let (st_c, body_c) = json_req(
        &app,
        "POST",
        "/api/v1/finance/capex",
        Some(&tok_a),
        Some(fx.ta),
        Some("idem-capex-6b-1"),
        Some(json!({
            "outlet_id": fx.out_a,
            "name": "Oven Deck 6B",
            "purchase_date": today.to_string(),
            "acquisition_cost": "10000000",
            "target_payback_months": 12
        })),
    )
    .await;
    assert_eq!(st_c, StatusCode::CREATED, "capex: {body_c}");
    let cid = body_c["data"]["id"].as_str().unwrap().to_owned();

    let (st_pnl, body_pnl) = json_req(
        &app,
        "GET",
        &format!("/api/v1/finance/pnl?date_from={today}&date_to={today}"),
        Some(&tok_a),
        Some(fx.ta),
        None,
        None,
    )
    .await;
    assert_eq!(st_pnl, StatusCode::OK);
    let opex: Decimal = body_pnl["data"]["business_operational_expense"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(opex, Decimal::ZERO, "CAPEX_OUT must be excluded from P&L");

    let (st_b, body_b) = json_req(
        &app,
        "GET",
        "/api/v1/finance/capex",
        Some(&tok_b),
        Some(fx.tb),
        None,
        None,
    )
    .await;
    assert_eq!(st_b, StatusCode::OK);
    assert_eq!(body_b["data"].as_array().unwrap().len(), 0);

    let (st_d, _) = json_req(
        &app,
        "DELETE",
        &format!("/api/v1/finance/capex/{cid}"),
        Some(&tok_a),
        Some(fx.ta),
        None,
        None,
    )
    .await;
    assert_eq!(st_d, StatusCode::OK);
}

#[tokio::test]
async fn t_6b_02_tax_service_promo_pos_storefront_and_cockpit_rbac() {
    let (app, st) = setup_app().await;
    let fx = seed_fix(&st).await;
    let tok_own = issue_access_token(&st.config.jwt_secret, fx.own_a, "USER", false, 15).unwrap();
    let tok_csh = issue_access_token(&st.config.jwt_secret, fx.csh_a, "USER", false, 15).unwrap();

    let (st_prof, _) = json_req(
        &app,
        "PATCH",
        "/api/v1/tenant/profile",
        Some(&tok_own),
        Some(fx.ta),
        None,
        Some(json!({ "tax_enabled": true, "tax_rate_pct": "10", "service_charge_pct": "5" })),
    )
    .await;
    assert_eq!(st_prof, StatusCode::OK);

    let vf = (Utc::now() - Duration::hours(1)).to_rfc3339();
    let vu = (Utc::now() + Duration::days(10)).to_rfc3339();
    for (code, ptype, val, quota) in [
        ("SAVE10", "PERCENT", "10", 1),
        ("DUO12K", "BUNDLE", "12000", 5),
    ] {
        let (s, _) = json_req(
            &app,
            "POST",
            "/api/v1/promotions",
            Some(&tok_own),
            Some(fx.ta),
            None,
            Some(json!({
                "code": code, "promo_type": ptype, "discount_value": val,
                "min_order_amount": "50000", "quota_total": quota, "valid_from": vf, "valid_until": vu
            })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
    }

    let (st_bad_bundle, _) = json_req(
        &app,
        "POST",
        "/api/v1/orders",
        Some(&tok_own),
        Some(fx.ta),
        Some("idem-ord-bundle-bad"),
        Some(json!({
            "outlet_id": fx.out_a, "channel": "WEB_POS", "order_type": "WALK_IN",
            "fulfillment_type": "PICKUP", "promo_code": "DUO12K",
            "items": [{ "product_variant_id": fx.var_a, "qty": "1" }]
        })),
    )
    .await;
    assert_eq!(st_bad_bundle, StatusCode::CONFLICT);

    let (st_ord, body_ord) = json_req(
        &app,
        "POST",
        "/api/v1/orders",
        Some(&tok_own),
        Some(fx.ta),
        Some("idem-ord-promo-1"),
        Some(json!({
            "outlet_id": fx.out_a, "channel": "WEB_POS", "order_type": "WALK_IN",
            "fulfillment_type": "PICKUP", "promo_code": "SAVE10",
            "items": [{ "product_variant_id": fx.var_a, "qty": "2" }]
        })),
    )
    .await;
    assert_eq!(st_ord, StatusCode::CREATED, "ord: {body_ord}");
    assert_eq!(body_ord["data"]["discount_amount"], "10000.0000");
    assert_eq!(body_ord["data"]["service_charge_amount"], "4500.0000");
    assert_eq!(body_ord["data"]["tax_amount"], "9450.0000");
    assert_eq!(body_ord["data"]["total_amount"], "103950.0000");
    let oid = body_ord["data"]["id"].as_str().unwrap();

    let (st_pay, _) = json_req(
        &app,
        "POST",
        &format!("/api/v1/orders/{oid}/payments"),
        Some(&tok_own),
        Some(fx.ta),
        Some("idem-pay-promo-1"),
        Some(json!({ "payment_method_id": fx.pm_a, "payment_kind": "FULL", "amount": "103950" })),
    )
    .await;
    assert_eq!(st_pay, StatusCode::CREATED);

    // Handover ready-stock WALK_IN order (`READY -> COMPLETED`) before asserting Owner Cockpit revenue.
    let (st_cmp, _) = json_req(
        &app,
        "PATCH",
        &format!("/api/v1/orders/{oid}/status"),
        Some(&tok_own),
        Some(fx.ta),
        None,
        Some(json!({ "target_status": "COMPLETED" })),
    )
    .await;
    assert_eq!(st_cmp, StatusCode::OK);

    // Exhausted quota SAVE10 => 409 on public checkout
    let (st_exh, body_exh) = json_req(
        &app,
        "POST",
        &format!("/api/v1/public/tenants/{}/orders", fx.slug_a),
        None,
        None,
        Some("idem-pub-promo-exh"),
        Some(json!({
            "outlet_id": fx.out_a, "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
            "customer_name": "Guest", "customer_phone": "08123456789", "promo_code": "SAVE10",
            "items": [{ "product_variant_id": fx.var_a, "qty": "2" }]
        })),
    )
    .await;
    assert_eq!(st_exh, StatusCode::CONFLICT, "exh: {body_exh}");

    let (st_pl, body_pl) = json_req(
        &app,
        "GET",
        &format!("/api/v1/public/tenants/{}/promotions", fx.slug_a),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st_pl, StatusCode::OK);
    assert_eq!(body_pl["data"].as_array().unwrap().len(), 1);
    assert_eq!(body_pl["data"][0]["code"], "DUO12K");

    let (st_po, body_po) = json_req(
        &app,
        "POST",
        &format!("/api/v1/public/tenants/{}/orders", fx.slug_a),
        None,
        None,
        Some("idem-pub-bundle-ok"),
        Some(json!({
            "outlet_id": fx.out_a, "order_type": "WALK_IN", "fulfillment_type": "PICKUP",
            "customer_name": "Budi", "customer_phone": "08120000111", "promo_code": "DUO12K",
            "items": [{ "product_variant_id": fx.var_a, "qty": "2" }]
        })),
    )
    .await;
    assert_eq!(st_po, StatusCode::CREATED, "pub ord: {body_po}");
    assert_eq!(body_po["data"]["discount_amount"], "12000.0000");

    let (st_csh, _) = json_req(
        &app,
        "GET",
        "/api/v1/finance/owner-cockpit",
        Some(&tok_csh),
        Some(fx.ta),
        None,
        None,
    )
    .await;
    assert_eq!(st_csh, StatusCode::FORBIDDEN);

    let (st_own, body_own) = json_req(
        &app,
        "GET",
        "/api/v1/finance/owner-cockpit",
        Some(&tok_own),
        Some(fx.ta),
        None,
        None,
    )
    .await;
    assert_eq!(st_own, StatusCode::OK, "cockpit: {body_own}");
    let rev: Decimal = body_own["data"]["today_revenue"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(rev >= Decimal::from(103_950));
    assert!(!body_own["data"]["top_skus"].as_array().unwrap().is_empty());
}
