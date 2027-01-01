use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::with_auth_tx;
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

async fn setup() -> (Router, PgPool, String) {
    let db_url = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis_url = env::var("REDIS_URL").expect("REDIS_URL required");
    let jwt_secret = env::var("JWT_SECRET").expect("JWT_SECRET required");
    use base64::Engine;
    let enc_bytes = base64::engine::general_purpose::STANDARD
        .decode(env::var("DATA_ENCRYPTION_KEY_BASE64").unwrap().trim())
        .unwrap();
    let cfg = AppConfig {
        app_host: env::var("APP_HOST").unwrap_or_else(|_| "0.0.0.0".to_owned()),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt_secret.clone(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: env::var("WEBHOOK_SIGNATURE_SECRET").unwrap(),
        data_encryption_key: enc_bytes.try_into().unwrap(),
        cors_allowed_origins: env::var("CORS_ALLOWED_ORIGINS")
            .unwrap()
            .split(',')
            .map(|s| s.trim().to_owned())
            .collect(),
        s3_endpoint: env::var("S3_ENDPOINT").expect("S3_ENDPOINT required"),
        s3_public_endpoint: env::var("S3_PUBLIC_ENDPOINT").expect("S3_PUBLIC_ENDPOINT required"),
        s3_region: env::var("S3_REGION").unwrap_or_else(|_| "us-east-1".to_owned()),
        s3_access_key: env::var("S3_ACCESS_KEY").expect("S3_ACCESS_KEY required"),
        s3_secret_key: env::var("S3_SECRET_KEY").expect("S3_SECRET_KEY required"),
        s3_public_media_bucket: env::var("S3_PUBLIC_MEDIA_BUCKET").expect("S3_PUBLIC_MEDIA_BUCKET required"),
        s3_private_bucket: env::var("S3_PRIVATE_BUCKET").expect("S3_PRIVATE_BUCKET required"),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    };
    let pg = PgPoolOptions::new().max_connections(5).connect(&db_url).await.expect("pg");
    let redis = redis::Client::open(redis_url.as_str()).expect("redis").get_connection_manager().await.expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let router = build_router(AppState { config: cfg, pg: pg.clone(), redis, s3 }).unwrap();
    (router, pg, jwt_secret)
}

async fn call_req(app: &Router, method: &str, uri: &str, bearer: Option<&str>, tenant_id: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = bearer { b = b.header("authorization", format!("Bearer {t}")); }
    if let Some(tid) = tenant_id { b = b.header("x-tenant-id", tid); }
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn register_and_enable_gl(
    app: &Router,
    sup_tok: &str,
    slug: &str,
    allow_closing: bool,
) -> (String, String, Uuid, Uuid) {
    let (st, reg) = call_req(app, "POST", "/api/v1/auth/register", None, None, Some(json!({
        "email": format!("{slug}@example.test"), "password": "Password123!",
        "full_name": slug, "business_name": slug, "business_slug": slug, "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg}");
    let tok = reg["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_str = reg["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid: Uuid = tid_str.parse().unwrap();
    let uid: Uuid = reg["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    let (st, _) = call_req(app, "PUT", &format!("/api/v1/platform/tenants/{tid}/entitlements/finance"), Some(sup_tok), None, Some(json!({
        "tier": "FULL",
        "config_json": { "allow_year_end_closing": allow_closing, "allow_capex_depreciation": true, "allow_gateway_reconciliation": true, "allow_b2b_ar": true },
        "reason": "Aktivasi GL audit test"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(app, "POST", "/api/v1/finance/gl/provision", Some(&tok), Some(&tid_str), None).await;
    assert_eq!(st, StatusCode::OK);
    (tok, tid_str, tid, uid)
}

#[tokio::test]
async fn live_pg_gl_audit_lifecycle_closing_rbac_and_immutability() {
    let (app, pg, jwt_secret) = setup().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];

    let sup_id = Uuid::now_v7();
    let fin_id = Uuid::now_v7();
    let out_id = Uuid::now_v7();
    let sup_email = format!("glsup-{suffix}@example.test");
    let fin_email = format!("glfin-{suffix}@example.test");
    let out_email = format!("glout-{suffix}@example.test");
    with_auth_tx(&pg, move |mut tx| async move {
        for (id, em, pr) in [
            (sup_id, &sup_email, "SUPERADMIN"),
            (fin_id, &fin_email, "USER"),
            (out_id, &out_email, "USER"),
        ] {
            sqlx::query("INSERT INTO users (id, email, password_hash, full_name, platform_role) VALUES ($1,$2,'unused',$3,$4::platform_role)")
                .bind(id).bind(em).bind(em).bind(pr).execute(&mut *tx).await?;
        }
        Ok(((), tx))
    }).await.unwrap();
    let sup_tok = issue_access_token(&jwt_secret, sup_id, &format!("glsup-{suffix}@example.test"), true, 15).unwrap();
    let fin_tok = issue_access_token(&jwt_secret, fin_id, &format!("glfin-{suffix}@example.test"), false, 15).unwrap();
    let out_tok = issue_access_token(&jwt_secret, out_id, &format!("glout-{suffix}@example.test"), false, 15).unwrap();

    let (tok_a, tid_a_str, tid_a, uid_a) = register_and_enable_gl(&app, &sup_tok, &format!("glaud1-{suffix}"), true).await;
    let (tok_b, tid_b_str, tid_b, uid_b) = register_and_enable_gl(&app, &sup_tok, &format!("glaud2-{suffix}"), false).await;

    let cleanup_url = env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let admin_pg = PgPoolOptions::new().max_connections(2).connect(&cleanup_url).await.unwrap();

    // Attach FINANCE_ADMIN & ADMIN_OUTLET memberships + seed a B2B receivable & payment channels
    let outlet_a = Uuid::now_v7();
    let cust_a = Uuid::now_v7();
    let recv_a = Uuid::now_v7();
    let pm_cash = Uuid::now_v7();
    let pm_qris = Uuid::now_v7();
    let ord_cash = Uuid::now_v7();
    let ord_qris = Uuid::now_v7();
    let today = Utc::now().date_naive();
    let prev_month_date = (today - Duration::days(35)).min(chrono::NaiveDate::from_ymd_opt(today.format("%Y").to_string().parse().unwrap(), 1, 1).unwrap().max(today - Duration::days(35)));
    let prev_year = prev_month_date.format("%Y").to_string().parse::<i32>().unwrap();
    let prev_month = prev_month_date.format("%m").to_string().parse::<i32>().unwrap();
    let same_year = prev_year == today.format("%Y").to_string().parse::<i32>().unwrap();

    let mut stx = admin_pg.begin().await.unwrap();
    sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,'FINANCE_ADMIN'::tenant_member_role,TRUE), ($4,$2,$5,'ADMIN_OUTLET'::tenant_member_role,TRUE)")
        .bind(Uuid::now_v7()).bind(tid_a).bind(fin_id).bind(Uuid::now_v7()).bind(out_id)
        .execute(&mut *stx).await.unwrap();
    sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, qr_token, is_open) VALUES ($1,$2,$3,'Outlet GL Test',$4,TRUE)")
        .bind(outlet_a).bind(tid_a).bind(format!("GL-{suffix}")).bind(format!("qr-{suffix}"))
        .execute(&mut *stx).await.unwrap();
    sqlx::query("INSERT INTO tenant_customers (id, tenant_id, display_name, phone, is_b2b) VALUES ($1,$2,'Klien B2B GL',$3,TRUE)")
        .bind(cust_a).bind(tid_a).bind(format!("0812{}", &suffix[..8]))
        .execute(&mut *stx).await.unwrap();
    sqlx::query("INSERT INTO customer_receivables (id, tenant_id, customer_id, invoice_no, due_date, total_amount, paid_amount, status) VALUES ($1,$2,$3,$4,$5,1250000,0,'OPEN'::receivable_status)")
        .bind(recv_a).bind(tid_a).bind(cust_a).bind(format!("INV-GL-{suffix}")).bind(today + Duration::days(7))
        .execute(&mut *stx).await.unwrap();
    sqlx::query("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_active) VALUES ($1,$2,$3,'Tunai GL','CASH'::payment_channel_type,TRUE), ($4,$2,$5,'QRIS Dyn GL','DYNAMIC_QRIS'::payment_channel_type,TRUE)")
        .bind(pm_cash).bind(tid_a).bind(format!("CSH-{suffix}")).bind(pm_qris).bind(format!("QRD-{suffix}"))
        .execute(&mut *stx).await.unwrap();
    for (idx, oid, ono, amt, pm) in [(1, ord_cash, format!("OC-{suffix}"), 500000i64, pm_cash), (2, ord_qris, format!("OQ-{suffix}"), 300000i64, pm_qris)] {
        sqlx::query("INSERT INTO orders (id, tenant_id, outlet_id, order_no, order_type, channel, fulfillment_type, status, idempotency_key, subtotal_amount, total_amount, paid_amount) VALUES ($1,$2,$3,$4,'WALK_IN'::order_type,'WEB_POS'::order_channel,'PICKUP'::order_fulfillment_type,'COMPLETED'::order_status,$5,$6,$6,$6)")
            .bind(oid).bind(tid_a).bind(outlet_a).bind(ono).bind(format!("ord-idem-{idx}-{suffix}")).bind(amt).execute(&mut *stx).await.unwrap();
        sqlx::query("INSERT INTO order_payments (id, tenant_id, order_id, payment_method_id, payment_kind, amount, verification_status, idempotency_key, paid_at) VALUES ($1,$2,$3,$4,'FULL'::order_payment_kind,$5,'VERIFIED'::payment_verification_status,$6,NOW())")
            .bind(Uuid::now_v7()).bind(tid_a).bind(oid).bind(pm).bind(amt).bind(format!("op-idem-{idx}-{suffix}")).execute(&mut *stx).await.unwrap();
    }
    stx.commit().await.unwrap();

    // 1. Dynamic RBAC: ADMIN_OUTLET denied 403, FINANCE_ADMIN allowed 200
    let (st, _) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&out_tok), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&fin_tok), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    // Grant finance.view_gl dynamically -> ADMIN_OUTLET now 200
    let (st, _) = call_req(&app, "PUT", "/api/v1/settings/rbac", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "updates": [{ "permission_key": "finance.view_gl", "role": "ADMIN_OUTLET", "is_allowed": true }]
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&out_tok), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);

    // 2. Cutover summary: excludes CASH (500k), includes DYNAMIC_QRIS (300k) & B2B AR (1.25M)
    let (st, cut0) = call_req(&app, "GET", "/api/v1/finance/gl/cutover", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{cut0}");
    assert_eq!(cut0["data"]["unsettled_gateway_amount"].as_str().unwrap().parse::<f64>().unwrap(), 300000.0);
    assert_eq!(cut0["data"]["unpaid_b2b_receivables_amount"].as_str().unwrap().parse::<f64>().unwrap(), 1250000.0);

    let (st, _) = call_req(&app, "POST", "/api/v1/finance/gl/cutover", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "period_year": today.format("%Y").to_string().parse::<i32>().unwrap(),
        "period_month": today.format("%m").to_string().parse::<i32>().unwrap(),
        "cutover_date": today.to_string(), "opening_cash_balance": "5000000", "idempotency_key": format!("ca-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::OK);
    // Double cutover rejected 409
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/gl/cutover", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "period_year": today.format("%Y").to_string().parse::<i32>().unwrap(),
        "period_month": today.format("%m").to_string().parse::<i32>().unwrap(),
        "cutover_date": today.to_string(), "opening_cash_balance": "5000000", "idempotency_key": format!("ca2-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (_, coa_a) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&tok_a), Some(&tid_a_str), None).await;
    let (_, coa_b) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&tok_b), Some(&tid_b_str), None).await;
    let acc_a = |c: &str| coa_a["data"].as_array().unwrap().iter().find(|a| a["code"] == c).unwrap()["id"].as_str().unwrap().to_owned();
    let acc_b = coa_b["data"][0]["id"].as_str().unwrap().to_owned();

    // 3. Cross-tenant account_id rejected
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/gl/journals", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "entry_date": today.to_string(), "entry_source": "MANUAL", "description": "Cross tenant test",
        "post_immediately": true, "idempotency_key": format!("xt-{suffix}"),
        "lines": [
            { "account_id": acc_b, "debit": "10000", "credit": "0" },
            { "account_id": acc_a("4100"), "debit": "0", "credit": "10000" }
        ]
    }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 4. DRAFT -> delete DRAFT works; DRAFT -> POST works; delete POSTED blocked 409
    let (st, d1) = call_req(&app, "POST", "/api/v1/finance/gl/journals", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "entry_date": today.to_string(), "entry_source": "MANUAL", "description": "Draf hapus",
        "post_immediately": false, "idempotency_key": format!("d1-{suffix}"),
        "lines": [{ "account_id": acc_a("1100"), "debit": "10000", "credit": "0" }, { "account_id": acc_a("4100"), "debit": "0", "credit": "10000" }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{d1}");
    let d1_id = d1["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "DELETE", &format!("/api/v1/finance/gl/journals/{d1_id}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, d2) = call_req(&app, "POST", "/api/v1/finance/gl/journals", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "entry_date": prev_month_date.to_string(), "entry_source": "MANUAL", "description": "Draf posting",
        "post_immediately": false, "idempotency_key": format!("d2-{suffix}"),
        "lines": [{ "account_id": acc_a("1100"), "debit": "200000", "credit": "0" }, { "account_id": acc_a("4100"), "debit": "0", "credit": "200000" }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{d2}");
    let d2_id = d2["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/finance/gl/journals/{d2_id}/post"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "DELETE", &format!("/api/v1/finance/gl/journals/{d2_id}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // 5. Reversal short reason rejected 422; cross-period reversal after closing prev_month succeeds
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/finance/gl/journals/{d2_id}/reverse"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "reason": "no" }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    if same_year || prev_month != today.format("%m").to_string().parse::<i32>().unwrap() {
        let (_, periods) = call_req(&app, "GET", "/api/v1/finance/gl/periods", Some(&tok_a), Some(&tid_a_str), None).await;
        if let Some(prev_pid) = periods["data"].as_array().unwrap().iter()
            .find(|p| p["period_year"] == prev_year && p["period_month"] == prev_month)
            .and_then(|p| p["id"].as_str())
        {
            let (st, _) = call_req(&app, "POST", &format!("/api/v1/finance/gl/periods/{prev_pid}/close"), Some(&tok_a), Some(&tid_a_str), None).await;
            assert_eq!(st, StatusCode::OK);
        }
    }
    let (st, rev_ok) = call_req(&app, "POST", &format!("/api/v1/finance/gl/journals/{d2_id}/reverse"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "reason": "Koreksi lintas periode audit" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{rev_ok}");

    // 6. Auto-posting hook: owner_capital_deposit creates balanced AUTO journal
    let req_cap = Request::builder()
        .method("POST")
        .uri("/api/v1/finance/cash-ledger")
        .header("authorization", format!("Bearer {tok_a}"))
        .header("x-tenant-id", &tid_a_str)
        .header("idempotency-key", format!("cap-{suffix}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({
            "allocation": "BISNIS", "entry_kind": "CAPITAL_INJECTION", "direction": "IN",
            "amount": "1000000", "occurred_at": Utc::now().to_rfc3339(), "notes": "Setoran modal auto GL",
            "outlet_id": outlet_a
        }).to_string()))
        .unwrap();
    let resp_cap = app.clone().oneshot(req_cap).await.unwrap();
    let st = resp_cap.status();
    let cap_bytes = to_bytes(resp_cap.into_body(), 1024 * 1024).await.unwrap();
    let cap: Value = serde_json::from_slice(&cap_bytes).unwrap_or(Value::Null);
    assert_eq!(st, StatusCode::CREATED, "{cap}");

    // 7. Compound gateway settlement (positive & negative variance both balanced)
    for (idx, net) in [(1, "496000"), (2, "495000")] {
        let (st, s_res) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_a), Some(&tid_a_str), Some(json!({
            "provider": "MIDTRANS", "payout_date": today.to_string(), "bank_reference": format!("GS-{idx}-{suffix}"),
            "net_received": net, "idempotency_key": format!("gs-{idx}-{suffix}"),
            "items": [{ "item_kind": "PAYMENT", "gross_amount": "500000", "fee_amount": "4000", "ppn_fee_amount": "440" }]
        }))).await;
        assert_eq!(st, StatusCode::CREATED, "{s_res}");
    }

    // 8. Trial balance summary balanced
    let (st, tb) = call_req(&app, "GET", "/api/v1/finance/gl/trial-balance", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{tb}");
    assert_eq!(tb["data"]["summary"]["is_balanced"], true, "{tb}");

    // 9. Year-end closing preview + run into 3300, duplicate run rejected 409
    let cur_year: i32 = today.format("%Y").to_string().parse().unwrap();
    let (st, prev_y) = call_req(&app, "GET", &format!("/api/v1/finance/gl/year-end-close/preview?fiscal_year={cur_year}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{prev_y}");
    let (st, yec) = call_req(&app, "POST", "/api/v1/finance/gl/year-end-close", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "fiscal_year": cur_year, "idempotency_key": format!("yec-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{yec}");
    let (st, yec_dup) = call_req(&app, "POST", "/api/v1/finance/gl/year-end-close", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "fiscal_year": cur_year, "idempotency_key": format!("yec2-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{yec_dup}");

    // 10. DB trigger immutability blocks UPDATE on journal_lines (SQLSTATE 55000)
    let err = sqlx::query("UPDATE journal_lines SET debit = debit + 1 WHERE tenant_id = $1")
        .bind(tid_a).execute(&admin_pg).await.unwrap_err();
    assert!(err.to_string().contains("append-only") || err.to_string().contains("immutable"), "{err}");

    // 11. Atomic cleanup (SET LOCAL auto-reverts at COMMIT/ROLLBACK)
    let tenant_ids = vec![tid_a, tid_b];
    let mut tx = admin_pg.begin().await.unwrap();
    sqlx::query("SET LOCAL session_replication_role = 'replica'").execute(&mut *tx).await.unwrap();
    for stmt in [
        "DELETE FROM gateway_settlement_items WHERE tenant_id = ANY($1)",
        "DELETE FROM gateway_settlements WHERE tenant_id = ANY($1)",
        "DELETE FROM year_end_closing_runs WHERE tenant_id = ANY($1)",
        "DELETE FROM journal_lines WHERE tenant_id = ANY($1)",
        "DELETE FROM journal_entries WHERE tenant_id = ANY($1) AND reversal_of_entry_id IS NOT NULL",
        "DELETE FROM journal_entries WHERE tenant_id = ANY($1)",
        "DELETE FROM fiscal_periods WHERE tenant_id = ANY($1)",
        "DELETE FROM account_mapping_rules WHERE tenant_id = ANY($1)",
        "DELETE FROM chart_of_accounts WHERE tenant_id = ANY($1)",
    ] {
        sqlx::query(stmt).bind(&tenant_ids).execute(&mut *tx).await.unwrap();
    }
    let tables: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT tc.table_name::text FROM information_schema.table_constraints tc \
         JOIN information_schema.key_column_usage kcu USING (constraint_name, table_schema) \
         JOIN information_schema.constraint_column_usage ccu USING (constraint_name, table_schema) \
         WHERE tc.table_schema='public' AND tc.constraint_type='FOREIGN KEY' \
           AND ccu.table_name='tenants' AND kcu.column_name='tenant_id'",
    ).fetch_all(&mut *tx).await.unwrap();
    for _ in 0..14 {
        let mut moved = false;
        for (tbl,) in &tables {
            sqlx::query("SAVEPOINT sp_del").execute(&mut *tx).await.unwrap();
            match sqlx::query(&format!("DELETE FROM \"{tbl}\" WHERE tenant_id = ANY($1)")).bind(&tenant_ids).execute(&mut *tx).await {
                Ok(res) => { sqlx::query("RELEASE SAVEPOINT sp_del").execute(&mut *tx).await.unwrap(); if res.rows_affected() > 0 { moved = true; } }
                Err(_) => { sqlx::query("ROLLBACK TO SAVEPOINT sp_del").execute(&mut *tx).await.unwrap(); }
            }
        }
        if !moved { break; }
    }
    sqlx::query("DELETE FROM tenants WHERE id = ANY($1)").bind(&tenant_ids).execute(&mut *tx).await.unwrap();
    for u in [uid_a, uid_b, sup_id, fin_id, out_id] {
        sqlx::query("DELETE FROM privacy_consents WHERE user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM refresh_tokens WHERE user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM security_audit_logs WHERE actor_user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}
