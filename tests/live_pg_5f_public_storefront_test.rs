use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use chrono::{Duration, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_auth_user_tx, with_tenant_tx};
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    tid: String,
    tok: String,
    slug: String,
    outlet_id: Uuid,
    zone_id: Uuid,
    pub_variant_id: Uuid,
    pm_manual_id: Uuid,
    user_id: Uuid,
}

async fn setup_app() -> (axum::Router, AppState) {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set");
    let jwt_secret = std::env::var("JWT_SECRET").expect("JWT_SECRET must be set");
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("connect pg16");
    let redis_client = redis::Client::open(redis_url).expect("redis client");
    let redis = redis_client
        .get_connection_manager()
        .await
        .expect("redis conn");
    let cfg = AppConfig {
        app_host: "0.0.0.0".to_owned(),
        app_port: 8080,
        database_url: db_url,
        database_max_connections: 5,
        redis_url: std::env::var("REDIS_URL").unwrap(),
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
    let s3 = S3Signer::from_config(&cfg);
    let state = AppState {
        config: cfg,
        pg,
        redis,
        s3,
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
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    if let Some(tid) = tenant_id {
        builder = builder.header("x-tenant-id", tid);
    }
    if let Some(k) = idem_key {
        builder = builder.header("idempotency-key", k);
    }
    let req = if let Some(b) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .expect("bytes");
    let val: Value =
        serde_json::from_slice(&bytes).unwrap_or(json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

async fn create_fixture(state: &AppState, tag: &str) -> Fixture {
    let suf = Uuid::now_v7().simple().to_string();
    let slug = format!("sf-{tag}-{}", &suf[suf.len() - 8..]);
    let email = format!("{slug}@test.local");
    let uid = Uuid::now_v7();
    let tid = Uuid::now_v7();
    let outlet_id = Uuid::now_v7();
    let cat_id = Uuid::now_v7();
    let unit_id = Uuid::now_v7();
    let fg_pub = Uuid::now_v7();
    let fg_priv = Uuid::now_v7();
    let p_pub = Uuid::now_v7();
    let p_priv = Uuid::now_v7();
    let v_pub = Uuid::now_v7();
    let v_priv = Uuid::now_v7();
    let zone_id = Uuid::now_v7();
    let pm_manual_id = Uuid::now_v7();

    let email_c = email.clone();
    let slug_c = slug.clone();
    with_auth_tx(&state.pg, move |mut tx| async move {
        sqlx::query("INSERT INTO users (id, email, full_name, password_hash) VALUES ($1,$2,'Owner SF','hash')")
            .bind(uid)
            .bind(&email_c)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status) VALUES ($1,$2,'Bakery Ruang A',$3,'ACTIVE'::tenant_status)")
            .bind(tid)
            .bind(&slug_c)
            .bind(uid)
            .execute(&mut *tx)
            .await?;
        Ok(((), tx))
    })
    .await
    .unwrap();

    with_auth_user_tx(&state.pg, uid, move |mut tx| async move {
        sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role) VALUES ($1,$2,$3,'OWNER'::tenant_member_role)")
            .bind(Uuid::now_v7())
            .bind(tid)
            .bind(uid)
            .execute(&mut *tx)
            .await?;
        Ok(((), tx))
    })
    .await
    .unwrap();

    with_tenant_tx(&state.pg, tid, uid, move |mut tx| async move {
        let qr_tok = format!("qr-{}", Uuid::now_v7().simple());
        sqlx::query(
            "INSERT INTO outlets (id, tenant_id, code, name, city, address, is_open, daily_po_quota, po_reservation_ttl_minutes, qr_token) \
             VALUES ($1,$2,'OUT-1','Cabang Utama','Bandung','Jl. Asia Afrika',TRUE,5,45,$3)",
        )
        .bind(outlet_id)
        .bind(tid)
        .bind(&qr_tok)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO units (id, tenant_id, code, name, dimension) VALUES ($1,$2,'pcs','Pcs','COUNT'::unit_dimension)")
            .bind(unit_id)
            .bind(tid)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO categories (id, tenant_id, category_scope, name) VALUES ($1,$2,'PRODUCT'::category_scope,'Roti')")
            .bind(cat_id)
            .bind(tid)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO inventory_items (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, reference_unit_cost) VALUES ($1,$2,'FG-PUB','Brownies Pub','FINISHED_GOOD'::inventory_item_type,$3,$4,20000)")
            .bind(fg_pub).bind(tid).bind(cat_id).bind(unit_id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO inventory_items (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, reference_unit_cost) VALUES ($1,$2,'FG-PRIV','Draft Priv','FINISHED_GOOD'::inventory_item_type,$3,$4,20000)")
            .bind(fg_priv).bind(tid).bind(cat_id).bind(unit_id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO products (id, tenant_id, category_id, name, slug, is_preorder_enabled, is_ready_stock_enabled, is_published_storefront) VALUES ($1,$2,$3,'Brownies Publik','brownies-pub',TRUE,TRUE,TRUE)")
            .bind(p_pub).bind(tid).bind(cat_id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO products (id, tenant_id, category_id, name, slug, is_preorder_enabled, is_ready_stock_enabled, is_published_storefront) VALUES ($1,$2,$3,'Produk Internal','produk-int',TRUE,TRUE,FALSE)")
            .bind(p_priv).bind(tid).bind(cat_id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO product_variants (id, tenant_id, product_id, linked_inventory_item_id, sku_code, name, selling_price, po_quota_weight, is_active) VALUES ($1,$2,$3,$4,'SKU-PUB','Reguler',55000,2,TRUE)")
            .bind(v_pub).bind(tid).bind(p_pub).bind(fg_pub).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO product_variants (id, tenant_id, product_id, linked_inventory_item_id, sku_code, name, selling_price, po_quota_weight, is_active) VALUES ($1,$2,$3,$4,'SKU-PRIV','Draft',40000,1,TRUE)")
            .bind(v_priv).bind(tid).bind(p_priv).bind(fg_priv).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO delivery_zones (id, tenant_id, outlet_id, name, max_distance_km, flat_fee, is_active) VALUES ($1,$2,$3,'Bandung Kota',10,15000,TRUE)")
            .bind(zone_id).bind(tid).bind(outlet_id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, requires_manual_verification, account_number, account_holder, is_active) VALUES ($1,$2,'TRF-TEST','Transfer Bank','MANUAL_TRANSFER'::payment_channel_type,TRUE,'999888777','Bakery Test',TRUE)")
            .bind(pm_manual_id).bind(tid).execute(&mut *tx).await?;
        Ok(((), tx))
    })
    .await
    .unwrap();

    let tok = issue_access_token(&state.config.jwt_secret, uid, &email, false, 30).unwrap();
    Fixture {
        tid: tid.to_string(),
        tok,
        slug,
        outlet_id,
        zone_id,
        pub_variant_id: v_pub,
        pm_manual_id,
        user_id: uid,
    }
}

#[tokio::test]
async fn t_5f_01_storefront_and_products_sterile_projection() {
    let (r, st) = setup_app().await;
    let f = create_fixture(&st, "proj").await;
    let _other = create_fixture(&st, "other").await;

    let (status, body) = send(
        &r,
        Method::GET,
        &format!("/api/v1/public/tenants/{}/storefront", f.slug),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "storefront: {body}");
    assert_eq!(body["data"]["outlets"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"]["payment_methods"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"]["delivery_zones"].as_array().unwrap().len(), 1);

    let tomorrow = (Utc::now().date_naive() + Duration::days(1)).to_string();
    let (status, prods) = send(
        &r,
        Method::GET,
        &format!(
            "/api/v1/public/tenants/{}/products?outlet_id={}&pickup_date={}",
            f.slug, f.outlet_id, tomorrow
        ),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "products: {prods}");
    let arr = prods["data"].as_array().unwrap();
    assert_eq!(
        arr.len(),
        1,
        "only published storefront products must be visible"
    );
    assert_eq!(arr[0]["remaining_po_quota"], 5);
    let raw = prods.to_string();
    assert!(!raw.contains("cogs") && !raw.contains("hpp") && !raw.contains("owner_user_id"));

    let (nf, _) = send(
        &r,
        Method::GET,
        "/api/v1/public/tenants/non-existent-slug-999/storefront",
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(nf, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn t_5f_02_public_po_checkout_idempotency_cutoff_and_safe_error() {
    let (r, st) = setup_app().await;
    let f = create_fixture(&st, "co").await;
    let tomorrow = (Utc::now().date_naive() + Duration::days(1)).to_string();

    // Qty 3 * weight 2 = 6 > limit 5 -> safe 409 error
    let (st_over, over) = send(
        &r,
        Method::POST,
        &format!("/api/v1/public/tenants/{}/orders", f.slug),
        None, None, Some("pub-po-over-1"),
        Some(json!({
            "outlet_id": f.outlet_id, "order_type": "PRE_ORDER", "fulfillment_type": "DELIVERY",
            "pickup_date": tomorrow, "delivery_zone_id": f.zone_id, "delivery_address": "Jl. Dago <b>1</b>",
            "customer_name": "Budi", "customer_phone": "0811111111",
            "items": [{ "product_variant_id": f.pub_variant_id, "qty": "3" }]
        })),
    ).await;
    assert_eq!(st_over, StatusCode::CONFLICT, "over quota: {over}");
    assert_eq!(over["message"], "Slot Pre-Order sementara tidak tersedia");

    // Qty 2 * weight 2 = 4 <= 5 -> 201 Created, server-authoritative total = 110000 + 15000 = 125000
    let payload = json!({
        "outlet_id": f.outlet_id, "order_type": "PRE_ORDER", "fulfillment_type": "DELIVERY",
        "pickup_date": tomorrow, "delivery_zone_id": f.zone_id, "delivery_address": "Jl. Dago 1",
        "customer_name": "Budi", "customer_phone": "0811111111",
        "items": [{ "product_variant_id": f.pub_variant_id, "qty": "2" }]
    });
    let (st_ok, ok) = send(
        &r,
        Method::POST,
        &format!("/api/v1/public/tenants/{}/orders", f.slug),
        None,
        None,
        Some("pub-po-ok-1"),
        Some(payload.clone()),
    )
    .await;
    assert_eq!(st_ok, StatusCode::CREATED, "po ok: {ok}");
    assert_eq!(
        ok["data"]["total_amount"]
            .as_str()
            .unwrap()
            .parse::<rust_decimal::Decimal>()
            .unwrap(),
        rust_decimal::Decimal::from(125000)
    );
    assert!(ok["data"]["tracking_token"].as_str().unwrap().len() >= 32);

    // Duplicate Idempotency-Key -> 409
    let (st_dup, _) = send(
        &r,
        Method::POST,
        &format!("/api/v1/public/tenants/{}/orders", f.slug),
        None,
        None,
        Some("pub-po-ok-1"),
        Some(payload),
    )
    .await;
    assert_eq!(st_dup, StatusCode::CONFLICT);
}

#[tokio::test]
async fn t_5f_03_guest_tracking_and_payment_proof_end_to_end() {
    let (r, st) = setup_app().await;
    let f = create_fixture(&st, "proof").await;
    let tomorrow = (Utc::now().date_naive() + Duration::days(1)).to_string();

    let (_, created) = send(
        &r,
        Method::POST,
        &format!("/api/v1/public/tenants/{}/orders", f.slug),
        None,
        None,
        Some("pub-proof-ord-1"),
        Some(json!({
            "outlet_id": f.outlet_id, "order_type": "PRE_ORDER", "fulfillment_type": "PICKUP",
            "pickup_date": tomorrow, "customer_name": "Siti", "customer_phone": "0822222222",
            "items": [{ "product_variant_id": f.pub_variant_id, "qty": "1" }]
        })),
    )
    .await;
    let order_no = created["data"]["order_no"].as_str().unwrap();
    let token = created["data"]["tracking_token"].as_str().unwrap();

    // Short / wrong token -> 401 / 404
    let (bad, _) = send(
        &r,
        Method::GET,
        &format!(
            "/api/v1/public/tenants/{}/orders/{order_no}?token=short",
            f.slug
        ),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(bad, StatusCode::UNAUTHORIZED);
    let (wrong, _) = send(
        &r,
        Method::GET,
        &format!(
            "/api/v1/public/tenants/{}/orders/{order_no}?token={}",
            f.slug,
            "a".repeat(64)
        ),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(wrong, StatusCode::NOT_FOUND);

    // Valid tracking
    let (ok, trk) = send(
        &r,
        Method::GET,
        &format!(
            "/api/v1/public/tenants/{}/orders/{order_no}?token={token}",
            f.slug
        ),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(ok, StatusCode::OK, "track: {trk}");
    assert_eq!(trk["data"]["status"], "PENDING_PAYMENT");

    // Bad MIME / oversize rejected
    let (bad_mime, _) = send(
        &r,
        Method::POST,
        &format!(
            "/api/v1/public/tenants/{}/orders/{order_no}/payment-proof/upload-url",
            f.slug
        ),
        None,
        None,
        None,
        Some(json!({
            "tracking_token": token, "mime_type": "text/html", "size_bytes": 100
        })),
    )
    .await;
    assert_eq!(bad_mime, StatusCode::UNPROCESSABLE_ENTITY);

    // Valid presigned PUT URL (private bucket)
    let (up_st, up) = send(
        &r,
        Method::POST,
        &format!(
            "/api/v1/public/tenants/{}/orders/{order_no}/payment-proof/upload-url",
            f.slug
        ),
        None,
        None,
        None,
        Some(json!({
            "tracking_token": token, "mime_type": "image/jpeg", "size_bytes": 2048
        })),
    )
    .await;
    assert_eq!(up_st, StatusCode::CREATED, "upload url: {up}");
    assert!(up["data"]["object_key"]
        .as_str()
        .unwrap()
        .starts_with("private/"));
    let asset_id = up["data"]["asset_id"].as_str().unwrap();

    // Attach payment proof -> AWAITING_VERIFICATION
    let (pf_st, pf) = send(
        &r,
        Method::POST,
        &format!(
            "/api/v1/public/tenants/{}/orders/{order_no}/payment-proof",
            f.slug
        ),
        None,
        None,
        None,
        Some(json!({
            "tracking_token": token, "payment_method_id": f.pm_manual_id,
            "amount": "55000", "proof_asset_id": asset_id
        })),
    )
    .await;
    assert_eq!(pf_st, StatusCode::OK, "proof submit: {pf}");
    assert_eq!(pf["data"]["status"], "AWAITING_VERIFICATION");
    let payment_id = pf["data"]["payments"][0]["id"].as_str().unwrap();

    // Cashier verifies in W-08 tenant endpoint -> CONFIRMED
    let (_, list) = send(
        &r,
        Method::GET,
        "/api/v1/orders",
        Some(&f.tok),
        Some(&f.tid),
        None,
        None,
    )
    .await;
    let oid = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["order_no"] == order_no)
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let (ver_st, ver) = send(
        &r,
        Method::POST,
        &format!("/api/v1/orders/{oid}/payments/{payment_id}/verify"),
        Some(&f.tok),
        Some(&f.tid),
        None,
        Some(json!({ "decision": "APPROVE" })),
    )
    .await;
    assert_eq!(ver_st, StatusCode::OK, "verify: {ver}");
    assert_eq!(ver["data"]["status"], "CONFIRMED");
}

#[tokio::test]
async fn t_5f_04_cross_tenant_rls_and_optional_bearer_isolation() {
    let (r, st) = setup_app().await;
    let a = create_fixture(&st, "xa").await;
    let b = create_fixture(&st, "xb").await;
    let tomorrow = (Utc::now().date_naive() + Duration::days(1)).to_string();

    let (st_c, created) = send(
        &r,
        Method::POST,
        &format!("/api/v1/public/tenants/{}/orders", a.slug),
        Some(&a.tok),
        None,
        Some("pub-rls-ord-1"),
        Some(json!({
            "outlet_id": a.outlet_id, "order_type": "PRE_ORDER", "fulfillment_type": "PICKUP",
            "pickup_date": tomorrow, "customer_name": "Auth Cust", "customer_phone": "0833333333",
            "items": [{ "product_variant_id": a.pub_variant_id, "qty": "1" }]
        })),
    )
    .await;
    assert_eq!(st_c, StatusCode::CREATED, "auth order: {created}");
    let order_no = created["data"]["order_no"].as_str().unwrap();
    let token = created["data"]["tracking_token"].as_str().unwrap();

    // Cross-tenant tracking must fail
    let (xt, _) = send(
        &r,
        Method::GET,
        &format!(
            "/api/v1/public/tenants/{}/orders/{order_no}?token={token}",
            b.slug
        ),
        None,
        None,
        None,
        None,
    )
    .await;
    assert_eq!(xt, StatusCode::NOT_FOUND);

    // Optional BearerAuth linked global_user_id on tenant_customers
    let tid_uuid = uuid::Uuid::parse_str(&a.tid).unwrap();
    let uid = a.user_id;
    let linked: (i64,) = with_tenant_tx(&st.pg, tid_uuid, uid, move |mut tx| async move {
        let c = sqlx::query_as(
            "SELECT COUNT(*) FROM tenant_customers WHERE tenant_id=$1 AND global_user_id=$2",
        )
        .bind(tid_uuid)
        .bind(uid)
        .fetch_one(&mut *tx)
        .await?;
        Ok((c, tx))
    })
    .await
    .unwrap();
    assert_eq!(linked.0, 1);
}
