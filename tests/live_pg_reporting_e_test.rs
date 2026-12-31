use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::with_auth_tx;
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::worker::report_jobs::process_pending_report_exports;
use craftelist_api::{build_router, AppState};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

async fn setup() -> (Router, PgPool, S3Signer, String) {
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
    let router = build_router(AppState { config: cfg, pg: pg.clone(), redis, s3: s3.clone() }).unwrap();
    (router, pg, s3, jwt_secret)
}

async fn call_raw(app: &Router, method: &str, uri: &str, bearer: Option<&str>, tenant_id: Option<&str>, body: Option<Value>) -> (StatusCode, Vec<u8>) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = bearer { b = b.header("authorization", format!("Bearer {t}")); }
    if let Some(tid) = tenant_id { b = b.header("x-tenant-id", tid); }
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    (st, bytes.to_vec())
}

async fn call_req(app: &Router, method: &str, uri: &str, bearer: Option<&str>, tenant_id: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let (st, bytes) = call_raw(app, method, uri, bearer, tenant_id, body).await;
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_pg_reporting_hub_starter_growth_pdf_worker_and_isolation() {
    let (app, pg, s3, jwt_secret) = setup().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];

    let admin_id = Uuid::now_v7();
    let sup_email = format!("repesup-{suffix}@example.test");
    with_auth_tx(&pg, move |mut tx| async move {
        sqlx::query("INSERT INTO users (id, email, password_hash, full_name, platform_role) VALUES ($1,$2,'unused','Rep-E Sup','SUPERADMIN'::platform_role)")
            .bind(admin_id).bind(&sup_email).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await.unwrap();
    let sup_tok = issue_access_token(&jwt_secret, admin_id, &format!("repesup-{suffix}@example.test"), true, 15).unwrap();

    let (st, reg_a) = call_req(&app, "POST", "/api/v1/auth/register", None, None, Some(json!({
        "email": format!("repea-{suffix}@example.test"), "password": "Password123!",
        "full_name": "Rep-E A", "business_name": "Bakery Rep A", "business_slug": format!("repea-{suffix}"), "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a_str = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_a: Uuid = tid_a_str.parse().unwrap();
    let uid_a: Uuid = reg_a["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    let (st, reg_b) = call_req(&app, "POST", "/api/v1/auth/register", None, None, Some(json!({
        "email": format!("repeb-{suffix}@example.test"), "password": "Password123!",
        "full_name": "Rep-E B", "business_name": "Bakery Rep B", "business_slug": format!("repeb-{suffix}"), "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b_str = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_b: Uuid = tid_b_str.parse().unwrap();
    let uid_b: Uuid = reg_b["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    let today = Utc::now().date_naive();
    let from30 = today - Duration::days(29);
    let from120 = today - Duration::days(120);

    // 1. STARTER / LITE: CSV & XLSX synchronous work (zero regression), PDF & >90d & enterprise blocked
    let (st, csv_job) = call_req(&app, "POST", "/api/v1/exports", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "report_type": "SALES_SUMMARY", "export_format": "CSV",
        "date_from": from30.to_string(), "date_to": today.to_string()
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{csv_job}");
    let csv_id = csv_job["data"]["id"].as_str().unwrap().to_owned();
    let (st, csv_bytes) = call_raw(&app, "GET", &format!("/api/v1/exports/{csv_id}/download"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(csv_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));

    let (st, xlsx_job) = call_req(&app, "POST", "/api/v1/exports", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "report_type": "SALES_SUMMARY", "export_format": "XLSX",
        "date_from": from30.to_string(), "date_to": today.to_string()
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{xlsx_job}");
    let xlsx_id = xlsx_job["data"]["id"].as_str().unwrap().to_owned();
    let (st, xlsx_bytes) = call_raw(&app, "GET", &format!("/api/v1/exports/{xlsx_id}/download"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(xlsx_bytes.starts_with(b"PK\x03\x04"));

    let (st, over90) = call_req(&app, "POST", "/api/v1/exports", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "report_type": "SALES_SUMMARY", "export_format": "CSV",
        "date_from": from120.to_string(), "date_to": today.to_string()
    }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{over90}");

    let (st, pdf_denied) = call_req(&app, "POST", "/api/v1/exports", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "report_type": "SALES_SUMMARY", "export_format": "PDF",
        "date_from": from30.to_string(), "date_to": today.to_string()
    }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{pdf_denied}");
    assert_eq!(pdf_denied["errors"]["code"][0], "FEATURE_NOT_ENTITLED");

    // 2. GROWTH: reporting=FULL, hr=LITE, finance=LITE -> HR report has payroll_included=false
    for (m, t) in [("reporting", "FULL"), ("hr", "LITE"), ("finance", "LITE")] {
        let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/{m}"), Some(&sup_tok), None, Some(json!({
            "tier": t, "reason": "Uji GROWTH Reporting Hub"
        }))).await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, hr_lite) = call_req(&app, "GET", "/api/v1/reports/hr", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{hr_lite}");
    assert_eq!(hr_lite["data"]["payroll_included"], false);

    let (st, gl_denied) = call_req(&app, "POST", "/api/v1/exports", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "report_type": "GL_TRIAL_BALANCE", "export_format": "CSV",
        "date_from": from30.to_string(), "date_to": today.to_string()
    }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{gl_denied}");

    // 3. Upgrade hr & finance -> FULL -> refresh rollups + PDF async worker + signed URL <= 300s
    for m in ["hr", "finance"] {
        let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/{m}"), Some(&sup_tok), None, Some(json!({
            "tier": "FULL", "reason": "Uji ENTERPRISE Reporting Hub"
        }))).await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, ref_res) = call_req(&app, "POST", &format!("/api/v1/reports/rollups/refresh?date_from={from30}&date_to={today}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{ref_res}");
    assert_eq!(ref_res["data"]["refreshed_days"], 30);

    let (st, pdf_job) = call_req(&app, "POST", "/api/v1/exports", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "report_type": "SALES_SUMMARY", "export_format": "PDF",
        "date_from": from120.to_string(), "date_to": today.to_string()
    }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{pdf_job}");
    let pdf_id = pdf_job["data"]["id"].as_str().unwrap().to_owned();
    let processed = process_pending_report_exports(&pg, &s3).await.unwrap();
    assert!(processed >= 1);

    let (st, signed) = call_req(&app, "GET", &format!("/api/v1/exports/{pdf_id}/signed-url"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{signed}");
    assert!(signed["data"]["expires_in_seconds"].as_u64().unwrap() <= 300);

    // 4. Safe-link report schedule CRUD
    let (st, sched) = call_req(&app, "POST", "/api/v1/reports/schedules", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "report_type": "SALES_SUMMARY", "export_format": "PDF", "cadence": "WEEKLY",
        "channel": "EMAIL", "recipient_target": format!("repea-{suffix}@example.test")
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{sched}");
    let sid = sched["data"]["id"].as_str().unwrap().to_owned();

    // 5. Cross-tenant isolation: Tenant B (upgraded reporting=FULL) sees 0 schedules & 0 exports of A
    let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_b}/entitlements/reporting"), Some(&sup_tok), None, Some(json!({
        "tier": "FULL", "reason": "Uji isolasi tenant B"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, b_sched) = call_req(&app, "GET", "/api/v1/reports/schedules", Some(&tok_b), Some(&tid_b_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b_sched["data"].as_array().unwrap().len(), 0);
    let (st, b_exp) = call_req(&app, "GET", "/api/v1/exports", Some(&tok_b), Some(&tid_b_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b_exp["data"].as_array().unwrap().len(), 0);

    // 6. SP-04: Expired subscription retains read-only reports & CSV export
    let cleanup_url = env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let cleanup_pg = PgPoolOptions::new().max_connections(2).connect(&cleanup_url).await.unwrap();
    sqlx::query("UPDATE tenant_subscriptions SET status = 'EXPIRED'::subscription_status WHERE tenant_id = $1")
        .bind(tid_a).execute(&cleanup_pg).await.unwrap();
    let (st, exp_sales) = call_req(&app, "GET", "/api/v1/reports/sales", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{exp_sales}");
    let (st, _) = call_req(&app, "DELETE", &format!("/api/v1/reports/schedules/{sid}"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);

    // 7. Atomic cleanup via MIGRATION_DATABASE_URL
    let tenant_ids = vec![tid_a, tid_b];
    let mut tx = cleanup_pg.begin().await.unwrap();
    for stmt in [
        "DELETE FROM report_schedules WHERE tenant_id = ANY($1)",
        "DELETE FROM daily_metric_rollups WHERE tenant_id = ANY($1)",
        "DELETE FROM data_export_jobs WHERE tenant_id = ANY($1)",
        "DELETE FROM private_assets WHERE tenant_id = ANY($1)",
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
    for u in [uid_a, uid_b, admin_id] {
        sqlx::query("DELETE FROM privacy_consents WHERE user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM refresh_tokens WHERE user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM security_audit_logs WHERE actor_user_id = $1").bind(u).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(u).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}
