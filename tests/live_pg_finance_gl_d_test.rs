use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::Utc;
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

#[tokio::test]
async fn live_pg_finance_gl_cutover_pribadi_block_trigger_and_settlement() {
    let (app, pg, jwt_secret) = setup().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];

    let admin_id = Uuid::now_v7();
    let sup_email = format!("gldsup-{suffix}@example.test");
    with_auth_tx(&pg, move |mut tx| async move {
        sqlx::query("INSERT INTO users (id, email, password_hash, full_name, platform_role) VALUES ($1,$2,'unused','GL-D Sup','SUPERADMIN'::platform_role)")
            .bind(admin_id).bind(&sup_email).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await.unwrap();
    let sup_tok = issue_access_token(&jwt_secret, admin_id, &format!("gldsup-{suffix}@example.test"), true, 15).unwrap();

    let (st, reg_a) = call_req(&app, "POST", "/api/v1/auth/register", None, None, Some(json!({
        "email": format!("glda-{suffix}@example.test"), "password": "Password123!",
        "full_name": "GL-D A", "business_name": "Bakery GL A", "business_slug": format!("glda-{suffix}"), "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a_str = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_a: Uuid = tid_a_str.parse().unwrap();
    let uid_a: Uuid = reg_a["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    let (st, reg_b) = call_req(&app, "POST", "/api/v1/auth/register", None, None, Some(json!({
        "email": format!("gldb-{suffix}@example.test"), "password": "Password123!",
        "full_name": "GL-D B", "business_name": "Bakery GL B", "business_slug": format!("gldb-{suffix}"), "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b_str = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();
    let tid_b: Uuid = tid_b_str.parse().unwrap();
    let uid_b: Uuid = reg_b["data"]["user"]["user_id"].as_str().unwrap().parse().unwrap();

    // 1. LITE blocks GL endpoints
    let (st, denied) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["errors"]["code"][0], "FEATURE_NOT_ENTITLED");

    // 2. Upgrade Tenant A & B to finance=FULL
    for tid in [tid_a, tid_b] {
        let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid}/entitlements/finance"), Some(&sup_tok), None, Some(json!({
            "tier": "FULL",
            "config_json": { "allow_gl": true, "allow_b2b_ar": true, "allow_gateway_reconciliation": true, "allow_capex_depreciation": true, "allow_year_end_closing": true },
            "reason": "Aktifkan Finance FULL Wave D"
        }))).await;
        assert_eq!(st, StatusCode::OK);
    }

    // 3. Provision default bakery CoA & 18 mapping rules
    let (st, prov) = call_req(&app, "POST", "/api/v1/finance/gl/provision", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{prov}");
    assert_eq!(prov["data"]["accounts_count"], 22);
    let (st, maps) = call_req(&app, "GET", "/api/v1/finance/gl/mappings", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(maps["data"].as_array().unwrap().len(), 18);

    let (st, coa) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    let find_acc = |code: &str| {
        coa["data"].as_array().unwrap().iter().find(|a| a["code"] == code).unwrap()["id"].as_str().unwrap().to_owned()
    };
    let cash_id = find_acc("1100");
    let rev_id = find_acc("4100");

    // 4. Cutover starts PENDING_CUTOVER -> activate cutover -> ACTIVE
    let (st, cut0) = call_req(&app, "GET", "/api/v1/finance/gl/cutover", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cut0["data"]["gl_cutover_status"], "PENDING_CUTOVER");

    let today = Utc::now().date_naive();
    let (st, cut_res) = call_req(&app, "POST", "/api/v1/finance/gl/cutover", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "period_year": today.format("%Y").to_string().parse::<i32>().unwrap(),
        "period_month": today.format("%m").to_string().parse::<i32>().unwrap(),
        "cutover_date": today.to_string(),
        "opening_cash_balance": "15000000",
        "idempotency_key": format!("cut-{suffix}")
    }))).await;
    assert_eq!(st, StatusCode::OK, "{cut_res}");

    // 5. PRIBADI strictly blocked from GL (403 PRIBADI_GL_FORBIDDEN)
    let (st, prib) = call_req(&app, "POST", "/api/v1/finance/gl/journals", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "entry_date": today.to_string(), "entry_source": "PRIBADI",
        "description": "Belanja rumah tangga owner", "post_immediately": true, "idempotency_key": format!("prb-{suffix}"),
        "lines": [
            { "account_id": cash_id, "debit": "50000", "credit": "0" },
            { "account_id": rev_id, "debit": "0", "credit": "50000" }
        ]
    }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{prib}");
    assert_eq!(prib["errors"]["code"][0], "PRIBADI_GL_FORBIDDEN");

    // 6. Unbalanced journal rejected (422)
    let (st, _) = call_req(&app, "POST", "/api/v1/finance/gl/journals", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "entry_date": today.to_string(), "entry_source": "MANUAL",
        "description": "Tak seimbang", "post_immediately": true, "idempotency_key": format!("unb-{suffix}"),
        "lines": [
            { "account_id": cash_id, "debit": "50000", "credit": "0" },
            { "account_id": rev_id, "debit": "0", "credit": "49000" }
        ]
    }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 7. Balanced journal POSTED -> reverse (append-only)
    let (st, je) = call_req(&app, "POST", "/api/v1/finance/gl/journals", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "entry_date": today.to_string(), "entry_source": "MANUAL",
        "description": "Penjualan manual terverifikasi", "post_immediately": true, "idempotency_key": format!("ok-{suffix}"),
        "lines": [
            { "account_id": cash_id, "debit": "250000", "credit": "0" },
            { "account_id": rev_id, "debit": "0", "credit": "250000" }
        ]
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{je}");
    let je_id = je["data"]["id"].as_str().unwrap().to_owned();
    let (st, rev) = call_req(&app, "POST", &format!("/api/v1/finance/gl/journals/{je_id}/reverse"), Some(&tok_a), Some(&tid_a_str), Some(json!({
        "reason": "Koreksi nominal uji live GL"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{rev}");

    // 8. Gateway settlement with positive payment + negative refund + variance auto-journaled
    let (st, set) = call_req(&app, "POST", "/api/v1/finance/reconciliation/settlements", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "provider": "MIDTRANS", "payout_date": today.to_string(), "bank_reference": format!("REF-{suffix}"),
        "net_received": "396100", "idempotency_key": format!("st-{suffix}"),
        "items": [
            { "item_kind": "PAYMENT", "gross_amount": "500000", "fee_amount": "3500", "ppn_fee_amount": "385" },
            { "item_kind": "REFUND", "gross_amount": "-100000", "fee_amount": "0", "ppn_fee_amount": "0" }
        ]
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{set}");

    // Cross-tenant: Tenant B sees 0 accounts & 0 journals
    let (st, b_coa) = call_req(&app, "GET", "/api/v1/finance/gl/coa", Some(&tok_b), Some(&tid_b_str), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b_coa["data"].as_array().unwrap().len(), 0);

    // 9. Close fiscal period -> posting in closed period blocked 409 PERIOD_CLOSED
    let (st, periods) = call_req(&app, "GET", "/api/v1/finance/gl/periods", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    let pid = periods["data"][0]["id"].as_str().unwrap().to_owned();
    let (st, _) = call_req(&app, "POST", &format!("/api/v1/finance/gl/periods/{pid}/close"), Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, cls_err) = call_req(&app, "POST", "/api/v1/finance/gl/journals", Some(&tok_a), Some(&tid_a_str), Some(json!({
        "entry_date": today.to_string(), "entry_source": "MANUAL",
        "description": "Harus ditolak", "post_immediately": true, "idempotency_key": format!("cls-{suffix}"),
        "lines": [
            { "account_id": cash_id, "debit": "1000", "credit": "0" },
            { "account_id": rev_id, "debit": "0", "credit": "1000" }
        ]
    }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{cls_err}");
    assert_eq!(cls_err["errors"]["code"][0], "PERIOD_CLOSED");

    // 10. Downgrade finance FULL -> LITE preserves GET 200 & blocks POST 403 ARCHIVE_READ_ONLY
    let (st, _) = call_req(&app, "PUT", &format!("/api/v1/platform/tenants/{tid_a}/entitlements/finance"), Some(&sup_tok), None, Some(json!({
        "tier": "LITE", "reason": "Uji arsip read-only Finance FULL"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, ro_get) = call_req(&app, "GET", "/api/v1/finance/gl/trial-balance", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::OK, "{ro_get}");
    assert!(ro_get["data"]["rows"].is_array(), "{ro_get}");
    assert!(ro_get["data"]["summary"]["is_balanced"].as_bool().unwrap_or(false), "{ro_get}");
    let (st, ro_post) = call_req(&app, "POST", "/api/v1/finance/gl/provision", Some(&tok_a), Some(&tid_a_str), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{ro_post}");
    assert_eq!(ro_post["errors"]["code"][0], "ARCHIVE_READ_ONLY");

    // 11. Atomic cleanup via MIGRATION_DATABASE_URL (SET LOCAL auto-reverts at COMMIT/ROLLBACK)
    let cleanup_url = env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let cleanup_pg = PgPoolOptions::new().max_connections(2).connect(&cleanup_url).await.unwrap();
    let tenant_ids = vec![tid_a, tid_b];
    let mut tx = cleanup_pg.begin().await.unwrap();
    sqlx::query("SET LOCAL session_replication_role = 'replica'").execute(&mut *tx).await.unwrap();
    for stmt in [
        "DELETE FROM gateway_settlement_items WHERE tenant_id = ANY($1)",
        "DELETE FROM gateway_settlements WHERE tenant_id = ANY($1)",
        "DELETE FROM recurring_expenses WHERE tenant_id = ANY($1)",
        "DELETE FROM customer_receivables WHERE tenant_id = ANY($1)",
        "DELETE FROM asset_depreciation_runs WHERE tenant_id = ANY($1)",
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
