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
    let cfg = AppConfig {
        app_host: env::var("APP_HOST").unwrap_or_else(|_| "0.0.0.0".to_owned()),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt_secret.clone(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: env::var("WEBHOOK_SIGNATURE_SECRET")
            .unwrap_or_else(|_| "test-webhook-secret-32-chars-min!".to_owned()),
        data_encryption_key: [77u8; 32],
        cors_allowed_origins: env::var("CORS_ALLOWED_ORIGINS")
            .unwrap_or_else(|_| "https://app.example.test".to_owned())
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
    let pg = PgPoolOptions::new().max_connections(5).connect(&db_url).await.expect("pg");
    let redis = redis::Client::open(redis_url.as_str()).expect("redis").get_connection_manager().await.expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let router = build_router(AppState { config: cfg, pg: pg.clone(), redis, s3 }).expect("router");
    (router, pg, jwt_secret)
}

async fn call_req(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    tenant: Option<&str>,
    kiosk_token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    if let Some(tid) = tenant {
        b = b.header("X-Tenant-Id", tid);
    }
    if let Some(kt) = kiosk_token {
        b = b.header("X-Kiosk-Token", kt);
    }
    let req = match body {
        Some(v) => b.header("Content-Type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 2 * 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_pg_hr_lite_kiosk_pii_and_archive_read_only() {
    let (app, pg, jwt_secret) = setup().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];
    let slug_a = format!("hra-{suffix}");
    let slug_b = format!("hrb-{suffix}");

    // Superadmin token
    let admin_id = Uuid::now_v7();
    let admin_email = format!("hrsup-{suffix}@example.test");
    with_auth_tx(&pg, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, full_name, platform_role) \
             VALUES ($1, $2, 'unused', 'HR Test Superadmin', 'SUPERADMIN'::platform_role)",
        )
        .bind(admin_id).bind(&admin_email).execute(&mut *tx).await?;
        Ok(((), tx))
    })
    .await
    .unwrap();
    let sup_tok = issue_access_token(&jwt_secret, admin_id, &format!("hrsup-{suffix}@example.test"), true, 15).unwrap();

    // Register Tenant A (defaults to STARTER / HR OFF) and Tenant B
    let (st, reg_a) = call_req(&app, "POST", "/api/v1/auth/register", None, None, None, Some(json!({
        "email": format!("{slug_a}@example.test"),
        "password": "Password123!",
        "full_name": "Owner HR A",
        "business_name": "Bakery HR A",
        "business_slug": slug_a,
        "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a_str = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_a: Uuid = tid_a_str.parse().unwrap();
    let uid_a: Uuid = reg_a["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    let (st, reg_b) = call_req(&app, "POST", "/api/v1/auth/register", None, None, None, Some(json!({
        "email": format!("{slug_b}@example.test"),
        "password": "Password123!",
        "full_name": "Owner HR B",
        "business_name": "Bakery HR B",
        "business_slug": slug_b,
        "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b_str = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();

    // 1. Force HR = OFF for Tenant A -> 403 FEATURE_NOT_ENTITLED
    let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/hr"), Some(&sup_tok), None, None, Some(json!({
        "tier": "OFF", "reason": "Uji hr nonaktif tanpa histori"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, denied) = call_req(&app, "GET", "/api/v1/hr/employees", Some(&tok_a), Some(&tid_a_str), None, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["errors"]["code"][0], "FEATURE_NOT_ENTITLED");

    // 2. Enable HR = LITE for Tenant A & Tenant B
    for tid in [&tid_a_str, &tid_b_str] {
        let (st, r) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid}/entitlements/hr"), Some(&sup_tok), None, None, Some(json!({
            "tier": "LITE", "reason": "Aktivasi HR LITE untuk uji Wave B"
        }))).await;
        assert_eq!(st, StatusCode::OK, "{r}");
    }

    // 3. Create Outlet, Dept, Position, Shift (overnight), Employee with plaintext NIK -> verify ciphertext
    let (st, out_res) = call_req(&app, "POST", "/api/v1/outlets", Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "code": "OUT-HR1", "name": "Cabang HR 1", "address": "Jl. Roti 1", "city": "Bandung"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{out_res}");
    let outlet_id = out_res["data"]["id"].as_str().unwrap().to_owned();

    let (st, dept_res) = call_req(&app, "POST", "/api/v1/hr/departments", Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "code": "PROD", "name": "Produksi"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{dept_res}");
    let dept_id = dept_res["data"]["id"].as_str().unwrap().to_owned();

    let (st, pos_res) = call_req(&app, "POST", "/api/v1/hr/positions", Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "department_id": dept_id, "code": "BAKER", "name": "Head Baker"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{pos_res}");
    let pos_id = pos_res["data"]["id"].as_str().unwrap().to_owned();

    let (st, sh_res) = call_req(&app, "POST", "/api/v1/hr/shifts", Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "code": "MALAM", "name": "Shift Malam", "start_time": "22:00:00", "end_time": "06:00:00", "crosses_midnight": true, "grace_minutes_late": 10, "break_minutes": 60
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{sh_res}");
    let shift_id = sh_res["data"]["id"].as_str().unwrap().to_owned();

    let raw_nik = "3174011203899999";
    let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();
    let (st, emp_res) = call_req(&app, "POST", "/api/v1/hr/employees", Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "home_outlet_id": outlet_id,
        "cost_center_outlet_id": outlet_id,
        "department_id": dept_id,
        "job_position_id": pos_id,
        "employee_code": "EMP-T1",
        "full_name": "Baker Rahasia",
        "joined_date": today,
        "ptkp_status": "K/1",
        "base_salary": "5500000",
        "nik": raw_nik,
        "kiosk_pin": "246810"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{emp_res}");
    let emp_id: Uuid = emp_res["data"]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(emp_res["data"]["nik_hint"], "••••9999");

    // Verify NIK is stored encrypted (BYTEA does NOT contain plaintext)
    let nik_bytes: Vec<u8> = with_tenant_tx(&pg, tid_a, uid_a, move |mut tx| async move {
        let row: (Vec<u8>,) = sqlx::query_as("SELECT nik_encrypted FROM employees WHERE id = $1")
            .bind(emp_id).fetch_one(&mut *tx).await?;
        Ok((row.0, tx))
    }).await.unwrap();
    assert!(!String::from_utf8_lossy(&nik_bytes).contains(raw_nik), "NIK MUST be encrypted");

    // Cross-tenant: Tenant B sees 0 employees
    let (st, emp_b) = call_req(&app, "GET", "/api/v1/hr/employees", Some(&tok_b), Some(&tid_b_str), None, None).await;
    assert_eq!(st, StatusCode::OK, "{emp_b}");
    assert_eq!(emp_b["data"].as_array().unwrap().len(), 0);

    // 4. Schedule & Kiosk device pairing + scope lock + selfie requirement + PIN lockout + revoke
    let (st, _) = call_req(&app, "POST", "/api/v1/hr/schedules", Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "employee_id": emp_id, "outlet_id": outlet_id, "shift_template_id": shift_id, "work_date": today
    }))).await;
    assert_eq!(st, StatusCode::OK);

    let (st, dev_res) = call_req(&app, "POST", "/api/v1/hr/kiosk-devices", Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "outlet_id": outlet_id, "device_name": "Tablet Kasir Depan"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{dev_res}");
    let dev_id = dev_res["data"]["device"]["id"].as_str().unwrap().to_owned();
    let kiosk_tok = dev_res["data"]["kiosk_token_once"].as_str().unwrap().to_owned();

    // Kiosk schedule works WITHOUT JWT and leaks ZERO PII
    let (st, ks) = call_req(&app, "GET", "/api/v1/hr/kiosk/schedule", None, None, Some(&kiosk_tok), None).await;
    assert_eq!(st, StatusCode::OK, "{ks}");
    assert_eq!(ks["data"].as_array().unwrap().len(), 1);
    assert!(ks["data"][0].get("nik_hint").is_none());
    assert!(ks["data"][0].get("base_salary").is_none());

    // Kiosk token CANNOT call backoffice or POS routes
    let (st, _) = call_req(&app, "GET", "/api/v1/hr/employees", None, Some(&tid_a_str), Some(&kiosk_tok), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = call_req(&app, "GET", "/api/v1/orders", None, Some(&tid_a_str), Some(&kiosk_tok), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Kiosk selfie upload URL & clock-in Happy Path
    let (st, su) = call_req(&app, "POST", "/api/v1/hr/kiosk/selfie-upload-url", None, None, Some(&kiosk_tok), Some(json!({
        "ext": "jpg", "mime_type": "image/jpeg"
    }))).await;
    assert_eq!(st, StatusCode::OK, "{su}");
    let selfie_id = su["data"]["asset_id"].as_str().unwrap().to_owned();

    // 5 wrong PINs -> PIN_LOCKED
    for i in 0..5 {
        let (st, _) = call_req(&app, "POST", "/api/v1/hr/kiosk/clock", None, None, Some(&kiosk_tok), Some(json!({
            "employee_id": emp_id, "action": "CLOCK_IN", "auth_method": "KIOSK_PIN", "pin_or_qr": "000000", "selfie_asset_id": selfie_id
        }))).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "attempt {i}");
    }
    let (st, locked) = call_req(&app, "POST", "/api/v1/hr/kiosk/clock", None, None, Some(&kiosk_tok), Some(json!({
        "employee_id": emp_id, "action": "CLOCK_IN", "auth_method": "KIOSK_PIN", "pin_or_qr": "246810", "selfie_asset_id": selfie_id
    }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{locked}");
    assert_eq!(locked["errors"]["code"][0], "PIN_LOCKED");

    // Reset lock via PATCH anti-silent-reset (omitting base_salary/nik preserves existing values!)
    let (st, patched) = call_req(&app, "PATCH", &format!("/api/v1/hr/employees/{emp_id}"), Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "kiosk_pin": "654321"
    }))).await;
    assert_eq!(st, StatusCode::OK, "{patched}");
    assert_eq!(patched["data"]["nik_hint"], "••••9999");
    assert_eq!(patched["data"]["base_salary"], "5500000.0000");

    let (st, clk_ok) = call_req(&app, "POST", "/api/v1/hr/kiosk/clock", None, None, Some(&kiosk_tok), Some(json!({
        "employee_id": emp_id, "action": "CLOCK_IN", "auth_method": "KIOSK_PIN", "pin_or_qr": "654321", "selfie_asset_id": selfie_id
    }))).await;
    assert_eq!(st, StatusCode::OK, "{clk_ok}");

    // Revoke kiosk device -> token immediately rejected 401
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/hr/kiosk-devices/{dev_id}/revoke"), Some(&tok_a), Some(&tid_a_str), None, None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_req(&app, "GET", "/api/v1/hr/kiosk/schedule", None, None, Some(&kiosk_tok), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 5. Downgrade HR LITE -> OFF with historical usage -> GET 200 (archive), POST 403 ARCHIVE_READ_ONLY
    let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/hr"), Some(&sup_tok), None, None, Some(json!({
        "tier": "OFF", "reason": "Uji arsip read-only HR Wave B"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, ro_get) = call_req(&app, "GET", "/api/v1/hr/employees", Some(&tok_a), Some(&tid_a_str), None, None).await;
    assert_eq!(st, StatusCode::OK, "{ro_get}");
    let (st, ro_post) = call_req(&app, "POST", "/api/v1/hr/departments", Some(&tok_a), Some(&tid_a_str), None, Some(json!({
        "code": "NEWD", "name": "Harus Ditolak"
    }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{ro_post}");
    assert_eq!(ro_post["errors"]["code"][0], "ARCHIVE_READ_ONLY");

    // 6. Dynamic full cleanup via MIGRATION_DATABASE_URL so app pool stays strictly non-superuser RLS
    let tid_b: Uuid = tid_b_str.parse().unwrap();
    let uid_b: Uuid = reg_b["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();
    let tenant_ids = vec![tid_a, tid_b];
    let cleanup_url = env::var("MIGRATION_DATABASE_URL")
        .expect("MIGRATION_DATABASE_URL required for test cleanup");
    let cleanup_pg = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&cleanup_url)
        .await
        .expect("cleanup pg");
    let tables: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT tc.table_name::text \
         FROM information_schema.table_constraints tc \
         JOIN information_schema.key_column_usage kcu USING (constraint_name, table_schema) \
         JOIN information_schema.constraint_column_usage ccu USING (constraint_name, table_schema) \
         WHERE tc.table_schema='public' AND tc.constraint_type='FOREIGN KEY' \
           AND ccu.table_name='tenants' AND kcu.column_name='tenant_id'",
    )
    .fetch_all(&cleanup_pg)
    .await
    .unwrap();
    for _pass in 0..12 {
        let mut deleted_any = false;
        for (tbl,) in &tables {
            let stmt = format!("DELETE FROM \"{tbl}\" WHERE tenant_id = ANY($1)");
            if let Ok(res) = sqlx::query(&stmt).bind(&tenant_ids).execute(&cleanup_pg).await {
                if res.rows_affected() > 0 {
                    deleted_any = true;
                }
            }
        }
        if !deleted_any {
            break;
        }
    }
    sqlx::query("DELETE FROM tenants WHERE id = ANY($1)")
        .bind(&tenant_ids)
        .execute(&cleanup_pg)
        .await
        .unwrap();
    for u in [uid_a, uid_b, admin_id] {
        sqlx::query("DELETE FROM privacy_consents WHERE user_id = $1").bind(u).execute(&cleanup_pg).await.unwrap();
        sqlx::query("DELETE FROM refresh_tokens WHERE user_id = $1").bind(u).execute(&cleanup_pg).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&cleanup_pg).await.unwrap();
    }
}
