use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

use craftelist_api::config::AppConfig;
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};

struct TestApp {
    router: Router,
    jwt_secret: String,
    webhook_secret: String,
}

async fn setup_app() -> TestApp {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for live PG tests");
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set for live PG tests");
    let jwt_secret = "live_pg_test_jwt_secret_at_least_32_characters_long_001".to_owned();
    let webhook_secret = "live_pg_test_webhook_secret_at_least_32_characters_002".to_owned();
    let s3_endpoint =
        std::env::var("S3_ENDPOINT").unwrap_or_else(|_| "https://minio.local.invalid".to_owned());
    let cors_origin = std::env::var("CORS_ALLOWED_ORIGINS")
        .unwrap_or_else(|_| "https://app.craftelist.test".to_owned());

    let cfg = AppConfig {
        app_host: "0.0.0.0".to_owned(),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt_secret.clone(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 30,
        webhook_signature_secret: webhook_secret.clone(),
        data_encryption_key: [17u8; 32],
        cors_allowed_origins: vec![cors_origin],
        s3_public_endpoint: s3_endpoint.clone(),
        s3_endpoint,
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
        .expect("connect live PostgreSQL 16");
    let redis_client = redis::Client::open(redis_url).expect("parse REDIS_URL");
    let redis = redis::aio::ConnectionManager::new(redis_client)
        .await
        .expect("connect live Redis 7");
    let s3 = S3Signer::from_config(&cfg);
    let state = AppState {
        config: cfg,
        pg,
        redis,
        s3,
    };
    let router = build_router(state).expect("build Axum router");
    TestApp {
        router,
        jwt_secret,
        webhook_secret,
    }
}

fn sign_hmac(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

async fn send_json(
    router: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    tenant_id: Option<&str>,
    payload: Option<Value>,
) -> (StatusCode, Value) {
    let bytes = payload.map(|v| serde_json::to_vec(&v).expect("encode json"));
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(tid) = tenant_id {
        builder = builder.header("x-tenant-id", tid);
    }
    if bytes.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let req = builder
        .body(bytes.map(Body::from).unwrap_or_else(Body::empty))
        .expect("build request");
    let resp = router.clone().oneshot(req).await.expect("oneshot response");
    let status = resp.status();
    let raw = to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .expect("read body");
    let json = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&raw).to_string() }));
    (status, json)
}

async fn send_signed(
    router: &Router,
    uri: &str,
    body_bytes: &[u8],
    signature: &str,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-craftelist-signature", signature)
        .body(Body::from(body_bytes.to_vec()))
        .expect("build webhook request");
    let resp = router.clone().oneshot(req).await.expect("webhook response");
    let status = resp.status();
    let raw = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("read webhook body");
    let json = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&raw).to_string() }));
    (status, json)
}

async fn register_tenant(router: &Router, tag: &str, suffix: &str) -> (String, String, String) {
    let email = format!("owner-{tag}-{suffix}@craftelist.test");
    let slug = format!("bakery-{tag}-{suffix}");
    let (status, body) = send_json(
        router,
        Method::POST,
        "/api/v1/auth/register",
        None,
        None,
        Some(json!({
            "email": email,
            "password": "PasswordKu!2026",
            "full_name": format!("Owner {tag}"),
            "business_name": format!("Bakery {tag}"),
            "business_slug": slug,
            "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register {tag}: {body}");
    let user_id = body["data"]["user"]["user_id"]
        .as_str()
        .expect("user_id")
        .to_owned();
    let tenant_id = body["data"]["tenant_id"]
        .as_str()
        .expect("tenant_id")
        .to_owned();
    let token = body["data"]["tokens"]["access_token"]
        .as_str()
        .expect("access_token")
        .to_owned();
    (user_id, tenant_id, token)
}

async fn assert_master_crud(
    router: &Router,
    tok: &str,
    tid: &str,
    path: &str,
    create_body: Value,
    update_body: Value,
) -> String {
    let (st, created) = send_json(
        router,
        Method::POST,
        path,
        Some(tok),
        Some(tid),
        Some(create_body),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "POST {path}: {created}");
    let id = created["data"]["id"]
        .as_str()
        .expect("master id")
        .to_owned();

    let (st, listed) = send_json(router, Method::GET, path, Some(tok), Some(tid), None).await;
    assert_eq!(st, StatusCode::OK, "GET {path}: {listed}");
    assert!(
        listed["data"]
            .as_array()
            .expect("list array")
            .iter()
            .any(|row| row["id"].as_str() == Some(id.as_str())),
        "GET {path} missing created id {id}"
    );

    let item_path = format!("{path}/{id}");
    let (st, updated) = send_json(
        router,
        Method::PATCH,
        &item_path,
        Some(tok),
        Some(tid),
        Some(update_body),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "PATCH {item_path}: {updated}");
    id
}

#[tokio::test]
async fn live_pg_5a_5b_end_to_end_suite() {
    let app = setup_app().await;
    let r = &app.router;
    let sfx = &Uuid::now_v7().simple().to_string()[..12];

    // Seed a real user first so superadmin JWT references an existing FK in users
    let (admin_uid, _admin_tid, _admin_tok) = register_tenant(r, "adm", sfx).await;
    let super_tok = issue_access_token(
        &app.jwt_secret,
        Uuid::parse_str(&admin_uid).expect("admin uuid"),
        &format!("owner-adm-{sfx}@craftelist.test"),
        true,
        15,
    )
    .expect("issue superadmin token");

    // Create 1-outlet plan BEFORE registering Tenant A & B so auto-trial picks it up
    let (st, plan_res) = send_json(
        r,
        Method::POST,
        "/api/v1/admin/plans",
        Some(&super_tok),
        None,
        Some(json!({
            "code": format!("STARTER_{}", sfx.to_uppercase()),
            "name": "Starter Live Test",
            "max_outlets": 1,
            "max_users": 2,
            "max_monthly_transactions": 500,
            "monthly_price": "99000",
            "annual_price": "990000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "POST /admin/plans: {plan_res}");
    let starter_plan_id = plan_res["data"]["id"].as_str().expect("plan id").to_owned();

    // T_LIVE_01: Register Tenant A & Tenant B + Profile GET/PATCH
    let (_uid_a, tid_a, tok_a) = register_tenant(r, "a", sfx).await;
    let (uid_b, tid_b, tok_b) = register_tenant(r, "b", sfx).await;

    let (st, prof) = send_json(
        r,
        Method::GET,
        "/api/v1/tenant/profile",
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "GET profile: {prof}");
    let (st, prof_u) = send_json(
        r,
        Method::PATCH,
        "/api/v1/tenant/profile",
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({ "business_name": "Ovenibu Live", "tax_rate_pct": "11" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "PATCH profile: {prof_u}");
    assert_eq!(prof_u["data"]["business_name"], "Ovenibu Live");

    // Non-superadmin blocked on /admin/plans
    let (st, _) = send_json(
        r,
        Method::GET,
        "/api/v1/admin/plans",
        Some(&tok_a),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Override Tenant A to starter 1-outlet plan so quota guard is deterministic
    let (st, ov) = send_json(
        r,
        Method::PATCH,
        &format!("/api/v1/admin/tenants/{tid_a}/subscription-override"),
        Some(&super_tok),
        None,
        Some(json!({
            "plan_id": starter_plan_id,
            "billing_mode": "PAID",
            "status": "ACTIVE",
            "override_reason": "Uji kuota outlet starter"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "override starter: {ov}");

    // T_LIVE_02: Outlets CRUD + Plan Quota Guard 403 + Cross-Tenant RLS Isolation
    let (st, o1) = send_json(
        r,
        Method::POST,
        "/api/v1/outlets",
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({ "code": format!("OUT1-{sfx}"), "name": "Outlet Utama", "address": "Jl. Roti 1", "city": "Jakarta", "latitude": "-6.2", "longitude": "106.8" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create outlet #1: {o1}");
    let outlet1_id = o1["data"]["id"].as_str().expect("outlet1 id").to_owned();

    let (st, o2_err) = send_json(
        r,
        Method::POST,
        "/api/v1/outlets",
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({ "code": format!("OUT2-{sfx}"), "name": "Outlet Ke-2", "address": "Jl. Roti 2", "city": "Bandung" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "quota guard expected 403: {o2_err}"
    );

    let (st, b_outlets) = send_json(
        r,
        Method::GET,
        "/api/v1/outlets",
        Some(&tok_b),
        Some(&tid_b),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        b_outlets["data"].as_array().expect("arr").is_empty(),
        "RLS leak in outlets"
    );
    let (st, _) = send_json(
        r,
        Method::PATCH,
        &format!("/api/v1/outlets/{outlet1_id}"),
        Some(&tok_b),
        Some(&tid_b),
        Some(json!({ "code": "HACK", "name": "Hack", "address": "-", "city": "-" })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "cross-tenant outlet PATCH must be 404"
    );

    // T_LIVE_03: Members CRUD + Outlet Assignment + Last Active Owner 409
    let (st, members) = send_json(
        r,
        Method::GET,
        "/api/v1/tenant/members",
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let owner_mem_id = members["data"][0]["id"]
        .as_str()
        .expect("owner mem id")
        .to_owned();
    let (st, last_owner) = send_json(
        r,
        Method::DELETE,
        &format!("/api/v1/tenant/members/{owner_mem_id}"),
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "last owner delete must be 409: {last_owner}"
    );

    let (st, added_mem) = send_json(
        r,
        Method::POST,
        "/api/v1/tenant/members",
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({ "user_id": uid_b, "role": "CASHIER" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "add member: {added_mem}");
    let mem_id = added_mem["data"]["id"].as_str().expect("mem id").to_owned();
    let (st, _) = send_json(
        r,
        Method::PUT,
        &format!("/api/v1/tenant/members/{mem_id}/outlets"),
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({ "outlet_ids": [outlet1_id] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_json(
        r,
        Method::PATCH,
        &format!("/api/v1/tenant/members/{mem_id}"),
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({ "role": "ADMIN_OUTLET" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_json(
        r,
        Method::DELETE,
        &format!("/api/v1/tenant/members/{mem_id}"),
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // T_LIVE_04: Full CRUD all 10 Dynamic Masters + Cross-Tenant Isolation
    let wh_id = assert_master_crud(r, &tok_a, &tid_a, "/api/v1/masters/warehouses", json!({ "outlet_id": outlet1_id, "code": format!("WH-{sfx}"), "name": "Gudang Kering" }), json!({ "outlet_id": outlet1_id, "code": format!("WH-{sfx}"), "name": "Gudang Kering Upd" })).await;
    let loc_id = assert_master_crud(r, &tok_a, &tid_a, "/api/v1/masters/storage-locations", json!({ "warehouse_id": wh_id, "code": format!("RK-{sfx}"), "name": "Rak A", "temperature_zone": "AMBIENT" }), json!({ "warehouse_id": wh_id, "code": format!("RK-{sfx}"), "name": "Rak A Upd" })).await;
    let cat_id = assert_master_crud(
        r,
        &tok_a,
        &tid_a,
        "/api/v1/masters/categories",
        json!({ "category_scope": "PRODUCT", "name": "Brownies" }),
        json!({ "category_scope": "BOTH", "name": "Brownies Upd" }),
    )
    .await;
    let u1_id = assert_master_crud(r, &tok_a, &tid_a, "/api/v1/masters/units", json!({ "code": format!("g{sfx}"), "name": "Gram Test", "dimension": "MASS", "is_base_unit": true }), json!({ "code": format!("g{sfx}"), "name": "Gram Upd", "dimension": "MASS", "is_base_unit": true })).await;
    let u2_id = assert_master_crud(r, &tok_a, &tid_a, "/api/v1/masters/units", json!({ "code": format!("k{sfx}"), "name": "Kilo Test", "dimension": "MASS", "is_base_unit": false }), json!({ "code": format!("k{sfx}"), "name": "Kilo Upd", "dimension": "MASS", "is_base_unit": false })).await;
    let conv_id = assert_master_crud(
        r,
        &tok_a,
        &tid_a,
        "/api/v1/masters/unit-conversions",
        json!({ "from_unit_id": u2_id, "to_unit_id": u1_id, "factor": "1000" }),
        json!({ "from_unit_id": u2_id, "to_unit_id": u1_id, "factor": "1000.0" }),
    )
    .await;
    let sup_id = assert_master_crud(r, &tok_a, &tid_a, "/api/v1/masters/suppliers", json!({ "code": format!("SUP-{sfx}"), "name": "TBK Sumber", "default_payment_terms_days": 14 }), json!({ "code": format!("SUP-{sfx}"), "name": "TBK Sumber Upd", "default_payment_terms_days": 30 })).await;
    let wr_id = assert_master_crud(
        r,
        &tok_a,
        &tid_a,
        "/api/v1/masters/waste-reasons",
        json!({ "code": format!("WR-{sfx}"), "name": "Pecah" }),
        json!({ "code": format!("WR-{sfx}"), "name": "Pecah Box" }),
    )
    .await;
    let pm_id = assert_master_crud(r, &tok_a, &tid_a, "/api/v1/masters/payment-methods", json!({ "code": format!("PM-{sfx}"), "name": "QRIS Statis", "channel_type": "STATIC_QRIS" }), json!({ "code": format!("PM-{sfx}"), "name": "QRIS Toko", "channel_type": "STATIC_QRIS" })).await;
    let ec_id = assert_master_crud(r, &tok_a, &tid_a, "/api/v1/masters/expense-categories", json!({ "code": format!("EC-{sfx}"), "name": "Listrik", "default_allocation": "BISNIS" }), json!({ "code": format!("EC-{sfx}"), "name": "Listrik & Air", "default_allocation": "BISNIS" })).await;
    let dz_id = assert_master_crud(
        r,
        &tok_a,
        &tid_a,
        "/api/v1/masters/delivery-zones",
        json!({ "outlet_id": outlet1_id, "name": "Zona 5km", "flat_fee": "15000" }),
        json!({ "outlet_id": outlet1_id, "name": "Zona 5km Upd", "flat_fee": "20000" }),
    )
    .await;

    // Cross-tenant warehouse mutation denied
    let (st, _) = send_json(
        r,
        Method::DELETE,
        &format!("/api/v1/masters/warehouses/{wh_id}"),
        Some(&tok_b),
        Some(&tid_b),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    for del in [
        format!("/api/v1/masters/delivery-zones/{dz_id}"),
        format!("/api/v1/masters/expense-categories/{ec_id}"),
        format!("/api/v1/masters/payment-methods/{pm_id}"),
        format!("/api/v1/masters/waste-reasons/{wr_id}"),
        format!("/api/v1/masters/suppliers/{sup_id}"),
        format!("/api/v1/masters/unit-conversions/{conv_id}"),
        format!("/api/v1/masters/units/{u2_id}"),
        format!("/api/v1/masters/units/{u1_id}"),
        format!("/api/v1/masters/categories/{cat_id}"),
        format!("/api/v1/masters/storage-locations/{loc_id}"),
        format!("/api/v1/masters/warehouses/{wh_id}"),
    ] {
        let (st, _) = send_json(r, Method::DELETE, &del, Some(&tok_a), Some(&tid_a), None).await;
        assert_eq!(st, StatusCode::OK, "DELETE {del}");
    }

    // T_LIVE_05: Import Jobs FSM (PREVIEW_READY -> COMMITTED -> 409) with real DB rows
    let (_, cat_imp) = send_json(
        r,
        Method::POST,
        "/api/v1/masters/categories",
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({ "name": "Bahan Impor Test", "category_scope": "INVENTORY" })),
    )
    .await;
    assert!(cat_imp["data"]["id"].as_str().is_some());
    let (_, unit_imp) = send_json(
        r,
        Method::POST,
        "/api/v1/masters/units",
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({ "code": "grimp", "name": "Gram Impor", "dimension": "MASS" })),
    )
    .await;
    assert!(unit_imp["data"]["id"].as_str().is_some());
    let (st, job) = send_json(
        r,
        Method::POST,
        "/api/v1/imports/inventory-items",
        Some(&tok_a),
        Some(&tid_a),
        Some(json!({
            "csv_content": "sku_code,name,item_type,category_name,base_unit_code\nRM1,Tepung,RAW_MATERIAL,Bahan Impor Test,grimp\nRM2,Gula,RAW_MATERIAL,Bahan Impor Test,grimp\n"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "import preview: {job}");
    let job_id = job["data"]["id"].as_str().expect("job id").to_owned();
    assert_eq!(job["data"]["status"], "PREVIEW_READY");
    let (st, job_get) = send_json(
        r,
        Method::GET,
        &format!("/api/v1/imports/{job_id}"),
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(job_get["data"]["report"]["valid_rows"], 2);
    let (st, job_c) = send_json(
        r,
        Method::POST,
        &format!("/api/v1/imports/{job_id}/commit"),
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(job_c["data"]["status"], "COMMITTED");
    assert_eq!(job_c["data"]["report"]["summary"]["created_count"], 2);
    let (st, _) = send_json(
        r,
        Method::POST,
        &format!("/api/v1/imports/{job_id}/commit"),
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "double commit must be 409");

    // T_LIVE_06: UU PDP Privacy EXPORT & DELETION
    let (st, exp) = send_json(
        r,
        Method::POST,
        "/api/v1/auth/me/export",
        Some(&tok_a),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "privacy export: {exp}");
    assert_eq!(exp["data"]["request_type"], "EXPORT");
    let (st, del) = send_json(
        r,
        Method::POST,
        "/api/v1/auth/me/delete-request",
        Some(&tok_a),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED, "privacy delete: {del}");
    assert_eq!(del["data"]["request_type"], "DELETION");

    // T_LIVE_07: Superadmin + Server-Authoritative Billing Checkout + Platform Webhook Idempotency
    let (st, _) = send_json(
        r,
        Method::GET,
        "/api/v1/admin/tenants",
        Some(&super_tok),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, sub_b) = send_json(
        r,
        Method::GET,
        "/api/v1/billing/subscription",
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "billing sub: {sub_b}");
    let (st, inv) = send_json(r, Method::POST, "/api/v1/billing/checkout", Some(&tok_a), Some(&tid_a), Some(json!({ "plan_id": starter_plan_id, "billing_cycle": "MONTHLY", "idempotency_key": format!("idem-live-{sfx}") }))).await;
    assert_eq!(st, StatusCode::CREATED, "checkout: {inv}");
    let inv_id = inv["data"]["invoice_id"]
        .as_str()
        .expect("invoice id")
        .to_owned();
    assert!(inv["data"]["amount"]
        .as_str()
        .expect("amt")
        .starts_with("99000"));

    let wh_body = serde_json::to_vec(&json!({ "invoice_id": inv_id, "tenant_id": tid_a, "status": "PAID", "provider_ref": format!("xnd-{sfx}") })).expect("wh body");
    let (st, _) = send_signed(
        r,
        "/api/v1/webhooks/platform/payments/xendit",
        &wh_body,
        &sign_hmac("wrong_secret", &wh_body),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let valid_plat_sig = sign_hmac(&app.webhook_secret, &wh_body);
    let (st, _) = send_signed(
        r,
        "/api/v1/webhooks/platform/payments/xendit",
        &wh_body,
        &valid_plat_sig,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_signed(
        r,
        "/api/v1/webhooks/platform/payments/xendit",
        &wh_body,
        &valid_plat_sig,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "platform webhook replay must be idempotent 200"
    );

    // Unlimited INTERNAL_COMPED plan allows Outlet #2
    let (st, unl) = send_json(r, Method::POST, "/api/v1/admin/plans", Some(&super_tok), None, Some(json!({ "code": format!("COMP_{}", sfx.to_uppercase()), "name": "Internal Comped", "max_outlets": 0, "max_users": 0, "max_monthly_transactions": 0, "monthly_price": "0", "annual_price": "0" }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let comp_id = unl["data"]["id"].as_str().expect("comp plan id");
    let (st, _) = send_json(r, Method::PATCH, &format!("/api/v1/admin/tenants/{tid_a}/subscription-override"), Some(&super_tok), None, Some(json!({ "plan_id": comp_id, "billing_mode": "INTERNAL_COMPED", "status": "ACTIVE", "override_reason": "Internal QA unlimited" }))).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_json(r, Method::POST, "/api/v1/outlets", Some(&tok_a), Some(&tid_a), Some(json!({ "code": format!("OUT2-{sfx}"), "name": "Outlet Ke-2", "address": "Jl. Roti 2", "city": "Bandung" }))).await;
    assert_eq!(
        st,
        StatusCode::CREATED,
        "INTERNAL_COMPED must bypass outlet quota"
    );

    // T_LIVE_08: BYO Payment Gateway AES-256-GCM + Webhook Token Rotation
    let secret_gw = format!("whsec_live_tenant_{sfx}");
    let api_key_gw = format!("xnd_test_key_{sfx}");
    let (st, gw_put) = send_json(r, Method::PUT, "/api/v1/settings/payment-gateway", Some(&tok_a), Some(&tid_a), Some(json!({ "provider": "XENDIT", "is_enabled": true, "api_key": api_key_gw, "webhook_secret": secret_gw }))).await;
    assert_eq!(st, StatusCode::OK, "gw put: {gw_put}");
    let tok_old = gw_put["data"]["webhook_token"]
        .as_str()
        .expect("tok_old")
        .to_owned();
    assert_eq!(gw_put["data"]["key_version"], 1);

    let (st, gw_get) = send_json(
        r,
        Method::GET,
        "/api/v1/settings/payment-gateway",
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let gw_str = gw_get.to_string();
    assert_eq!(gw_get["data"]["has_api_key"], true);
    assert_eq!(gw_get["data"]["has_webhook_secret"], true);
    assert!(
        !gw_str.contains(&api_key_gw) && !gw_str.contains(&secret_gw),
        "plaintext secret leaked!"
    );

    let twh_body = br#"{"event":"payment.paid"}"#;
    let twh_sig = sign_hmac(&secret_gw, twh_body);
    let (st, _) = send_signed(
        r,
        &format!("/api/v1/webhooks/tenants/{tok_old}/xendit"),
        twh_body,
        &twh_sig,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = send_signed(
        r,
        &format!("/api/v1/webhooks/tenants/{tok_old}/xendit"),
        twh_body,
        &sign_hmac("bad", twh_body),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, rot) = send_json(
        r,
        Method::POST,
        "/api/v1/settings/payment-gateway/rotate-webhook-token",
        Some(&tok_a),
        Some(&tid_a),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tok_new = rot["data"]["webhook_token"]
        .as_str()
        .expect("tok_new")
        .to_owned();
    assert_eq!(rot["data"]["key_version"], 2);
    let (st, _) = send_signed(
        r,
        &format!("/api/v1/webhooks/tenants/{tok_old}/xendit"),
        twh_body,
        &twh_sig,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNAUTHORIZED,
        "rotated old token must return 401"
    );
    let (st, _) = send_signed(
        r,
        &format!("/api/v1/webhooks/tenants/{tok_new}/xendit"),
        twh_body,
        &twh_sig,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "new rotated token must return 200");
}
