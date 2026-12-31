use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

fn test_config() -> AppConfig {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis = env::var("REDIS_URL").unwrap_or_else(|_| "redis://redis:6379/0".to_owned());
    let jwt =
        env::var("JWT_SECRET").unwrap_or_else(|_| "test-jwt-secret-32-chars-minimum!".to_owned());
    AppConfig {
        app_host: "127.0.0.1".to_owned(),
        app_port: 8080,
        database_url: db,
        database_max_connections: 5,
        redis_url: redis,
        jwt_secret: jwt,
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(),
        data_encryption_key: [7u8; 32],
        cors_allowed_origins: vec!["http://localhost:3102".to_owned()],
        s3_endpoint: "http://minio:9000".to_owned(),
        s3_public_endpoint: "http://minio:9000".to_owned(),
        s3_region: "us-east-1".to_owned(),
        s3_access_key: "minioadmin".to_owned(),
        s3_secret_key: "minioadmin".to_owned(),
        s3_public_media_bucket: "craftelist-public".to_owned(),
        s3_private_bucket: "craftelist-private".to_owned(),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    }
}

async fn setup_app() -> (axum::Router, AppState) {
    let cfg = test_config();
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&cfg.database_url)
        .await
        .expect("pg");
    let redis = redis::Client::open(cfg.redis_url.as_str())
        .expect("redis")
        .get_connection_manager()
        .await
        .expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let state = AppState {
        config: cfg,
        pg,
        redis,
        s3,
    };
    let app = build_router(state.clone()).expect("router");
    (app, state)
}

async fn json_req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    tok: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = tok {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => b
            .header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (st, val)
}

#[tokio::test]
async fn t_8a_01_directory_opt_in_saved_tenants_and_customer_rls() {
    let (app, st) = setup_app().await;
    let tag = Uuid::new_v4().simple().to_string();
    let sfx = &tag[..8];
    let (own_a, own_b, cust_a, cust_b) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (ta, tb, out_a, out_b) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let (tc_a, ord_a) = (Uuid::now_v7(), Uuid::now_v7());
    let city_tag = format!("Kota8A-{sfx}");
    let slug_a = format!("hyb-a-{sfx}");
    let slug_b = format!("hyb-b-{sfx}");

    let slug_a_in = slug_a.clone();
    with_auth_tx(&st.pg, move |mut tx| async move {
        for (uid, em) in [
            (own_a, format!("oa8a-{sfx}@t.local")),
            (own_b, format!("ob8a-{sfx}@t.local")),
            (cust_a, format!("ca8a-{sfx}@t.local")),
            (cust_b, format!("cb8a-{sfx}@t.local")),
        ] {
            sqlx::query("INSERT INTO users (id,email,password_hash,full_name,platform_role) VALUES ($1,$2,'hash','U','USER')")
                .bind(uid).bind(em).execute(&mut *tx).await.unwrap();
        }
        for (tid, sl, own, bname) in [
            (ta, &slug_a_in, own_a, format!("OptIn {sfx}")),
            (tb, &slug_b, own_b, format!("Steril {sfx}")),
        ] {
            sqlx::query("INSERT INTO tenants (id,slug,business_name,owner_user_id,status) VALUES ($1,$2,$3,$4,'ACTIVE'::tenant_status)")
                .bind(tid).bind(sl).bind(bname).bind(own).execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO tenant_memberships (id,tenant_id,user_id,role,is_active) VALUES ($1,$2,$3,'OWNER'::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(tid).bind(own).execute(&mut *tx).await.unwrap();
        }
        Ok(((), tx))
    })
    .await
    .unwrap();

    // Tenant A: directory_opt_in = TRUE (Ruang B) + 1 order linked to cust_a
    let city_a = city_tag.clone();
    let qr_a = format!("qra-{sfx}");
    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO outlets (id,tenant_id,code,name,address,city,latitude,longitude,is_open,directory_opt_in,qr_token) \
             VALUES ($1,$2,'OA','Bakery OptIn','Jl A',$3,-6.9175,107.6191,TRUE,TRUE,$4)",
        )
        .bind(out_a).bind(ta).bind(&city_a).bind(&qr_a).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO tenant_customers (id,tenant_id,global_user_id,display_name,phone) \
             VALUES ($1,$2,$3,'Pelanggan A','08123456789')",
        )
        .bind(tc_a).bind(ta).bind(cust_a).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO orders (id,tenant_id,outlet_id,customer_id,order_no,channel,order_type,fulfillment_type,status,total_amount,paid_amount,idempotency_key) \
             VALUES ($1,$2,$3,$4,$5,'CUSTOMER_APP'::order_channel,'PRE_ORDER'::order_type,'PICKUP'::order_fulfillment_type,'CONFIRMED'::order_status,$6,$6,$7)",
        )
        .bind(ord_a).bind(ta).bind(out_a).bind(tc_a)
        .bind(format!("WEB-8A-{sfx}")).bind(Decimal::from(55000)).bind(format!("idem-8a-{sfx}"))
        .execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    })
    .await
    .unwrap();

    // Tenant B: directory_opt_in = FALSE (Ruang A Steril!)
    let city_b = city_tag.clone();
    let qr_b = format!("qrb-{sfx}");
    with_tenant_tx(&st.pg, tb, own_b, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO outlets (id,tenant_id,code,name,address,city,is_open,directory_opt_in,qr_token) \
             VALUES ($1,$2,'OB','Bakery Steril','Jl B',$3,TRUE,FALSE,$4)",
        )
        .bind(out_b).bind(tb).bind(&city_b).bind(&qr_b).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    })
    .await
    .unwrap();

    // 1. AC #6: Public directory shows Tenant A (opt-in) and HIDES Tenant B (sterile)
    let (st_dir, bd) = json_req(
        &app,
        "GET",
        &format!("/api/v1/public/directory/outlets?city={city_tag}"),
        None,
        None,
    )
    .await;
    assert_eq!(st_dir, StatusCode::OK, "dir failed: {bd}");
    let items = bd["data"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["tenant_slug"], slug_a);

    // 2. GPS-aware query computes distance_km
    let (st_gps, bg) = json_req(
        &app,
        "GET",
        &format!("/api/v1/public/directory/outlets?city={city_tag}&lat=-6.9175&lng=107.6191"),
        None,
        None,
    )
    .await;
    assert_eq!(st_gps, StatusCode::OK);
    assert_eq!(bg["data"][0]["distance_km"], "0.00");

    // 3. Saved tenants + idempotent upsert & cross-customer RLS isolation
    let tok_ca = issue_access_token(&st.config.jwt_secret, cust_a, "USER", false, 30).unwrap();
    let tok_cb = issue_access_token(&st.config.jwt_secret, cust_b, "USER", false, 30).unwrap();
    let (st_save, bs) = json_req(&app, "POST", "/api/v1/customer/saved-tenants", Some(&tok_ca), Some(json!({ "tenant_id": ta, "preferred_outlet_id": out_a, "saved_via": "DIRECTORY", "notify_when_open": true }))).await;
    assert_eq!(st_save, StatusCode::CREATED, "save failed: {bs}");
    assert_eq!(bs["data"]["tenant_slug"], slug_a);

    let (st_la, bla) = json_req(
        &app,
        "GET",
        "/api/v1/customer/saved-tenants",
        Some(&tok_ca),
        None,
    )
    .await;
    assert_eq!(st_la, StatusCode::OK);
    assert_eq!(bla["data"].as_array().unwrap().len(), 1);
    let (st_lb, blb) = json_req(
        &app,
        "GET",
        "/api/v1/customer/saved-tenants",
        Some(&tok_cb),
        None,
    )
    .await;
    assert_eq!(st_lb, StatusCode::OK);
    assert_eq!(blb["data"].as_array().unwrap().len(), 0);

    // 4. Customer orders RLS isolation: Customer A sees 1 order, Customer B sees 0
    let (st_oa, boa) = json_req(&app, "GET", "/api/v1/customer/orders", Some(&tok_ca), None).await;
    assert_eq!(st_oa, StatusCode::OK, "orders failed: {boa}");
    assert_eq!(boa["data"].as_array().unwrap().len(), 1);
    assert_eq!(boa["data"][0]["id"], ord_a.to_string());

    let (st_ob, bob) = json_req(&app, "GET", "/api/v1/customer/orders", Some(&tok_cb), None).await;
    assert_eq!(st_ob, StatusCode::OK);
    assert_eq!(bob["data"].as_array().unwrap().len(), 0);
}
