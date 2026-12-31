use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::Utc;
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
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
        s3_public_media_bucket: env::var("S3_PUBLIC_MEDIA_BUCKET")
            .expect("S3_PUBLIC_MEDIA_BUCKET required"),
        s3_private_bucket: env::var("S3_PRIVATE_BUCKET").expect("S3_PRIVATE_BUCKET required"),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    };
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("pg");
    let redis = redis::Client::open(redis_url.as_str())
        .expect("redis")
        .get_connection_manager()
        .await
        .expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let router = build_router(AppState {
        config: cfg,
        pg: pg.clone(),
        redis,
        s3,
    })
    .unwrap();
    (router, pg, jwt_secret)
}

async fn call_req(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    tenant_id: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = bearer {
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
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_pg_wave08_mutations_anti_silent_reset_and_rls() {
    let (app, pg, jwt_secret) = setup().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];

    let admin_id = Uuid::now_v7();
    let sup_email = format!("w08sup-{suffix}@example.test");
    with_auth_tx(&pg, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, full_name, platform_role) \
             VALUES ($1,$2,'unused','W08 Sup','SUPERADMIN'::platform_role)",
        )
        .bind(admin_id)
        .bind(&sup_email)
        .execute(&mut *tx)
        .await?;
        Ok(((), tx))
    })
    .await
    .unwrap();
    let sup_tok = issue_access_token(
        &jwt_secret,
        admin_id,
        &format!("w08sup-{suffix}@example.test"),
        true,
        15,
    )
    .unwrap();

    // 1. Register Tenant A & Tenant B
    let (st, reg_a) = call_req(
        &app,
        "POST",
        "/api/v1/auth/register",
        None,
        None,
        Some(json!({
            "email": format!("w08a-{suffix}@example.test"), "password": "Password123!",
            "full_name": "W08 A", "business_name": "Bakery W08 A",
            "business_slug": format!("w08a-{suffix}"), "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a_str = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_a: Uuid = tid_a_str.parse().unwrap();
    let uid_a: Uuid = reg_a["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    let (st, reg_b) = call_req(
        &app,
        "POST",
        "/api/v1/auth/register",
        None,
        None,
        Some(json!({
            "email": format!("w08b-{suffix}@example.test"), "password": "Password123!",
            "full_name": "W08 B", "business_name": "Bakery W08 B",
            "business_slug": format!("w08b-{suffix}"), "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b_str = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_b: Uuid = tid_b_str.parse().unwrap();
    let uid_b: Uuid = reg_b["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    // Upgrade both tenants to FULL for hr, finance, reporting
    for tid in [tid_a, tid_b] {
        for mod_code in ["hr", "finance", "reporting"] {
            let (st, r) = call_req(
                &app,
                "PUT",
                &format!("/api/v1/platform/tenants/{tid}/entitlements/{mod_code}"),
                Some(&sup_tok),
                None,
                Some(json!({ "tier": "FULL", "reason": "Wave 08 test" })),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "{r}");
        }
    }

    // 2. Plan create + PATCH anti-silent-reset
    let plan_code = format!("W08_{}", suffix.to_uppercase());
    let (st, p_res) = call_req(
        &app,
        "POST",
        "/api/v1/admin/plans",
        Some(&sup_tok),
        None,
        Some(json!({
            "code": plan_code, "name": "Wave 08 Initial",
            "max_outlets": 3, "max_users": 15, "max_monthly_transactions": 5000,
            "monthly_price": "199000", "annual_price": "1990000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{p_res}");
    let plan_id: Uuid = p_res["data"]["id"].as_str().unwrap().parse().unwrap();
    let (st, p_upd) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/admin/plans/{plan_id}"),
        Some(&sup_tok),
        None,
        Some(json!({ "name": "Wave 08 Renamed" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{p_upd}");
    assert_eq!(p_upd["data"]["name"], "Wave 08 Renamed");
    assert_eq!(p_upd["data"]["max_outlets"], 3);
    assert_eq!(p_upd["data"]["max_monthly_transactions"], 5000);

    // 3. GL CoA provision, system-account lock (409), custom rename + ledger drill-down
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/gl/provision", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, coa) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    let sys_id = coa["data"].as_array().unwrap().iter().find(|a| a["is_system_account"] == true).unwrap()["id"].as_str().unwrap().to_owned();
    let (st, lock_res) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/finance/gl/coa/{sys_id}"),
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "is_active": false })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{lock_res}");
    let (st, c_acc) = call_req(
        &app,
        "POST",
        "/api/v1/finance/gl/coa",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "code": "5991", "name": "Kemasan Uji", "account_type": "EXPENSE", "normal_balance": "DEBIT" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{c_acc}");
    let custom_acc_id = c_acc["data"]["id"].as_str().unwrap().to_owned();
    let (st, led) = call_req(
        &app,
        "GET",
        &format!("/api/v1/finance/gl/accounts/{custom_acc_id}/ledger?page=1&per_page=10"),
        Some(&tok_a),
        Some(&tid_a_str),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{led}");
    let (st, cross_coa) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/finance/gl/coa/{custom_acc_id}"),
        Some(&tok_b),
        Some(&tid_b_str),
        Some(json!({ "name": "Hijack" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{cross_coa}");

    // 4. Recurring expense PATCH/DELETE + cross-tenant 404
    let (st, exp_cats) = call_req(&app, "GET", "/api/v1/masters/expense-categories?per_page=10", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{exp_cats}");
    let exp_cat_id = if let Some(first) = exp_cats["data"].as_array().and_then(|a| a.first()) {
        first["id"].as_str().unwrap().to_owned()
    } else {
        let (cst, created) = call_req(
            &app,
            "POST",
            "/api/v1/masters/expense-categories",
            Some(&tok_a),
            Some(&tid_a_str),
            Some(json!({ "name": "Utilitas Uji" })),
        )
        .await;
        assert_eq!(cst, StatusCode::CREATED, "{created}");
        created["data"]["id"].as_str().unwrap().to_owned()
    };
    let today = Utc::now().date_naive();
    let (st, rec_res) = call_req(
        &app,
        "POST",
        "/api/v1/finance/gl/recurring-expenses",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({
            "expense_category_id": exp_cat_id, "name": "Internet Toko",
            "amount": "350000", "cadence": "MONTHLY", "next_run_date": today.to_string()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{rec_res}");
    let rec_id = rec_res["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/finance/gl/recurring-expenses/{rec_id}"),
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "name": "Internet Fiber" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/finance/gl/recurring-expenses/{rec_id}"),
        Some(&tok_b),
        Some(&tid_b_str),
        Some(json!({ "name": "Steal" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call_req(
        &app,
        "DELETE",
        &format!("/api/v1/finance/gl/recurring-expenses/{rec_id}"),
        Some(&tok_a),
        Some(&tid_a_str),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 5. Receivable PATCH, pay full -> PATCH returns 409; settlement detail Happy + cross-tenant 404
    let cust_id = Uuid::now_v7();
    with_tenant_tx(&pg, tid_a, uid_a, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO tenant_customers (id, tenant_id, display_name, is_b2b, payment_term_days) \
             VALUES ($1, $2, 'PT Kue Uji W08', TRUE, 14)",
        )
        .bind(cust_id)
        .bind(tid_a)
        .execute(&mut *tx)
        .await?;
        Ok(((), tx))
    })
    .await
    .unwrap();
    let (st, ar_res) = call_req(
        &app,
        "POST",
        "/api/v1/finance/gl/receivables",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({
            "customer_id": cust_id,
            "invoice_no": format!("INV-W08-{suffix}"),
            "due_date": today.to_string(), "total_amount": "100000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{ar_res}");
    let ar_id = ar_res["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/finance/gl/receivables/{ar_id}"),
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "notes": "Kirim faktur" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/finance/gl/receivables/{ar_id}"),
        Some(&tok_b),
        Some(&tid_b_str),
        Some(json!({ "notes": "Cross" })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call_req(
        &app,
        "POST",
        &format!("/api/v1/finance/gl/receivables/{ar_id}/pay"),
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "amount": "100000" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, ar_lock) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/finance/gl/receivables/{ar_id}"),
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "notes": "Ubah lunas" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{ar_lock}");
    let (st, st_created) = call_req(
        &app,
        "POST",
        "/api/v1/finance/reconciliation/settlements",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({
            "provider": "MIDTRANS", "payout_date": today.to_string(),
            "bank_reference": format!("W08-REF-{suffix}"),
            "net_received": "99000", "idempotency_key": format!("w08-st-{suffix}"),
            "items": [{ "item_kind": "PAYMENT", "gross_amount": "100000", "fee_amount": "900", "ppn_fee_amount": "100" }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{st_created}");
    let st_id = st_created["data"]["id"].as_str().unwrap().to_owned();
    let (st, st_det) = call_req(
        &app,
        "GET",
        &format!("/api/v1/finance/reconciliation/settlements/{st_id}"),
        Some(&tok_a),
        Some(&tid_a_str),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{st_det}");
    assert_eq!(st_det["data"]["items"].as_array().unwrap().len(), 1);
    let (st, _) = call_req(
        &app,
        "GET",
        &format!("/api/v1/finance/reconciliation/settlements/{st_id}"),
        Some(&tok_b),
        Some(&tid_b_str),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 6. HR org & policy mutations + national 403 + cross-tenant 404
    let (st, dept) = call_req(
        &app,
        "POST",
        "/api/v1/hr/departments",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "code": "W08D", "name": "Divisi Uji" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{dept}");
    let dept_id = dept["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "PATCH", &format!("/api/v1/hr/departments/{dept_id}"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "name": "Divisi Baru" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "PATCH", &format!("/api/v1/hr/departments/{dept_id}"), Some(&tok_b), Some(&tid_b_str), Some(json!({ "name": "Hack" }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, pos) = call_req(
        &app,
        "POST",
        "/api/v1/hr/positions",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "department_id": dept_id, "code": "W08P", "name": "Baker Uji" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{pos}");
    let pos_id = pos["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "PATCH", &format!("/api/v1/hr/positions/{pos_id}"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "name": "Baker Senior" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "DELETE", &format!("/api/v1/hr/positions/{pos_id}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, sh) = call_req(
        &app,
        "POST",
        "/api/v1/hr/shifts",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "code": "W08S", "name": "Shift Uji", "start_time": "08:00:00", "end_time": "16:00:00", "crosses_midnight": false, "grace_minutes_late": 10, "break_minutes": 45 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{sh}");
    let sh_id = sh["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "PATCH", &format!("/api/v1/hr/shifts/{sh_id}"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "name": "Shift Pagi Baru" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "DELETE", &format!("/api/v1/hr/shifts/{sh_id}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, hol) = call_req(
        &app,
        "POST",
        "/api/v1/hr/holidays",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "holiday_date": today.to_string(), "name": "Libur Toko" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{hol}");
    let hol_id = hol["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "PATCH", &format!("/api/v1/hr/holidays/{hol_id}"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "name": "Libur Internal" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "DELETE", &format!("/api/v1/hr/holidays/{hol_id}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, all_hols) = call_req(&app, "GET", "/api/v1/hr/holidays", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    if let Some(nat) = all_hols["data"].as_array().and_then(|a| a.iter().find(|h| h["is_national"] == true)) {
        let nat_id = nat["id"].as_str().unwrap();
        let (st, _) = call_req(&app, "PATCH", &format!("/api/v1/hr/holidays/{nat_id}"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "name": "Ubah Nasional" }))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = call_req(&app, "DELETE", &format!("/api/v1/hr/holidays/{nat_id}"), Some(&tok_a), Some(&tid_a_str), None).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    let (st, lt) = call_req(
        &app,
        "POST",
        "/api/v1/hr/leave-types",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "code": "W08LT", "name": "Cuti Uji", "is_paid": true, "annual_quota_days": 5 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{lt}");
    let lt_id = lt["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "PATCH", &format!("/api/v1/hr/leave-types/{lt_id}"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "name": "Cuti Khusus" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "DELETE", &format!("/api/v1/hr/leave-types/{lt_id}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, ter) = call_req(&app, "GET", "/api/v1/hr/tax-ter-brackets", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    if let Some(nat_ter) = ter["data"].as_array().and_then(|a| a.iter().find(|t| t["tenant_id"].is_null())) {
        let ter_id = nat_ter["id"].as_str().unwrap();
        let (st, _) = call_req(&app, "PATCH", &format!("/api/v1/hr/tax-ter-brackets/{ter_id}"), Some(&tok_a), Some(&tid_a_str), Some(json!({ "effective_to": today.to_string() }))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    // 7. Report schedule PATCH + cross-tenant 404
    let (st, sch) = call_req(
        &app,
        "POST",
        "/api/v1/reports/schedules",
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({
            "report_type": "SALES_SUMMARY", "export_format": "CSV",
            "cadence": "WEEKLY", "channel": "EMAIL", "recipient_target": "owner-w08@example.test"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{sch}");
    let sch_id = sch["data"]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/reports/schedules/{sch_id}"),
        Some(&tok_a),
        Some(&tid_a_str),
        Some(json!({ "is_active": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/reports/schedules/{sch_id}"),
        Some(&tok_b),
        Some(&tid_b_str),
        Some(json!({ "is_active": true })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 8. Atomic cleanup via MIGRATION_DATABASE_URL
    let cleanup_url = env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let cleanup_pg = PgPoolOptions::new().max_connections(2).connect(&cleanup_url).await.unwrap();
    let tenant_ids = vec![tid_a, tid_b];
    let mut tx = cleanup_pg.begin().await.unwrap();
    for stmt in [
        "DELETE FROM report_schedules WHERE tenant_id = ANY($1)",
        "DELETE FROM leave_types WHERE tenant_id = ANY($1)",
        "DELETE FROM public_holidays WHERE tenant_id = ANY($1)",
        "DELETE FROM work_shift_templates WHERE tenant_id = ANY($1)",
        "DELETE FROM job_positions WHERE tenant_id = ANY($1)",
        "DELETE FROM departments WHERE tenant_id = ANY($1)",
        "DELETE FROM gateway_settlement_items WHERE tenant_id = ANY($1)",
        "DELETE FROM gateway_settlements WHERE tenant_id = ANY($1)",
        "DELETE FROM recurring_expenses WHERE tenant_id = ANY($1)",
        "DELETE FROM customer_receivables WHERE tenant_id = ANY($1)",
        "DELETE FROM tenant_customers WHERE tenant_id = ANY($1)",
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
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    for _ in 0..12 {
        let mut moved = false;
        for (tbl,) in &tables {
            sqlx::query("SAVEPOINT sp_del").execute(&mut *tx).await.unwrap();
            let stmt = format!("DELETE FROM \"{tbl}\" WHERE tenant_id = ANY($1)");
            match sqlx::query(&stmt).bind(&tenant_ids).execute(&mut *tx).await {
                Ok(res) => {
                    sqlx::query("RELEASE SAVEPOINT sp_del").execute(&mut *tx).await.unwrap();
                    if res.rows_affected() > 0 { moved = true; }
                }
                Err(_) => {
                    sqlx::query("ROLLBACK TO SAVEPOINT sp_del").execute(&mut *tx).await.unwrap();
                }
            }
        }
        if !moved { break; }
    }
    sqlx::query("DELETE FROM tenants WHERE id = ANY($1)").bind(&tenant_ids).execute(&mut *tx).await.unwrap();
    sqlx::query("DELETE FROM plan_entitlements WHERE plan_id = $1").bind(plan_id).execute(&mut *tx).await.unwrap();
    sqlx::query("DELETE FROM subscription_plans WHERE id = $1").bind(plan_id).execute(&mut *tx).await.unwrap();
    for u in [uid_a, uid_b, admin_id] {
        sqlx::query("DELETE FROM privacy_consents WHERE user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM refresh_tokens WHERE user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM security_audit_logs WHERE actor_user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}
