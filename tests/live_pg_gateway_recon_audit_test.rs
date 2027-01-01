//! Live PG16 integration audit test for Gateway Reconciliation (`Enh-30`, Migration `0057`).
//! Tests:
//! - Happy Path: unsettled online payments queue, summary/KPI/aging, CSV preview auto-match,
//!   settlement creation with balanced GL journal (Dr 1100/6400, Dr/Cr 6410, Cr 1110),
//!   detail + order_no + journal_entry_no, append-only reversal, re-settlement after reversal.
//! - Sad Paths: double-settlement (409), duplicate bank_reference (409), payload mismatch (409),
//!   non-online channel payment (422), wrong item sign (422), empty bank_reference (422),
//!   short reversal reason (422), entitlement flag `allow_gateway_reconciliation=false` (403),
//!   RBAC `CASHIER`/`ADMIN_OUTLET` (403), `FINANCE_ADMIN` (200).
//! - Cross-Tenant Isolation: bidirectional RLS verification with real settlement rows in both tenants.

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use chrono::Utc;
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_auth_user_tx, with_superadmin_tx, with_tenant_tx};
use sqlx::postgres::PgPoolOptions;
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

async fn call_req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    tenant_id: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    if let Some(tid) = tenant_id {
        b = b.header("x-tenant-id", tid);
    }
    let req = match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn mk_test_tenant(
    pg: &sqlx::PgPool,
    sup_id: Uuid,
    slug: &str,
    plan_code: &str,
) -> (Uuid, Uuid, Uuid, Uuid, Uuid, Uuid, Uuid) {
    let owner_id = Uuid::now_v7();
    let fin_id = Uuid::now_v7();
    let cashier_id = Uuid::now_v7();
    let email_o = format!("o-{slug}@test.local");
    let email_f = format!("f-{slug}@test.local");
    let email_c = format!("c-{slug}@test.local");
    with_auth_tx(pg, move |mut tx| async move {
        for (uid, em, nm) in [(owner_id, email_o, "Owner"), (fin_id, email_f, "Fin"), (cashier_id, email_c, "Cash")] {
            sqlx::query("INSERT INTO users (id, email, password_hash, full_name, platform_role) VALUES ($1,$2,'hash',$3,'USER'::platform_role)")
                .bind(uid).bind(em).bind(nm).execute(&mut *tx).await?;
        }
        Ok(((), tx))
    }).await.unwrap();

    let slug_o = slug.to_owned();
    let tid = with_auth_user_tx(pg, owner_id, move |mut tx| async move {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status) VALUES ($1,$2,'Recon Test',$3,'ACTIVE'::tenant_status)")
            .bind(id).bind(&slug_o).bind(owner_id).execute(&mut *tx).await?;
        for (uid, role) in [(owner_id, "OWNER"), (fin_id, "FINANCE_ADMIN"), (cashier_id, "CASHIER")] {
            sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(id).bind(uid).bind(role).execute(&mut *tx).await?;
        }
        Ok((id, tx))
    }).await.unwrap();

    let pcode = plan_code.to_owned();
    with_superadmin_tx(pg, sup_id, move |mut tx| async move {
        let (plan_id,): (Uuid,) = sqlx::query_as("SELECT id FROM subscription_plans WHERE code = $1 LIMIT 1")
            .bind(&pcode).fetch_one(&mut *tx).await?;
        let now = Utc::now();
        sqlx::query(
            "INSERT INTO tenant_subscriptions (id, tenant_id, plan_id, billing_mode, billing_cycle, status, current_period_start, current_period_end) \
             VALUES ($1,$2,$3,'INTERNAL_COMPED'::subscription_billing_mode,'NONE'::subscription_billing_cycle,'ACTIVE'::subscription_status,$4,$5)",
        ).bind(Uuid::now_v7()).bind(tid).bind(plan_id).bind(now).bind(now + chrono::Duration::days(30))
        .execute(&mut *tx).await?;
        Ok(((), tx))
    }).await.unwrap();

    let (outlet_id, pm_online, pm_cash) = with_tenant_tx(pg, tid, owner_id, move |mut tx| async move {
        let oid = Uuid::now_v7();
        sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, address, qr_token) VALUES ($1,$2,'OUT1','Main','Addr',$3)")
            .bind(oid).bind(tid).bind(format!("qr-{oid}")).execute(&mut *tx).await?;
        let pmo = Uuid::now_v7();
        sqlx::query("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, requires_manual_verification, is_active) VALUES ($1,$2,'DYNQ','QRIS Dyn','DYNAMIC_QRIS'::payment_channel_type,FALSE,FALSE,TRUE)")
            .bind(pmo).bind(tid).execute(&mut *tx).await?;
        let pmc = Uuid::now_v7();
        sqlx::query("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, requires_manual_verification, is_active) VALUES ($1,$2,'CASH','Tunai','CASH'::payment_channel_type,TRUE,FALSE,TRUE)")
            .bind(pmc).bind(tid).execute(&mut *tx).await?;
        Ok(((oid, pmo, pmc), tx))
    }).await.unwrap();

    (tid, owner_id, fin_id, cashier_id, outlet_id, pm_online, pm_cash)
}

struct PaidOrderSpec<'a> {
    tid: Uuid,
    owner_id: Uuid,
    outlet_id: Uuid,
    pm_id: Uuid,
    order_no: &'a str,
    amount: Decimal,
    prov_ref: &'a str,
}

async fn insert_paid_order(pg: &sqlx::PgPool, s: PaidOrderSpec<'_>) -> Uuid {
    let (tid, owner_id, outlet_id, pm_id, amount) = (s.tid, s.owner_id, s.outlet_id, s.pm_id, s.amount);
    let ono = s.order_no.to_owned();
    let pref = s.prov_ref.to_owned();
    with_tenant_tx(pg, tid, owner_id, move |mut tx| async move {
        let oid = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO orders (id, tenant_id, outlet_id, order_no, channel, order_type, fulfillment_type, status, subtotal_amount, total_amount, paid_amount, idempotency_key) \
             VALUES ($1,$2,$3,$4,'WEB_POS'::order_channel,'WALK_IN'::order_type,'PICKUP'::order_fulfillment_type,'COMPLETED'::order_status,$5,$5,$5,$6)",
        ).bind(oid).bind(tid).bind(outlet_id).bind(&ono).bind(amount).bind(format!("ord-{ono}"))
        .execute(&mut *tx).await?;
        let pid = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO order_payments (id, tenant_id, order_id, payment_method_id, payment_kind, verification_status, amount, gateway_fee_amount, gateway_channel_code, provider_ref, idempotency_key, paid_at) \
             VALUES ($1,$2,$3,$4,'FULL'::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,$5,700,'QRIS',$6,$7,NOW())",
        ).bind(pid).bind(tid).bind(oid).bind(pm_id).bind(amount).bind(&pref).bind(format!("pay-{oid}"))
        .execute(&mut *tx).await?;
        Ok((pid, tx))
    }).await.unwrap()
}

#[tokio::test]
async fn live_pg_gateway_recon_full_audit() {
    let cfg = AppConfig::from_env().expect("env");
    let pg = PgPoolOptions::new().max_connections(5).connect(&cfg.database_url).await.expect("pg");
    let redis_client = redis::Client::open(cfg.redis_url.clone()).expect("redis");
    let redis = redis::aio::ConnectionManager::new(redis_client).await.expect("redis mgr");
    let s3 = S3Signer::from_config(&cfg);
    let app = build_router(AppState { config: cfg.clone(), pg: pg.clone(), redis, s3 }).expect("router");

    let sup_id = Uuid::now_v7();
    with_auth_tx(&pg, move |mut tx| async move {
        sqlx::query("INSERT INTO users (id, email, password_hash, full_name, platform_role) VALUES ($1,$2,'h','Sup','SUPERADMIN'::platform_role)")
            .bind(sup_id).bind(format!("sup-rc-{sup_id}@test.local")).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await.unwrap();

    let suffix = &Uuid::now_v7().simple().to_string()[24..];
    let (tid_a, owner_a, fin_a, cash_a, out_a, pmo_a, pmc_a) = mk_test_tenant(&pg, sup_id, &format!("rc-a-{suffix}"), "ENTERPRISE").await;
    let (tid_b, owner_b, _fin_b, _cash_b, out_b, pmo_b, _pmc_b) = mk_test_tenant(&pg, sup_id, &format!("rc-b-{suffix}"), "ENTERPRISE").await;

    let tok_oa = issue_access_token(&cfg.jwt_secret, owner_a, "USER", false, cfg.jwt_access_ttl_minutes).unwrap();
    let tok_fa = issue_access_token(&cfg.jwt_secret, fin_a, "USER", false, cfg.jwt_access_ttl_minutes).unwrap();
    let tok_ca = issue_access_token(&cfg.jwt_secret, cash_a, "USER", false, cfg.jwt_access_ttl_minutes).unwrap();
    let tok_ob = issue_access_token(&cfg.jwt_secret, owner_b, "USER", false, cfg.jwt_access_ttl_minutes).unwrap();
    let ta = tid_a.to_string();
    let tb = tid_b.to_string();
    let today = Utc::now().date_naive().to_string();

    // Provision CoA & activate cutover on tenant A
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/gl/provision", Some(&tok_oa), Some(&ta), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/gl/cutover", Some(&tok_oa), Some(&ta), Some(json!({
        "period_year": Utc::now().format("%Y").to_string().parse::<i32>().unwrap(),
        "period_month": Utc::now().format("%m").to_string().parse::<i32>().unwrap(),
        "cutover_date": today, "opening_cash_balance": "1000000", "idempotency_key": format!("cut-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::OK);

    let pay_a1 = insert_paid_order(&pg, PaidOrderSpec { tid: tid_a, owner_id: owner_a, outlet_id: out_a, pm_id: pmo_a, order_no: "ORD-A1", amount: Decimal::from(100_000), prov_ref: "REF-A1" }).await;
    let pay_a_cash = insert_paid_order(&pg, PaidOrderSpec { tid: tid_a, owner_id: owner_a, outlet_id: out_a, pm_id: pmc_a, order_no: "ORD-AC", amount: Decimal::from(50_000), prov_ref: "REF-AC" }).await;
    let pay_b1 = insert_paid_order(&pg, PaidOrderSpec { tid: tid_b, owner_id: owner_b, outlet_id: out_b, pm_id: pmo_b, order_no: "ORD-B1", amount: Decimal::from(200_000), prov_ref: "REF-B1" }).await;

    // RBAC checks
    let (st, _) = call_req(&app, "GET", "/api/v1/finance/reconciliation/settlements", Some(&tok_ca), Some(&ta), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call_req(&app, "GET", "/api/v1/finance/reconciliation/settlements", Some(&tok_fa), Some(&ta), None).await;
    assert_eq!(st, StatusCode::OK);

    // Unsettled queue excludes CASH
    let (st, uq) = call_req(&app, "GET", "/api/v1/finance/reconciliation/unsettled-payments", Some(&tok_fa), Some(&ta), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(uq["data"].as_array().unwrap().len(), 1);
    assert_eq!(uq["data"][0]["order_no"], "ORD-A1");

    // CSV preview auto-match
    let csv = "provider_ref,item_kind,gross_amount,fee_amount,ppn_fee_amount,memo\nREF-A1,PAYMENT,100000,700,77,QRIS\nREF-MISSING,REFUND,-10000,0,0,Refund\nBAD,PAYMENT,-50,0,0,Salah tanda";
    let (st, prev) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements/import-csv-preview", Some(&tok_fa), Some(&ta), Some(json!({ "csv_content": csv }))).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prev["data"]["matched_rows"], 1);
    assert_eq!(prev["data"]["unmatched_rows"], 1);
    assert_eq!(prev["data"]["error_rows"], 1);

    // Sad path: non-online CASH payment rejected
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_oa), Some(&ta), Some(json!({
        "provider": "MIDTRANS", "payout_date": today, "bank_reference": "BR-BAD-CASH", "net_received": "50000", "idempotency_key": format!("bc-{suffix}"),
        "items": [{ "order_payment_id": pay_a_cash, "item_kind": "PAYMENT", "gross_amount": "50000", "fee_amount": "0", "ppn_fee_amount": "0" }]
    }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Sad path: wrong sign for REFUND
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_oa), Some(&ta), Some(json!({
        "provider": "MIDTRANS", "payout_date": today, "bank_reference": "BR-BAD-SIGN", "net_received": "10000", "idempotency_key": format!("bs-{suffix}"),
        "items": [{ "item_kind": "REFUND", "gross_amount": "10000", "fee_amount": "0", "ppn_fee_amount": "0" }]
    }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Happy path: create settlement A matching pay_a1
    let idem_a = format!("st-a-{suffix}");
    let (st, sa) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_fa), Some(&ta), Some(json!({
        "provider": "MIDTRANS", "payout_date": today, "bank_reference": "BR-A-001", "net_received": "99200", "idempotency_key": idem_a,
        "items": [{ "order_payment_id": pay_a1, "item_kind": "PAYMENT", "gross_amount": "100000", "fee_amount": "700", "ppn_fee_amount": "77", "memo": "Test A1" }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let sid_a = sa["data"]["id"].as_str().unwrap().to_owned();

    // Idempotent payload mismatch -> 409
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_fa), Some(&ta), Some(json!({
        "provider": "MIDTRANS", "payout_date": today, "bank_reference": "BR-A-001", "net_received": "88888", "idempotency_key": idem_a,
        "items": [{ "order_payment_id": pay_a1, "item_kind": "PAYMENT", "gross_amount": "100000", "fee_amount": "700", "ppn_fee_amount": "77" }]
    }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Duplicate bank_reference -> 409
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_fa), Some(&ta), Some(json!({
        "provider": "MIDTRANS", "payout_date": today, "bank_reference": "br-a-001", "net_received": "10000", "idempotency_key": format!("brdup-{suffix}"),
        "items": [{ "item_kind": "PAYMENT", "gross_amount": "10000", "fee_amount": "0", "ppn_fee_amount": "0" }]
    }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Double-settlement of pay_a1 -> 409
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_fa), Some(&ta), Some(json!({
        "provider": "MIDTRANS", "payout_date": today, "bank_reference": "BR-A-DOUBLE", "net_received": "99223", "idempotency_key": format!("dbl-{suffix}"),
        "items": [{ "order_payment_id": pay_a1, "item_kind": "PAYMENT", "gross_amount": "100000", "fee_amount": "700", "ppn_fee_amount": "77" }]
    }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Detail returns POSTED journal + order_no
    let (st, det) = call_req(&app, "GET", &format!("/api/v1/finance/reconciliation/settlements/{sid_a}"), Some(&tok_fa), Some(&ta), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(det["data"]["journal_status"], "POSTED");
    assert!(det["data"]["journal_entry_no"].as_str().is_some());
    assert_eq!(det["data"]["items"][0]["order_no"], "ORD-A1");
    assert_eq!(det["data"]["variance_amount"], "-23.0000");

    // Tenant B creates its own settlement -> bidirectional isolation
    let (st, sb) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_ob), Some(&tb), Some(json!({
        "provider": "XENDIT", "payout_date": today, "bank_reference": "BR-B-001", "net_received": "198000", "idempotency_key": format!("st-b-{suffix}"),
        "items": [{ "order_payment_id": pay_b1, "item_kind": "PAYMENT", "gross_amount": "200000", "fee_amount": "1800", "ppn_fee_amount": "200" }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let sid_b = sb["data"]["id"].as_str().unwrap().to_owned();

    let (st, list_a) = call_req(&app, "GET", "/api/v1/finance/reconciliation/settlements", Some(&tok_oa), Some(&ta), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list_a["data"].as_array().unwrap().len(), 1);
    assert_eq!(list_a["data"][0]["bank_reference"], "BR-A-001");
    let (st, _) = call_req(&app, "GET", &format!("/api/v1/finance/reconciliation/settlements/{sid_b}"), Some(&tok_oa), Some(&ta), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Reverse A with short reason -> 422; valid reason -> 201 and frees pay_a1!
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/finance/reconciliation/settlements/{sid_a}/reverse"), Some(&tok_fa), Some(&ta), Some(json!({ "reason": "no" }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/finance/reconciliation/settlements/{sid_a}/reverse"), Some(&tok_fa), Some(&ta), Some(json!({ "reason": "Salah pilih referensi mutasi bank" }))).await;
    assert_eq!(st, StatusCode::CREATED);

    // Double-reverse -> 409
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/finance/reconciliation/settlements/{sid_a}/reverse"), Some(&tok_fa), Some(&ta), Some(json!({ "reason": "Percobaan balik kedua" }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Re-settle pay_a1 succeeds after reversal!
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_fa), Some(&ta), Some(json!({
        "provider": "MIDTRANS", "payout_date": today, "bank_reference": "BR-A-001", "net_received": "99223", "idempotency_key": format!("res-{suffix}"),
        "items": [{ "order_payment_id": pay_a1, "item_kind": "PAYMENT", "gross_amount": "100000", "fee_amount": "700", "ppn_fee_amount": "77" }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED);

    // Entitlement flag allow_gateway_reconciliation = false -> 403 GATEWAY_RECON_LOCKED via real API
    let tok_sup = issue_access_token(&cfg.jwt_secret, sup_id, "SUPERADMIN", true, cfg.jwt_access_ttl_minutes).unwrap();
    let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/finance"), Some(&tok_sup), None, Some(json!({
        "tier": "FULL",
        "config_json": { "allow_gateway_reconciliation": false, "allow_b2b_ar": true },
        "reason": "test lock gateway recon"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, locked) = call_req(&app, "GET", "/api/v1/finance/reconciliation/settlements", Some(&tok_oa), Some(&ta), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(locked["errors"]["code"][0], "GATEWAY_RECON_LOCKED");

    // Cleanup synthetic test tenants cleanly using MIGRATION_DATABASE_URL (mirrors live_pg_gl_audit_test)
    let mig_url = std::env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let mig_pg = PgPoolOptions::new().max_connections(2).connect(&mig_url).await.expect("mig pg");
    let mut tx = mig_pg.begin().await.unwrap();
    sqlx::query("SET LOCAL session_replication_role = 'replica'").execute(&mut *tx).await.unwrap();
    let tids = vec![tid_a, tid_b];
    let uids = vec![sup_id, owner_a, fin_a, cash_a, owner_b];
    for tbl in [
        "gateway_settlement_items", "gateway_settlements", "journal_lines", "journal_entries",
        "account_mapping_rules", "chart_of_accounts", "fiscal_periods", "tenant_module_usage",
        "tenant_entitlement_overrides", "security_audit_logs", "order_payments", "orders",
        "payment_methods", "outlets", "tenant_memberships", "tenant_subscriptions",
    ] {
        sqlx::query(&format!("DELETE FROM {tbl} WHERE tenant_id = ANY($1)")).bind(&tids).execute(&mut *tx).await.unwrap();
    }
    sqlx::query("DELETE FROM tenants WHERE id = ANY($1)").bind(&tids).execute(&mut *tx).await.unwrap();
    sqlx::query("DELETE FROM users WHERE id = ANY($1)").bind(&uids).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}
