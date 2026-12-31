use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use craftelist_api::config::AppConfig;
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

async fn setup_app() -> (axum::Router, AppState) {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set");
    let jwt_secret = std::env::var("JWT_SECRET").expect("JWT_SECRET must be set");
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("connect pg16");
    let redis = redis::Client::open(redis_url.clone())
        .expect("redis client")
        .get_connection_manager()
        .await
        .expect("redis conn");
    let cfg = AppConfig {
        app_host: "0.0.0.0".to_owned(),
        app_port: 8080,
        database_url: db_url,
        database_max_connections: 5,
        redis_url,
        jwt_secret,
        jwt_access_ttl_minutes: 30,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-at-least-32-chars".to_owned(),
        data_encryption_key: [42u8; 32],
        cors_allowed_origins: vec!["http://localhost:3103".to_owned()],
        s3_endpoint: "http://localhost:9010".to_owned(),
        s3_public_endpoint: "http://localhost:9010".to_owned(),
        s3_region: "us-east-1".to_owned(),
        s3_access_key: "test-key".to_owned(),
        s3_secret_key: "test-secret".to_owned(),
        s3_public_media_bucket: "craftelist-public-media".to_owned(),
        s3_private_bucket: "craftelist-private".to_owned(),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    };
    let state = AppState {
        s3: S3Signer::from_config(&cfg),
        config: cfg,
        pg,
        redis,
    };
    let router = build_router(state.clone()).expect("build router");
    (router, state)
}

async fn send(
    router: &axum::Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    tenant_id: Option<&str>,
    idem_key: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        b = b.header("authorization", format!("Bearer {tok}"));
    }
    if let Some(tid) = tenant_id {
        b = b.header("x-tenant-id", tid);
    }
    if let Some(k) = idem_key {
        b = b.header("idempotency-key", k);
    }
    let req = if let Some(json_body) = body {
        b.header("content-type", "application/json")
            .body(Body::from(json_body.to_string()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn live_pg_storefront_v2_branding_slots_directory_and_rls() {
    let (router, state) = setup_app().await;
    let mig_url = std::env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL must be set");
    let mig_pool = PgPoolOptions::new().max_connections(2).connect(&mig_url).await.unwrap();

    // Locate seeded oven-ibu & roti-nusantara tenants
    let (oven_id, oven_owner): (Uuid, Uuid) = sqlx::query_as(
        "SELECT id, owner_user_id FROM tenants WHERE slug='oven-ibu' AND deleted_at IS NULL",
    )
    .fetch_one(&mig_pool)
    .await
    .expect("seeded oven-ibu");
    let (roti_id,): (Uuid,) = sqlx::query_as(
        "SELECT id FROM tenants WHERE slug='roti-nusantara' AND deleted_at IS NULL",
    )
    .fetch_one(&mig_pool)
    .await
    .expect("seeded roti-nusantara");
    let (oven_outlet,): (Uuid,) = sqlx::query_as(
        "SELECT id FROM outlets WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at ASC LIMIT 1",
    )
    .bind(oven_id)
    .fetch_one(&mig_pool)
    .await
    .expect("seeded oven-ibu outlet");

    let tok = issue_access_token(&state.config.jwt_secret, oven_owner, "owner@ovenibu.demo.local", false, 15).unwrap();
    let tid_str = oven_id.to_string();

    // 1. Public storefront returns editorial branding + banner + hours + availability_status
    let (st, sf) = send(&router, Method::GET, "/api/v1/public/tenants/oven-ibu/storefront", None, None, None, None).await;
    assert_eq!(st, StatusCode::OK, "storefront failed: {sf}");
    let sf_data = &sf["data"];
    assert_eq!(sf_data["brand_primary_color"], "#9A4B26");
    assert_eq!(sf_data["display_font_key"], "FRAUNCES");
    assert!(sf_data["hero_banner_public_url"].as_str().is_some(), "hero banner missing");
    assert!(sf_data["outlets"][0]["availability_status"].as_str().is_some());
    assert!(sf_data["outlets"][0]["operating_hours_json"].is_object());

    // 2. Public products returns categories, filters, sorting, and zero HPP/cost leak
    let (st, prods) = send(&router, Method::GET, "/api/v1/public/tenants/oven-ibu/products?sort=price_asc&fulfillment=READY", None, None, None, None).await;
    assert_eq!(st, StatusCode::OK, "products failed: {prods}");
    let arr = prods["data"].as_array().expect("products array");
    assert!(!arr.is_empty(), "expected seeded published products");
    let first = &arr[0];
    assert!(first.get("is_best_seller").is_some());
    assert!(first.get("live_hpp_murni_low").is_none());
    assert!(first["variants"][0].get("reference_unit_cost").is_none());
    assert!(first["image_public_url"].as_str().is_some(), "seeded product image missing");

    // 3. PO slots endpoint returns 14 days with valid statuses
    let uri = format!("/api/v1/public/tenants/oven-ibu/po-slots?outlet_id={oven_outlet}&days=14");
    let (st, slots) = send(&router, Method::GET, &uri, None, None, None, None).await;
    assert_eq!(st, StatusCode::OK, "po-slots failed: {slots}");
    let s_arr = slots["data"].as_array().expect("slots array");
    assert_eq!(s_arr.len(), 14);
    for d in s_arr {
        let status = d["status"].as_str().unwrap_or("");
        assert!(["AVAILABLE", "FULL", "CUTOFF_PASSED"].contains(&status));
    }

    // 4. Opt-in directory lists oven-ibu & roti-nusantara with branding & search
    let (st, dir) = send(&router, Method::GET, "/api/v1/public/directory/outlets?search=oven", None, None, None, None).await;
    assert_eq!(st, StatusCode::OK, "directory failed: {dir}");
    let d_arr = dir["data"].as_array().expect("directory array");
    assert!(d_arr.iter().any(|x| x["tenant_slug"] == "oven-ibu"));
    assert!(d_arr[0]["published_products_count"].as_i64().unwrap_or(0) > 0);

    // 5. Rejects invalid brand hex color & font key + rejects privacy_consent_accepted=false
    let (st, _) = send(&router, Method::PATCH, "/api/v1/tenant/profile", Some(&tok), Some(&tid_str), None, Some(json!({ "brand_primary_color": "red" }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, _) = send(&router, Method::PATCH, "/api/v1/tenant/profile", Some(&tok), Some(&tid_str), None, Some(json!({ "display_font_key": "COMIC_SANS" }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let sample_vid = first["variants"][0]["id"].as_str().unwrap();
    let (st, consent_err) = send(
        &router,
        Method::POST,
        "/api/v1/public/tenants/oven-ibu/orders",
        None,
        None,
        Some(&format!("consent-fail-{}", Uuid::now_v7())),
        Some(json!({
            "outlet_id": oven_outlet,
            "order_type": "WALK_IN",
            "fulfillment_type": "PICKUP",
            "customer_name": "Guest Uji",
            "customer_phone": "081200009999",
            "privacy_consent_accepted": false,
            "items": [{ "product_variant_id": sample_vid, "qty": "1", "modifier_ids": [] }]
        })),
    ).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "expected 422 on false consent: {consent_err}");

    // 6. Anti-silent-reset on PATCH /tenant/profile preserves existing branding fields
    let (st, patched) = send(&router, Method::PATCH, "/api/v1/tenant/profile", Some(&tok), Some(&tid_str), None, Some(json!({ "tagline": "Tagline Uji Sementara" }))).await;
    assert_eq!(st, StatusCode::OK, "patch failed: {patched}");
    assert_eq!(patched["data"]["brand_primary_color"], "#9A4B26");
    assert_eq!(patched["data"]["display_font_key"], "FRAUNCES");
    // Restore original tagline
    let orig_tagline = sf_data["tagline"].as_str().unwrap_or("");
    let _ = send(&router, Method::PATCH, "/api/v1/tenant/profile", Some(&tok), Some(&tid_str), None, Some(json!({ "tagline": orig_tagline }))).await;

    // 7. Cross-tenant RLS proof under craftelist_role_public
    let mut tx = state.pg.begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE craftelist_role_public").execute(&mut *tx).await.unwrap();
    sqlx::query("SELECT set_config('app.public_tenant_id', $1, true)")
        .bind(oven_id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (leaked_cats,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM categories WHERE tenant_id=$1")
        .bind(roti_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(leaked_cats, 0, "RLS leak: public role saw other tenant categories");
    let (leaked_prods,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM products WHERE tenant_id=$1")
        .bind(roti_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(leaked_prods, 0, "RLS leak: public role saw other tenant products");
    let (leaked_media,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM public_media_assets WHERE tenant_id=$1")
        .bind(roti_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(leaked_media, 0, "RLS leak: public role saw other tenant media");
    tx.rollback().await.unwrap();
}
