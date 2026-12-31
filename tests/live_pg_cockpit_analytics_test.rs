use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use chrono::{Duration, NaiveDate, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::services::cockpit_analytics_types::resolve_cockpit_period;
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

async fn get_json(
    app: &axum::Router,
    uri: &str,
    tok: &str,
    tid: Uuid,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("Authorization", format!("Bearer {tok}"))
        .header("X-Tenant-Id", tid.to_string())
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (
        st,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
    )
}

#[test]
fn unit_period_resolver_granularity_and_sad_paths() {
    let today = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap();
    let p30 = resolve_cockpit_period(today, Some("30d"), None, None).unwrap();
    assert_eq!(p30.days_count, 30);
    assert_eq!(p30.granularity, "DAILY");

    let p3m = resolve_cockpit_period(today, Some("3m"), None, None).unwrap();
    assert_eq!(p3m.days_count, 90);
    assert_eq!(p3m.granularity, "DAILY");

    let p6m = resolve_cockpit_period(today, Some("6m"), None, None).unwrap();
    assert_eq!(p6m.days_count, 180);
    assert_eq!(p6m.granularity, "WEEKLY");

    let p9m = resolve_cockpit_period(today, Some("9m"), None, None).unwrap();
    assert_eq!(p9m.days_count, 270);
    assert_eq!(p9m.granularity, "MONTHLY");

    let p1y = resolve_cockpit_period(today, Some("1y"), None, None).unwrap();
    assert_eq!(p1y.days_count, 365);
    assert_eq!(p1y.granularity, "MONTHLY");

    // Sad paths: reversed range, > 366 days, invalid preset
    assert!(resolve_cockpit_period(
        today,
        Some("custom"),
        Some(today),
        Some(today - Duration::days(1))
    )
    .is_err());
    assert!(resolve_cockpit_period(
        today,
        Some("custom"),
        Some(today - Duration::days(400)),
        Some(today)
    )
    .is_err());
    assert!(resolve_cockpit_period(today, Some("decade"), None, None).is_err());
}

#[tokio::test]
async fn live_cockpit_analytics_rbac_zero_leak_and_rls() {
    let (app, st) = setup_app().await;
    let hex = Uuid::now_v7().simple().to_string();
    let sfx = hex[hex.len() - 8..].to_owned();
    let (own_a, csh_a, hr_a, fin_a, own_b) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (ta, tb, out_a) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (cat, unit, item, prod, var_a, pm_a) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (ord_id, ord_ref_id, ord_po_ready, ord_wi_ready, today) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Utc::now().date_naive(),
    );
    let sfx_c = sfx.clone();

    with_auth_tx(&st.pg, move |mut tx| async move {
        for (u, em) in [
            (own_a, format!("coa-{sfx_c}@t.local")),
            (csh_a, format!("cca-{sfx_c}@t.local")),
            (hr_a, format!("chr-{sfx_c}@t.local")),
            (fin_a, format!("cfin-{sfx_c}@t.local")),
            (own_b, format!("cob-{sfx_c}@t.local")),
        ] {
            sqlx::query("INSERT INTO users (id,email,password_hash,full_name,platform_role) VALUES ($1,$2,'$argon2id$v=19$m=19456,t=2,p=1$t$t','U','USER')")
                .bind(u).bind(em).execute(&mut *tx).await?;
        }
        for (tid, sl, own) in [
            (ta, format!("ca-{sfx_c}"), own_a),
            (tb, format!("cb-{sfx_c}"), own_b),
        ] {
            sqlx::query("INSERT INTO tenants (id,slug,business_name,owner_user_id,status) VALUES ($1,$2,'Bakery Ck',$3,'ACTIVE')")
                .bind(tid).bind(sl).bind(own).execute(&mut *tx).await?;
        }
        for (tid, u, r) in [
            (ta, own_a, "OWNER"),
            (ta, csh_a, "CASHIER"),
            (ta, hr_a, "HR_ADMIN"),
            (ta, fin_a, "FINANCE_ADMIN"),
            (tb, own_b, "OWNER"),
        ] {
            sqlx::query("INSERT INTO tenant_memberships (id,tenant_id,user_id,role,is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(tid).bind(u).bind(r).execute(&mut *tx).await?;
        }
        Ok(((), tx))
    })
    .await
    .expect("auth");

    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query("INSERT INTO outlets (id,tenant_id,code,name,address,city,is_open,qr_token) VALUES ($1,$2,'OC1','Outlet Ck','Jl T','Bandung',TRUE,$3)")
            .bind(out_a).bind(ta).bind(format!("qrck-{sfx}")).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO categories (id,tenant_id,category_scope,name) VALUES ($1,$2,'BOTH','Roti')")
            .bind(cat).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO units (id,tenant_id,code,name,dimension,is_base_unit) VALUES ($1,$2,'pcs','Pcs','COUNT'::unit_dimension,TRUE)")
            .bind(unit).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO inventory_items (id,tenant_id,sku_code,name,item_type,category_id,base_unit_id,reference_unit_cost) VALUES ($1,$2,'CK-FG','Roti Ck','FINISHED_GOOD',$3,$4,20000)")
            .bind(item).bind(ta).bind(cat).bind(unit).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO products (id,tenant_id,category_id,name,slug,is_preorder_enabled,is_ready_stock_enabled,is_published_storefront) VALUES ($1,$2,$3,'Roti Ck','roti-ck',TRUE,TRUE,TRUE)")
            .bind(prod).bind(ta).bind(cat).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO product_variants (id,tenant_id,product_id,sku_code,name,linked_inventory_item_id,selling_price,is_active) VALUES ($1,$2,$3,'CK-01','Reg',$4,50000,TRUE)")
            .bind(var_a).bind(ta).bind(prod).bind(item).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO payment_methods (id,tenant_id,code,name,channel_type,is_offline_allowed,requires_manual_verification,is_active) VALUES ($1,$2,'QRIS','QRIS','STATIC_QRIS'::payment_channel_type,TRUE,FALSE,TRUE)")
            .bind(pm_a).bind(ta).execute(&mut *tx).await?;
        // Completed promo order: line_total 100000, discount 10000, total 90000, direct cogs 40000
        sqlx::query("INSERT INTO orders (id,tenant_id,outlet_id,order_no,channel,order_type,fulfillment_type,status,subtotal_amount,discount_amount,total_amount,paid_amount,total_direct_cogs_snapshot,idempotency_key,completed_at) VALUES ($1,$2,$3,'CK-ORD-1','WEB_POS','WALK_IN','PICKUP','COMPLETED',100000,10000,90000,90000,40000,'ck-idem-1',NOW())")
            .bind(ord_id).bind(ta).bind(out_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO order_items (id,tenant_id,order_id,product_variant_id,sku_snapshot,name_snapshot,qty,po_quota_weight_snapshot,unit_price_snapshot,unit_direct_cogs_snapshot,line_total) VALUES ($1,$2,$3,$4,'CK-01','Reg',2,1,50000,20000,100000)")
            .bind(Uuid::now_v7()).bind(ta).bind(ord_id).bind(var_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO order_payments (id,tenant_id,order_id,payment_method_id,payment_kind,verification_status,amount,idempotency_key,paid_at) VALUES ($1,$2,$3,$4,'FULL','AUTO_VERIFIED',90000,'ck-pay-1',NOW())")
            .bind(Uuid::now_v7()).bind(ta).bind(ord_id).bind(pm_a).execute(&mut *tx).await?;
        // Partial refunded order (50000 total, 20000 refund => net +30000 across ALL cockpit aggregates!)
        sqlx::query("INSERT INTO orders (id,tenant_id,outlet_id,order_no,channel,order_type,fulfillment_type,status,subtotal_amount,discount_amount,total_amount,paid_amount,total_direct_cogs_snapshot,idempotency_key,completed_at) VALUES ($1,$2,$3,'CK-ORD-REF','WEB_POS','WALK_IN','PICKUP','REFUNDED',50000,0,50000,50000,20000,'ck-idem-ref',NOW())")
            .bind(ord_ref_id).bind(ta).bind(out_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO order_items (id,tenant_id,order_id,product_variant_id,sku_snapshot,name_snapshot,qty,po_quota_weight_snapshot,unit_price_snapshot,unit_direct_cogs_snapshot,line_total) VALUES ($1,$2,$3,$4,'CK-01','Reg',1,1,50000,20000,50000)")
            .bind(Uuid::now_v7()).bind(ta).bind(ord_ref_id).bind(var_a).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO order_payments (id,tenant_id,order_id,payment_method_id,payment_kind,verification_status,amount,idempotency_key,paid_at) VALUES ($1,$2,$3,$4,'REFUND','AUTO_VERIFIED',20000,'ck-pay-ref',NOW())")
            .bind(Uuid::now_v7()).bind(ta).bind(ord_ref_id).bind(pm_a).execute(&mut *tx).await?;
        // Both PRE_ORDER and WALK_IN in READY status (verifies order_type filter parity!)
        sqlx::query("INSERT INTO orders (id,tenant_id,outlet_id,order_no,channel,order_type,fulfillment_type,status,subtotal_amount,discount_amount,total_amount,paid_amount,total_direct_cogs_snapshot,idempotency_key) VALUES ($1,$2,$3,'CK-PO-RDY','WEB_POS','PRE_ORDER','PICKUP','READY',60000,0,60000,30000,0,'ck-po-rdy'),($4,$2,$3,'CK-WI-RDY','WEB_POS','WALK_IN','PICKUP','READY',30000,0,30000,0,0,'ck-wi-rdy')")
            .bind(ord_po_ready).bind(ta).bind(out_a).bind(ord_wi_ready).execute(&mut *tx).await?;
        // Personal draw, CapEx, PAYROLL_EXPENSE (15000), & EMPLOYEE_CASH_ADVANCE (5000)
        sqlx::query("INSERT INTO cash_ledger_entries (id,tenant_id,outlet_id,allocation,direction,entry_kind,amount,occurred_at,idempotency_key) VALUES ($1,$2,$3,'PRIBADI','OUT','OWNER_DRAW',250000,NOW(),'ck-cash-1'),($4,$2,$3,'BISNIS','OUT','CAPEX_OUT',5000000,NOW(),'ck-cash-2'),($5,$2,$3,'BISNIS','OUT','PAYROLL_EXPENSE',15000,NOW(),'ck-cash-3'),($6,$2,$3,'BISNIS','OUT','EMPLOYEE_CASH_ADVANCE',5000,NOW(),'ck-cash-4')")
            .bind(Uuid::now_v7()).bind(ta).bind(out_a).bind(Uuid::now_v7()).bind(Uuid::now_v7()).bind(Uuid::now_v7()).execute(&mut *tx).await?;
        Ok(((), tx))
    })
    .await
    .expect("tenant a");

    let tok_own = issue_access_token(&st.config.jwt_secret, own_a, "USER", false, 15).unwrap();
    let tok_csh = issue_access_token(&st.config.jwt_secret, csh_a, "USER", false, 15).unwrap();
    let tok_hr = issue_access_token(&st.config.jwt_secret, hr_a, "USER", false, 15).unwrap();
    let tok_fin = issue_access_token(&st.config.jwt_secret, fin_a, "USER", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, own_b, "USER", false, 15).unwrap();

    // 1. Sad path: > 366d => 422
    let too_long = format!(
        "/api/v1/finance/owner-cockpit?preset=custom&date_from={}&date_to={today}",
        today - Duration::days(370)
    );
    let (st_long, _) = get_json(&app, &too_long, &tok_own, ta).await;
    assert_eq!(st_long, StatusCode::UNPROCESSABLE_ENTITY);

    // 2. Period parity vs /finance/pnl, refund deduction across outlets/channel/top_skus, & payroll_expense
    let (st_ok, body) = get_json(
        &app,
        "/api/v1/finance/owner-cockpit?preset=30d&refresh=true",
        &tok_own,
        ta,
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "body: {body}");
    assert_eq!(body["data"]["period"]["granularity"], "DAILY");
    assert_eq!(body["data"]["timezone"], "Asia/Jakarta");
    // Net rev = 90000 + (50000 - 20000) = 120000, COGS = 60000, GP = 60000, Payroll = 15000 => Net = 45000
    assert_eq!(body["data"]["period_pnl"]["net_revenue"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(120_000));
    assert_eq!(body["data"]["period_pnl"]["payroll_expense"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(15_000));
    assert_eq!(body["data"]["period_pnl"]["business_operational_expense"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::ZERO);
    assert_eq!(body["data"]["period_pnl"]["net_business_profit"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(45_000));
    assert_eq!(body["data"]["outlets"][0]["period_revenue"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(120_000));
    assert_eq!(body["data"]["channel_mix"][0]["revenue"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(120_000));
    let sku0 = &body["data"]["top_skus"][0];
    assert_eq!(sku0["product_name"], "Roti Ck");
    assert_eq!(sku0["net_revenue"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(120_000));
    assert_eq!(sku0["gross_profit"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(60_000));
    let (st_pnl, body_pnl) = get_json(
        &app,
        &format!(
            "/api/v1/finance/pnl?date_from={}&date_to={}",
            body["data"]["period"]["date_from"].as_str().unwrap(),
            body["data"]["period"]["date_to"].as_str().unwrap()
        ),
        &tok_own,
        ta,
    )
    .await;
    assert_eq!(st_pnl, StatusCode::OK);
    assert_eq!(body["data"]["period_pnl"]["net_revenue"], body_pnl["data"]["net_revenue"]);
    assert_eq!(body["data"]["period_pnl"]["payroll_expense"], body_pnl["data"]["payroll_expense"]);
    let cash_segs = body["data"]["cash_out_breakdown"].as_array().unwrap();
    assert!(cash_segs.iter().any(|s| s["segment_key"] == "CAPEX_OUT"));
    assert!(cash_segs.iter().any(|s| s["segment_key"] == "OWNER_DRAW"));
    assert!(cash_segs.iter().any(|s| s["segment_key"] == "PAYROLL_EXPENSE"));
    assert!(cash_segs.iter().any(|s| s["segment_key"] == "EMPLOYEE_CASH_ADVANCE"));
    assert!(body["data"]["enterprise_pulse"]["product_studio"].is_object());
    assert!(body["data"]["cashflow_forecast_30d"].is_object());

    // 3. Cross-filter channel (incl. CUSTOMER_APP), P&L parity under channel filter, & PRE_ORDER drilldown
    let (st_app, body_app) = get_json(
        &app,
        "/api/v1/finance/owner-cockpit?preset=30d&channel=CUSTOMER_APP",
        &tok_own,
        ta,
    )
    .await;
    assert_eq!(st_app, StatusCode::OK, "CUSTOMER_APP should be valid: {body_app}");
    assert_eq!(body_app["data"]["period_pnl"]["net_revenue"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::ZERO);

    let (st_ch, body_ch) = get_json(
        &app,
        "/api/v1/finance/owner-cockpit?preset=30d&channel=STOREFRONT_WEB",
        &tok_own,
        ta,
    )
    .await;
    assert_eq!(st_ch, StatusCode::OK);
    assert_eq!(body_ch["data"]["top_skus"].as_array().unwrap().len(), 0);
    assert_eq!(body_ch["data"]["period_pnl"]["net_revenue"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::ZERO);

    let (st_dd_po, body_dd_po) = get_json(
        &app,
        "/api/v1/finance/owner-cockpit/drilldown?mode=orders&preset=30d&order_type=PRE_ORDER&order_status=READY",
        &tok_own,
        ta,
    )
    .await;
    assert_eq!(st_dd_po, StatusCode::OK);
    assert_eq!(body_dd_po["data"]["orders"].as_array().unwrap().len(), 1);
    assert_eq!(body_dd_po["data"]["orders"][0]["order_no"], "CK-PO-RDY");

    let (st_dd, body_dd) = get_json(
        &app,
        "/api/v1/finance/owner-cockpit/drilldown?mode=cash_ledger&preset=30d&entry_kind=EMPLOYEE_CASH_ADVANCE",
        &tok_own,
        ta,
    )
    .await;
    assert_eq!(st_dd, StatusCode::OK, "dd: {body_dd}");
    assert_eq!(body_dd["data"]["cash_entries"].as_array().unwrap().len(), 1);

    let (st_dd_p, body_dd_p) = get_json(
        &app,
        &format!("/api/v1/finance/owner-cockpit/drilldown?mode=payments&preset=30d&payment_method_id={pm_a}"),
        &tok_own,
        ta,
    )
    .await;
    assert_eq!(st_dd_p, StatusCode::OK);
    assert_eq!(body_dd_p["data"]["payments"].as_array().unwrap().len(), 2);

    // 4. RBAC + zero leak on operational-pulse (incl. HR_ADMIN & FINANCE_ADMIN)
    for tok in [&tok_csh, &tok_hr, &tok_fin] {
        let (st_403, _) = get_json(&app, "/api/v1/finance/owner-cockpit", tok, ta).await;
        assert_eq!(st_403, StatusCode::FORBIDDEN);
        let (st_d403, _) = get_json(&app, "/api/v1/finance/owner-cockpit/drilldown", tok, ta).await;
        assert_eq!(st_d403, StatusCode::FORBIDDEN);
        let (st_p, body_p) = get_json(&app, "/api/v1/workspace/operational-pulse", tok, ta).await;
        assert_eq!(st_p, StatusCode::OK, "pulse: {body_p}");
        let p_str = body_p.to_string();
        assert!(!p_str.contains("OWNER_DRAW") && !p_str.contains("PRIBADI") && !p_str.contains("MARGIN_EROSION") && !p_str.contains("direct_cogs"));
    }

    // 5. Cross-tenant isolation
    let (st_b, body_b) = get_json(&app, "/api/v1/finance/owner-cockpit?preset=30d", &tok_b, tb).await;
    assert_eq!(st_b, StatusCode::OK);
    let rev_b: Decimal = body_b["data"]["period_pnl"]["net_revenue"].as_str().unwrap().parse().unwrap();
    assert_eq!(rev_b, Decimal::ZERO);
    assert_eq!(body_b["data"]["top_skus"].as_array().unwrap().len(), 0);
}
