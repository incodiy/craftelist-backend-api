use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use craftelist_api::config::AppConfig;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256, Sha512};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

async fn setup_app() -> Router {
    let db_url = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis_url = env::var("REDIS_URL").expect("REDIS_URL required");
    let cfg = AppConfig {
        app_host: env::var("APP_HOST").unwrap_or_else(|_| "0.0.0.0".to_owned()),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: env::var("JWT_SECRET").expect("JWT_SECRET required"),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: env::var("WEBHOOK_SIGNATURE_SECRET")
            .unwrap_or_else(|_| "test-webhook-secret-32-chars-min!".to_owned()),
        data_encryption_key: [55u8; 32],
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
    build_router(AppState { config: cfg, pg, redis, s3 }).expect("router")
}

async fn call_req(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    tenant: Option<&str>,
    extra_hdr: Option<(&str, &str)>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    if let Some(tid) = tenant {
        b = b.header("X-Tenant-Id", tid);
    }
    if let Some((hk, hv)) = extra_hdr {
        b = b.header(hk, hv);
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
async fn live_pg_payment_gateway_6_slots_and_native_webhooks() {
    let app = setup_app().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];
    let slug_a = format!("pgw-a-{suffix}");
    let slug_b = format!("pgw-b-{suffix}");

    let (st, reg_a) = call_req(&app, "POST", "/api/v1/auth/register", None, None, None, Some(json!({
        "email": format!("{slug_a}@example.test"),
        "password": "Password123!",
        "full_name": "Owner PGW A",
        "business_name": "Bakery PGW A",
        "business_slug": slug_a,
        "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_a = reg_a["data"]["tenant_id"].as_str().unwrap().to_owned();

    let (st, reg_b) = call_req(&app, "POST", "/api/v1/auth/register", None, None, None, Some(json!({
        "email": format!("{slug_b}@example.test"),
        "password": "Password123!",
        "full_name": "Owner PGW B",
        "business_name": "Bakery PGW B",
        "business_slug": slug_b,
        "privacy_consent_accepted": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"].as_str().unwrap().to_owned();
    let tid_b = reg_b["data"]["tenant_id"].as_str().unwrap().to_owned();

    // 1. Overview returns all 6 slots (MIDTRANS/XENDIT/ESPAY x SANDBOX/PRODUCTION).
    let (st, ov) = call_req(&app, "GET", "/api/v1/settings/payment-gateway/overview", Some(&tok_a), Some(&tid_a), None, None).await;
    assert_eq!(st, StatusCode::OK, "{ov}");
    assert_eq!(ov["data"]["slots"].as_array().unwrap().len(), 6);

    // 2. Prefix guard rejects Production Midtrans key saved into Sandbox slot.
    let (st, bad_pref) = call_req(&app, "PUT", "/api/v1/settings/payment-gateway/slots/MIDTRANS/SANDBOX", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "is_enabled": true,
        "public_client_key": "Mid-client-wrong-env",
        "api_key": "Mid-server-wrong-env"
    }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{bad_pref}");

    // 3. Save Midtrans SANDBOX & PRODUCTION separately (zero overwrite!).
    let mid_sb_key = "SB-Mid-server-testkey1234";
    let (st, s_sb) = call_req(&app, "PUT", "/api/v1/settings/payment-gateway/slots/MIDTRANS/SANDBOX", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "is_enabled": true,
        "set_as_primary": true,
        "checkout_mode": "CORE_API",
        "merchant_id": "M123456",
        "public_client_key": "SB-Mid-client-abc12345",
        "api_key": mid_sb_key,
        "fee_bearer": "CUSTOMER",
        "fee_tax_rate_percent": "11",
        "expiry_minutes": 1440,
        "auto_confirm_order": true,
        "channels": [{ "channel_code": "QRIS", "is_enabled": true, "fee_mode": "PERCENT", "flat_fee_amount": "0", "percent_fee_rate": "0.7", "include_ppn": false }]
    }))).await;
    assert_eq!(st, StatusCode::OK, "{s_sb}");
    let mid_sb_tok = s_sb["data"]["webhook_once"]["webhook_token"].as_str().unwrap().to_owned();

    let (st, s_prod) = call_req(&app, "PUT", "/api/v1/settings/payment-gateway/slots/MIDTRANS/PRODUCTION", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "is_enabled": true,
        "public_client_key": "Mid-client-prod9999",
        "api_key": "Mid-server-prodkey9999"
    }))).await;
    assert_eq!(st, StatusCode::OK, "{s_prod}");

    // 4. Anti-silent-reset: update Sandbox expiry without re-sending api_key preserves secret!
    let (st, upd) = call_req(&app, "PUT", "/api/v1/settings/payment-gateway/slots/MIDTRANS/SANDBOX", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "is_enabled": true,
        "expiry_minutes": 720
    }))).await;
    assert_eq!(st, StatusCode::OK, "{upd}");
    let (st, ov2) = call_req(&app, "GET", "/api/v1/settings/payment-gateway/overview", Some(&tok_a), Some(&tid_a), None, None).await;
    assert_eq!(st, StatusCode::OK, "{ov2}");
    let sb_slot = ov2["data"]["slots"].as_array().unwrap().iter().find(|s| s["provider"] == "MIDTRANS" && s["environment"] == "SANDBOX").unwrap();
    let pr_slot = ov2["data"]["slots"].as_array().unwrap().iter().find(|s| s["provider"] == "MIDTRANS" && s["environment"] == "PRODUCTION").unwrap();
    assert_eq!(sb_slot["has_api_key"], true);
    assert_eq!(sb_slot["api_key_hint"], "••••1234");
    assert_eq!(sb_slot["expiry_minutes"], 720);
    assert_eq!(pr_slot["has_api_key"], true);
    assert_eq!(pr_slot["api_key_hint"], "••••9999");

    // 5. Server-authoritative fee simulation matches exact reference vector (Rp 3.525 for QRIS 0.7% no PPN).
    let (st, sim) = call_req(&app, "POST", "/api/v1/settings/payment-gateway/simulate-fee", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "net_order_amount": "500000",
        "fee_mode": "PERCENT",
        "flat_fee_amount": "0",
        "percent_fee_rate": "0.7",
        "include_ppn": false,
        "tax_rate_percent": "11",
        "fee_bearer": "CUSTOMER"
    }))).await;
    assert_eq!(st, StatusCode::OK, "{sim}");
    assert_eq!(sim["data"]["total_gateway_fee"], "3525");

    // 6. Save Xendit SANDBOX & verify native x-callback-token rejects wrong token with 401 and logs it.
    let (st, xs) = call_req(&app, "PUT", "/api/v1/settings/payment-gateway/slots/XENDIT/SANDBOX", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "is_enabled": true,
        "api_key": "xnd_development_secret1234",
        "webhook_secret": "xendit-cb-tok-valid-999"
    }))).await;
    assert_eq!(st, StatusCode::OK, "{xs}");
    let x_tok = xs["data"]["webhook_once"]["webhook_token"].as_str().unwrap().to_owned();
    let (st, x_bad) = call_req(&app, "POST", &format!("/api/v1/webhooks/tenants/{x_tok}/xendit"), None, None, Some(("x-callback-token", "wrong-tok")), Some(json!({
        "external_id": "ORD-NONE", "status": "PAID", "amount": 50000
    }))).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "{x_bad}");

    // 7. Native Midtrans SHA-512 valid signature accepted (order absent -> logged cleanly, 200).
    let sig_in = format!("ORD-MISSING-0120050000.00{mid_sb_key}");
    let sig_hex = hex::encode(Sha512::digest(sig_in.as_bytes()));
    let (st, m_ok) = call_req(&app, "POST", &format!("/api/v1/webhooks/tenants/{mid_sb_tok}/midtrans"), None, None, None, Some(json!({
        "order_id": "ORD-MISSING-01",
        "status_code": "200",
        "gross_amount": "50000.00",
        "signature_key": sig_hex,
        "transaction_status": "settlement",
        "payment_type": "qris"
    }))).await;
    assert_eq!(st, StatusCode::OK, "{m_ok}");

    // 8. Save Espay SANDBOX & verify native SHA-256 inquiry callback.
    let (st, es) = call_req(&app, "PUT", "/api/v1/settings/payment-gateway/slots/ESPAY/SANDBOX", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "is_enabled": true,
        "merchant_id": "SGWBAKERY",
        "api_key": "espayapikey1234",
        "signature_key": "espaysigkey5678",
        "callback_password": "espaycbpass9012"
    }))).await;
    assert_eq!(st, StatusCode::OK, "{es}");
    let e_tok = es["data"]["webhook_once"]["webhook_token"].as_str().unwrap().to_owned();
    let rq_dt = "2026-12-27 23:00:00";
    let e_sig_raw = format!("##ESPAYSIGKEY5678##{rq_dt}##ORD-ESP-01##INQUIRY##");
    let e_sig = hex::encode(Sha256::digest(e_sig_raw.as_bytes()));
    let (st, e_ok) = call_req(&app, "POST", &format!("/api/v1/webhooks/tenants/{e_tok}/espay/inquiry"), None, None, None, Some(json!({
        "rq_datetime": rq_dt,
        "order_id": "ORD-ESP-01",
        "password": "espaycbpass9012",
        "signature": e_sig
    }))).await;
    assert_eq!(st, StatusCode::OK, "{e_ok}");

    // 9. Audit logs populated for Tenant A and strictly isolated from Tenant B.
    let (st, logs_a) = call_req(&app, "GET", "/api/v1/settings/payment-gateway/logs", Some(&tok_a), Some(&tid_a), None, None).await;
    assert_eq!(st, StatusCode::OK, "{logs_a}");
    assert!(logs_a["data"].as_array().unwrap().len() >= 2, "{logs_a}");

    let (st, logs_b) = call_req(&app, "GET", "/api/v1/settings/payment-gateway/logs", Some(&tok_b), Some(&tid_b), None, None).await;
    assert_eq!(st, StatusCode::OK, "{logs_b}");
    assert_eq!(logs_b["data"].as_array().unwrap().len(), 0);

    // 10. Regression: manual transfer switch toggles BOTH MANUAL_TRANSFER & STATIC_QRIS atomically.
    let (st, pm_qris) = call_req(&app, "POST", "/api/v1/masters/payment-methods", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "code": "QRIS-STAT", "name": "QRIS Statis Test", "channel_type": "STATIC_QRIS",
        "is_offline_allowed": true, "requires_manual_verification": true, "is_active": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{pm_qris}");
    let (st, pm_trf) = call_req(&app, "POST", "/api/v1/masters/payment-methods", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "code": "TRF-TEST", "name": "Transfer Bank Test", "channel_type": "MANUAL_TRANSFER",
        "is_offline_allowed": false, "requires_manual_verification": true,
        "account_number": "1234567890", "account_holder": "Bakery PGW A", "is_active": true
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "{pm_trf}");

    let (st, mt_off) = call_req(&app, "PATCH", "/api/v1/settings/payment-gateway/manual-transfer", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "is_enabled": false
    }))).await;
    assert_eq!(st, StatusCode::OK, "{mt_off}");
    assert_eq!(mt_off["data"]["manual_transfer"]["is_enabled"], false, "{mt_off}");
    assert_eq!(mt_off["data"]["manual_transfer"]["active_count"], 0, "{mt_off}");
    assert_eq!(mt_off["data"]["manual_transfer"]["total_count"], 2, "{mt_off}");

    let (st, mt_ov) = call_req(&app, "GET", "/api/v1/settings/payment-gateway/overview", Some(&tok_a), Some(&tid_a), None, None).await;
    assert_eq!(st, StatusCode::OK, "{mt_ov}");
    assert_eq!(mt_ov["data"]["manual_transfer"]["is_enabled"], false, "{mt_ov}");

    // Tenant B (no manual/QRIS methods) gets 422 and cannot affect Tenant A.
    let (st, mt_b) = call_req(&app, "PATCH", "/api/v1/settings/payment-gateway/manual-transfer", Some(&tok_b), Some(&tid_b), None, Some(json!({
        "is_enabled": false
    }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{mt_b}");

    let (st, mt_on) = call_req(&app, "PATCH", "/api/v1/settings/payment-gateway/manual-transfer", Some(&tok_a), Some(&tid_a), None, Some(json!({
        "is_enabled": true
    }))).await;
    assert_eq!(st, StatusCode::OK, "{mt_on}");
    assert_eq!(mt_on["data"]["manual_transfer"]["is_enabled"], true, "{mt_on}");
    assert_eq!(mt_on["data"]["manual_transfer"]["active_count"], 2, "{mt_on}");
    assert_eq!(mt_on["data"]["manual_transfer"]["total_count"], 2, "{mt_on}");
}
