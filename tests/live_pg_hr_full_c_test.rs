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
    let enc_key_raw = env::var("DATA_ENCRYPTION_KEY_BASE64").expect("DATA_ENCRYPTION_KEY_BASE64 required");
    use base64::Engine;
    let enc_bytes = base64::engine::general_purpose::STANDARD.decode(enc_key_raw.trim()).unwrap();
    let data_encryption_key: [u8; 32] = enc_bytes.try_into().unwrap();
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
        data_encryption_key,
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

async fn call_raw(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    tenant_id: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = bearer {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    if let Some(tid) = tenant_id {
        b = b.header("x-tenant-id", tid);
    }
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (status, bytes.to_vec())
}

async fn call_req(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    tenant_id: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, bytes) = call_raw(app, method, uri, bearer, tenant_id, body).await;
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_pg_hr_full_leaves_kasbon_payroll_ter_and_archive() {
    let (app, pg, jwt_secret) = setup().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];

    let admin_id = Uuid::now_v7();
    let sup_email = format!("hrcsup-{suffix}@example.test");
    let sup_hash = craftelist_api::security::password::hash_password("SuperPass123!").unwrap();
    with_auth_tx(&pg, move |mut tx| async move {
        sqlx::query("INSERT INTO users (id, email, password_hash, full_name, platform_role) VALUES ($1,$2,$3,'HR-C Sup','SUPERADMIN'::platform_role)")
            .bind(admin_id).bind(&sup_email).bind(&sup_hash).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await.unwrap();
    let sup_tok = issue_access_token(&jwt_secret, admin_id, &format!("hrcsup-{suffix}@example.test"), true, 15).unwrap();

    let (st, reg_a) = call_req(&app, "POST", "/api/v1/auth/register", None, None, Some(json!({
        "email": format!("hrca-{suffix}@example.test"), "password": "Password123!",
        "full_name": "HR-C A", "business_name": "Bakery HRC A", "business_slug": format!("hrca-{suffix}"), "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a_str = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_a: Uuid = tid_a_str.parse().unwrap();
    let uid_a: Uuid = reg_a["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    let (st, reg_b) = call_req(&app, "POST", "/api/v1/auth/register", None, None, Some(json!({
        "email": format!("hrcb-{suffix}@example.test"), "password": "Password123!",
        "full_name": "HR-C B", "business_name": "Bakery HRC B", "business_slug": format!("hrcb-{suffix}"), "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b_str = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_b: Uuid = tid_b_str.parse().unwrap();
    let uid_b: Uuid = reg_b["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    // 1. LITE blocks HR FULL endpoints
    let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/hr"), Some(&sup_tok), None, Some(json!({
        "tier": "LITE", "reason": "Uji guard HR LITE vs FULL"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, denied) = call_req(&app, "GET", "/api/v1/hr/payroll-runs", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["errors"]["code"][0], "FEATURE_NOT_ENTITLED");

    // 2. Upgrade Tenant A & B: hr=FULL, finance=LITE on A
    for tid in [tid_a, tid_b] {
        let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid}/entitlements/hr"), Some(&sup_tok), None, Some(json!({
            "tier": "FULL", "reason": "Aktifkan HR FULL Wave C"
        }))).await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/finance"), Some(&sup_tok), None, Some(json!({
        "tier": "LITE", "reason": "Aktifkan Finance LITE"
    }))).await;
    assert_eq!(st, StatusCode::OK);

    // Seed org & employee on Tenant A
    let (st, dept) = call_req(&app, "POST", "/api/v1/hr/departments", Some(&tok_a), Some(&tid_a_str), Some(json!({ "code": "PROD", "name": "Produksi" }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let dept_id = dept["data"]["id"].as_str().unwrap().to_owned();
    let (st, pos) = call_req(&app, "POST", "/api/v1/hr/positions", Some(&tok_a), Some(&tid_a_str), Some(json!({ "department_id": dept_id, "code": "BKR", "name": "Baker" }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let pos_id = pos["data"]["id"].as_str().unwrap().to_owned();
    let (st, emp) = call_req(&app, "POST", "/api/v1/hr/employees", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "department_id": dept_id, "job_position_id": pos_id, "employee_code": "EMP-C1",
        "full_name": "Andi Wijaya", "joined_date": "2026-01-01", "ptkp_status": "TK/0", "base_salary": "6000000"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{emp}");
    let emp_id = emp["data"]["id"].as_str().unwrap().to_owned();

    // 3. Leave type + FSM guard (409 on illegal transition)
    let (st, lt) = call_req(&app, "POST", "/api/v1/hr/leave-types", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "code": "ANNUAL", "name": "Cuti Tahunan", "is_paid": true, "annual_quota_days": 12
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let lt_id = lt["data"]["id"].as_str().unwrap().to_owned();
    let today = Utc::now().date_naive();
    let (st, lr) = call_req(&app, "POST", "/api/v1/hr/leave-requests", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "employee_id": emp_id, "leave_type_id": lt_id,
        "start_date": today.to_string(), "end_date": (today + Duration::days(1)).to_string(), "total_days": "2"
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let lr_id = lr["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/hr/leave-requests/{lr_id}/decision"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "status": "APPROVED" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/hr/leave-requests/{lr_id}/decision"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "status": "REJECTED" }))).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // 4. Approved overtime in Nov 2026
    let (st, ot) = call_req(&app, "POST", "/api/v1/hr/overtime-requests", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "employee_id": emp_id, "work_date": "2026-11-10", "hours": "2", "multiplier": "1.5"
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let ot_id = ot["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/hr/overtime-requests/{ot_id}/decision"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "status": "APPROVED" }))).await;
    assert_eq!(st, StatusCode::OK);

    // 5. Configurable BPJS component + Kasbon disbursement
    let (st, _) = call_req(&app, "POST", "/api/v1/hr/payroll-components", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "code": "BPJS_KES_EMP", "name": "BPJS Kesehatan Karyawan", "component_type": "DEDUCTION",
        "is_taxable": false, "rate_percent": "1", "wage_cap_amount": "12000000", "effective_from": "2024-01-01"
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, ca) = call_req(&app, "POST", "/api/v1/hr/cash-advances", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "employee_id": emp_id, "amount": "1000000", "installment_amount": "500000", "idempotency_key": format!("ca-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let ca_id = ca["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/hr/cash-advances/{ca_id}/disburse"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);

    // Check PP 58/2023 TER brackets seeded
    let (st, ter) = call_req(&app, "GET", "/api/v1/hr/tax-ter-brackets", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ter["data"].as_array().unwrap().len(), 60);

    // 6. Draft Payroll Run (2026-11) -> Approve (freezes CASH_LEDGER) -> Pay (append-only, deducts Kasbon)
    let (st, run_res) = call_req(&app, "POST", "/api/v1/hr/payroll-runs", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "period_year": 2026, "period_month": 11, "idempotency_key": format!("pr-nov-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{run_res}");
    let run_id = run_res["data"]["run"]["id"].as_str().unwrap().to_owned();
    let item_id = run_res["data"]["items"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(run_res["data"]["items"][0]["cash_advance_deduction"], "500000.0000");
    assert_eq!(run_res["data"]["items"][0]["tax_method"], "PP58_TER");

    let (st, app_res) = call_req(&app, "POST", &format!("/api/v1/hr/payroll-runs/{run_id}/approve"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{app_res}");
    assert_eq!(app_res["data"]["posting_mode_snapshot"], "CASH_LEDGER");

    let (st, pay_res) = call_req(&app, "POST", &format!("/api/v1/hr/payroll-runs/{run_id}/pay"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{pay_res}");
    assert_eq!(pay_res["data"]["status"], "PAID");

    // Duplicate pay rejected 409 (append-only)
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/hr/payroll-runs/{run_id}/pay"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Kasbon remaining balance dropped from 1,000,000 -> 500,000
    let (st, cas) = call_req(&app, "GET", "/api/v1/hr/cash-advances", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cas["data"][0]["remaining_balance"], "500000.0000");

    // PDF Payslip returns valid %PDF-1.4 binary
    let (st, pdf_bytes) = call_raw(&app, "GET", &format!("/api/v1/hr/payroll-items/{item_id}/payslip"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(pdf_bytes.starts_with(b"%PDF-1.4\n"));

    // Adjustment run referencing PAID run works
    let (st, adj_res) = call_req(&app, "POST", &format!("/api/v1/hr/payroll-runs/{run_id}/adjustment"), Some(&tok_a), Some(&tid_a_str), Some(json!({
        "notes": "Koreksi lembur susulan", "idempotency_key": format!("adj-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{adj_res}");
    assert_eq!(adj_res["data"]["run_kind"], "ADJUSTMENT");

    // December true-up uses PASAL17_TRUE_UP
    let (st, dec_res) = call_req(&app, "POST", "/api/v1/hr/payroll-runs", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "period_year": 2026, "period_month": 12, "idempotency_key": format!("pr-dec-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{dec_res}");
    assert_eq!(dec_res["data"]["items"][0]["tax_method"], "PASAL17_TRUE_UP");

    // Cross-tenant isolation: Tenant B sees 0 payroll runs & 0 cash advances
    let (st, b_runs) = call_req(&app, "GET", "/api/v1/hr/payroll-runs", Some(&tok_b), Some(&tid_b_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b_runs["data"].as_array().unwrap().len(), 0);

    // 7. Downgrade HR FULL -> LITE preserves GET 200 archive & blocks POST 403 ARCHIVE_READ_ONLY
    let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/hr"), Some(&sup_tok), None, Some(json!({
        "tier": "LITE", "reason": "Uji arsip read-only HR FULL"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, ro_get) = call_req(&app, "GET", "/api/v1/hr/payroll-runs", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{ro_get}");
    let (st, ro_post) = call_req(&app, "POST", "/api/v1/hr/leave-types", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "code": "X", "name": "Ditolak"
    }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{ro_post}");
    assert_eq!(ro_post["errors"]["code"][0], "ARCHIVE_READ_ONLY");

    // 8. Dynamic cleanup via MIGRATION_DATABASE_URL (app pool stays strictly non-superuser RLS)
    let cleanup_url = env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let cleanup_pg = PgPoolOptions::new().max_connections(2).connect(&cleanup_url).await.unwrap();
    let tenant_ids = vec![tid_a, tid_b];
    let tables: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT tc.table_name::text FROM information_schema.table_constraints tc \
         JOIN information_schema.key_column_usage kcu USING (constraint_name, table_schema) \
         JOIN information_schema.constraint_column_usage ccu USING (constraint_name, table_schema) \
         WHERE tc.table_schema='public' AND tc.constraint_type='FOREIGN KEY' \
           AND ccu.table_name='tenants' AND kcu.column_name='tenant_id'",
    ).fetch_all(&cleanup_pg).await.unwrap();
    for _ in 0..12 {
        let mut moved = false;
        for (tbl,) in &tables {
            let stmt = format!("DELETE FROM \"{tbl}\" WHERE tenant_id = ANY($1)");
            if let Ok(res) = sqlx::query(&stmt).bind(&tenant_ids).execute(&cleanup_pg).await {
                if res.rows_affected() > 0 { moved = true; }
            }
        }
        if !moved { break; }
    }
    sqlx::query("DELETE FROM tenants WHERE id = ANY($1)").bind(&tenant_ids).execute(&cleanup_pg).await.unwrap();
    for u in [uid_a, uid_b, admin_id] {
        sqlx::query("DELETE FROM privacy_consents WHERE user_id = $1").bind(u).execute(&cleanup_pg).await.unwrap();
        sqlx::query("DELETE FROM refresh_tokens WHERE user_id = $1").bind(u).execute(&cleanup_pg).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&cleanup_pg).await.unwrap();
    }
}
