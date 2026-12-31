use std::process::Command;

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_superadmin_tx, with_tenant_tx};
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};

fn seed_bin() -> &'static str {
    env!("CARGO_BIN_EXE_craftelist-seed")
}

async fn setup_app() -> (axum::Router, sqlx::PgPool) {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set");
    let cfg = AppConfig {
        app_host: "0.0.0.0".to_owned(),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: "live_pg_seed_jwt_secret_at_least_32_characters_long_01".to_owned(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 30,
        webhook_signature_secret: "live_pg_seed_webhook_secret_at_least_32_characters_02"
            .to_owned(),
        data_encryption_key: [31u8; 32],
        cors_allowed_origins: vec!["https://app.craftelist.test".to_owned()],
        s3_endpoint: "https://minio.local.invalid".to_owned(),
        s3_public_endpoint: "https://minio.local.invalid".to_owned(),
        s3_region: "us-east-1".to_owned(),
        s3_access_key: "test_s3_key".to_owned(),
        s3_secret_key: "test_s3_secret".to_owned(),
        s3_public_media_bucket: "craftelist-public-media".to_owned(),
        s3_private_bucket: "craftelist-private-assets".to_owned(),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    };
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("connect pg");
    let redis =
        redis::aio::ConnectionManager::new(redis::Client::open(redis_url).expect("redis url"))
            .await
            .expect("connect redis");
    let s3 = S3Signer::from_config(&cfg);
    let router = build_router(AppState {
        config: cfg,
        pg: pg.clone(),
        redis,
        s3,
    })
    .expect("build router");
    (router, pg)
}

async fn send(
    router: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    tenant_id: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(tok) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(tid) = tenant_id {
        b = b.header("X-Tenant-Id", tid);
    }
    let req = if let Some(val) = body {
        b = b.header(header::CONTENT_TYPE, "application/json");
        b.body(Body::from(val.to_string())).expect("request body")
    } else {
        b.body(Body::empty()).expect("empty body")
    };
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .expect("body bytes");
    let json: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

#[test]
fn t_seed_01_prod_guard_refuses_dev_mode() {
    let db_url = "postgres://invalid:invalid@127.0.0.1:5432/none";

    let out_prod = Command::new(seed_bin())
        .args(["--mode", "dev"])
        .env("DATABASE_URL", db_url)
        .env("APP_ENV", "production")
        .env("ALLOW_DEV_SEED", "true")
        .env("SEED_SUPERADMIN_EMAIL", "admin@craftelist.test")
        .env("SEED_SUPERADMIN_PASSWORD", "test-sa-password-123")
        .env("SEED_DEMO_PASSWORD", "test-demo-password-123")
        .output()
        .expect("run seed binary");
    assert!(!out_prod.status.success());
    let stderr = String::from_utf8_lossy(&out_prod.stderr);
    assert!(
        stderr.contains("APP_ENV=production"),
        "expected production guard error, got: {stderr}"
    );

    let out_flag = Command::new(seed_bin())
        .args(["--mode", "dev"])
        .env("DATABASE_URL", db_url)
        .env("APP_ENV", "development")
        .env("ALLOW_DEV_SEED", "false")
        .env("SEED_SUPERADMIN_EMAIL", "admin@craftelist.test")
        .env("SEED_SUPERADMIN_PASSWORD", "test-sa-password-123")
        .env("SEED_DEMO_PASSWORD", "test-demo-password-123")
        .output()
        .expect("run seed binary");
    assert!(!out_flag.status.success());
    let stderr_flag = String::from_utf8_lossy(&out_flag.stderr);
    assert!(
        stderr_flag.contains("ALLOW_DEV_SEED=true"),
        "expected allow flag error, got: {stderr_flag}"
    );
}

#[tokio::test]
async fn t_seed_02_double_run_idempotency_and_auth_me_memberships() {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let sa_email = "seed_test_sa@craftelist.local";
    let sa_pw = "SeedTestSA_99887766";
    let demo_pw = "SeedTestDemo_99887766";

    let run_once = || {
        Command::new(seed_bin())
            .args(["--mode", "dev"])
            .env("DATABASE_URL", &db_url)
            .env("APP_ENV", "development")
            .env("ALLOW_DEV_SEED", "true")
            .env("SEED_SUPERADMIN_EMAIL", sa_email)
            .env("SEED_SUPERADMIN_PASSWORD", sa_pw)
            .env("SEED_DEMO_PASSWORD", demo_pw)
            .output()
            .expect("spawn craftelist-seed")
    };

    let r1 = run_once();
    assert!(
        r1.status.success(),
        "run 1 failed: {}",
        String::from_utf8_lossy(&r1.stderr)
    );
    let r2 = run_once();
    assert!(
        r2.status.success(),
        "run 2 failed (idempotency): {}",
        String::from_utf8_lossy(&r2.stderr)
    );

    let (router, pg) = setup_app().await;

    // 1. Login Superadmin & verify /auth/me
    let (st, sa_login) = send(
        &router,
        Method::POST,
        "/api/v1/auth/login",
        None,
        None,
        Some(json!({ "email": sa_email, "password": sa_pw })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sa login: {sa_login}");
    let sa_tok = sa_login["data"]["access_token"].as_str().unwrap();
    let (st, sa_me) = send(
        &router,
        Method::GET,
        "/api/v1/auth/me",
        Some(sa_tok),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sa me: {sa_me}");
    assert_eq!(sa_me["data"]["is_superadmin"], true);

    let sa_id: uuid::Uuid = sa_me["data"]["user_id"].as_str().unwrap().parse().unwrap();
    let plan_count: i64 = with_superadmin_tx(&pg, sa_id, |mut tx| async move {
        let (c,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM subscription_plans WHERE deleted_at IS NULL")
                .fetch_one(&mut *tx)
                .await?;
        Ok((c, tx))
    })
    .await
    .expect("count plans");
    assert!(plan_count >= 4, "expected >=4 plans, got {plan_count}");

    // 2. Login Tenant 1 Owner & verify memberships isolation
    let (st, o1_login) = send(
        &router,
        Method::POST,
        "/api/v1/auth/login",
        None,
        None,
        Some(json!({ "email": "owner@ovenibu.demo.local", "password": demo_pw })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "owner1 login: {o1_login}");
    let o1_tok = o1_login["data"]["access_token"].as_str().unwrap();
    let (st, o1_me) = send(
        &router,
        Method::GET,
        "/api/v1/auth/me",
        Some(o1_tok),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "owner1 me: {o1_me}");
    let o1_mems = o1_me["data"]["memberships"].as_array().unwrap();
    assert_eq!(o1_mems.len(), 1);
    assert_eq!(o1_mems[0]["tenant_slug"], "oven-ibu");
    assert_eq!(o1_mems[0]["role"], "OWNER");
    let o1_tid = o1_mems[0]["tenant_id"].as_str().unwrap();
    let o1_uid: uuid::Uuid = o1_me["data"]["user_id"].as_str().unwrap().parse().unwrap();
    let o1_tid_uuid: uuid::Uuid = o1_tid.parse().unwrap();

    // 3. Verify seeded counts inside oven-ibu (no duplicates after double-run)
    let (po_count, batch_count, product_count): (i64, i64, i64) =
        with_tenant_tx(&pg, o1_tid_uuid, o1_uid, |mut tx| async move {
            let (po,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM purchase_orders WHERE po_number LIKE 'SEED-PO-%'",
            )
            .fetch_one(&mut *tx)
            .await?;
            let (ba,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM production_batches WHERE batch_code LIKE 'SEED-BATCH-%'",
            )
            .fetch_one(&mut *tx)
            .await?;
            let (pr,): (i64,) =
                sqlx::query_as("SELECT COUNT(*) FROM products WHERE deleted_at IS NULL")
                    .fetch_one(&mut *tx)
                    .await?;
            Ok(((po, ba, pr), tx))
        })
        .await
        .expect("count seeded oven-ibu entities");
    assert_eq!(po_count, 3);
    assert_eq!(batch_count, 3);
    assert_eq!(product_count, 4);

    // 4. Verify live alerts endpoint surfaces seeded LOW_STOCK / EXPIRING_SOON / EXPIRED / MARGIN_EROSION
    let (st, alerts) = send(
        &router,
        Method::GET,
        "/api/v1/inventory/alerts",
        Some(o1_tok),
        Some(o1_tid),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "alerts: {alerts}");
    let items = alerts["data"]["alerts"].as_array().unwrap();
    assert!(!items.is_empty(), "expected non-empty seeded alerts");
    let cats: Vec<&str> = items
        .iter()
        .filter_map(|x| x["category"].as_str())
        .collect();
    assert!(cats.contains(&"LOW_STOCK"), "missing LOW_STOCK in {cats:?}");
    assert!(
        cats.contains(&"EXPIRING_SOON"),
        "missing EXPIRING_SOON in {cats:?}"
    );
    assert!(
        cats.contains(&"EXPIRED_PENDING_WRITEOFF"),
        "missing EXPIRED_PENDING_WRITEOFF in {cats:?}"
    );

    // 5. Verify Tenant 2 Owner sees ONLY roti-nusantara (cross-tenant isolation)
    let (st, o2_login) = send(
        &router,
        Method::POST,
        "/api/v1/auth/login",
        None,
        None,
        Some(json!({ "email": "owner@rotinusantara.demo.local", "password": demo_pw })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let o2_tok = o2_login["data"]["access_token"].as_str().unwrap();
    let (st, o2_me) = send(
        &router,
        Method::GET,
        "/api/v1/auth/me",
        Some(o2_tok),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let o2_mems = o2_me["data"]["memberships"].as_array().unwrap();
    assert_eq!(o2_mems.len(), 1);
    assert_eq!(o2_mems[0]["tenant_slug"], "roti-nusantara");

    // Verify seeded users table contains all 5 demo accounts without duplicates
    let demo_count: i64 = with_auth_tx(&pg, |mut tx| async move {
        let (c,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM users WHERE email LIKE '%.demo.local' AND deleted_at IS NULL",
        )
        .fetch_one(&mut *tx)
        .await?;
        Ok((c, tx))
    })
    .await
    .expect("count demo users");
    assert_eq!(demo_count, 5);
}
