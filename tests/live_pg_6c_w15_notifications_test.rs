use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::worker::notifications_job::enqueue_inventory_alerts;
use craftelist_api::{build_router, AppState};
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
    tid: Option<Uuid>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = tok {
        b = b.header("Authorization", format!("Bearer {t}"));
    }
    if let Some(id) = tid {
        b = b.header("X-Tenant-Id", id.to_string());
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
    (
        st,
        serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
    )
}

struct Fix6c {
    ta: Uuid,
    tb: Uuid,
    own_a: Uuid,
    own_b: Uuid,
    order_po_a: Uuid,
}

async fn seed_fix(st: &AppState) -> Fix6c {
    let hex = Uuid::now_v7().simple().to_string();
    let sfx = hex[hex.len() - 8..].to_owned();
    let (own_a, own_b) = (Uuid::now_v7(), Uuid::now_v7());
    let (ta, tb) = (Uuid::now_v7(), Uuid::now_v7());
    let (out_a, cat, unit, item, order_po_a) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let slug_a = format!("t6c-{sfx}");
    let slug_b = format!("t6c-b-{sfx}");
    let sfx_c = sfx.clone();

    with_auth_tx(&st.pg, move |mut tx| async move {
        for (u, em) in [
            (own_a, format!("oa6c-{sfx_c}@t.local")),
            (own_b, format!("ob6c-{sfx_c}@t.local")),
        ] {
            sqlx::query("INSERT INTO users (id,email,password_hash,full_name,platform_role) VALUES ($1,$2,'$argon2id$v=19$m=19456,t=2,p=1$t$t','U','USER')")
                .bind(u).bind(em).execute(&mut *tx).await?;
        }
        for (tid, sl, own) in [(ta, &slug_a, own_a), (tb, &slug_b, own_b)] {
            sqlx::query("INSERT INTO tenants (id,slug,business_name,owner_user_id,status) VALUES ($1,$2,'Bakery 6C',$3,'ACTIVE')")
                .bind(tid).bind(sl).bind(own).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO tenant_memberships (id,tenant_id,user_id,role,is_active) VALUES ($1,$2,$3,'OWNER'::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(tid).bind(own).execute(&mut *tx).await?;
        }
        Ok(((), tx))
    })
    .await
    .expect("auth");

    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query("INSERT INTO outlets (id,tenant_id,code,name,address,city,is_open,qr_token) VALUES ($1,$2,'O6C','Outlet 6C','Jl T','Bandung',TRUE,$3)")
            .bind(out_a).bind(ta).bind(format!("qr6c-{sfx}")).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO categories (id,tenant_id,category_scope,name) VALUES ($1,$2,'INVENTORY','Bahan')")
            .bind(cat).bind(ta).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO units (id,tenant_id,code,name,dimension,is_base_unit) VALUES ($1,$2,'gr','Gram','MASS'::unit_dimension,TRUE)")
            .bind(unit).bind(ta).execute(&mut *tx).await?;
        // min_stock_alert = 100 with 0 lots triggers LOW_STOCK alert in worker
        sqlx::query("INSERT INTO inventory_items (id,tenant_id,sku_code,name,item_type,category_id,base_unit_id,reference_unit_cost,min_stock_alert) VALUES ($1,$2,'LOW6C','Ragi 6C','RAW_MATERIAL',$3,$4,100,100)")
            .bind(item).bind(ta).bind(cat).bind(unit).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO orders (id,tenant_id,outlet_id,order_no,channel,order_type,fulfillment_type,status,pickup_date,subtotal_amount,total_amount,paid_amount,idempotency_key) \
             VALUES ($1,$2,$3,$4,'WEB_POS'::order_channel,'PRE_ORDER'::order_type,'PICKUP'::order_fulfillment_type,'PENDING_PAYMENT'::order_status,CURRENT_DATE+2,100000,100000,50000,$5)",
        )
        .bind(order_po_a).bind(ta).bind(out_a).bind(format!("PO-6C-{sfx}")).bind(format!("idem-6c-{sfx}")).execute(&mut *tx).await?;
        Ok(((), tx))
    })
    .await
    .expect("tenant");

    Fix6c {
        ta,
        tb,
        own_a,
        own_b,
        order_po_a,
    }
}

#[tokio::test]
async fn t_6c_01_device_tokens_and_worker_24h_dedup_cooldown() {
    let (app, st) = setup_app().await;
    let fx = seed_fix(&st).await;
    let tok_a = issue_access_token(&st.config.jwt_secret, fx.own_a, "USER", false, 15).unwrap();
    let tok_val = format!("fcm-test-token-{}", Uuid::now_v7().simple());

    // 1. Register device token (201) & delete (200)
    let (st_reg, body_reg) = json_req(
        &app,
        "POST",
        "/api/v1/auth/me/device-tokens",
        Some(&tok_a),
        None,
        Some(json!({
            "platform": "WEB",
            "fcm_token": tok_val,
            "device_label": "Browser Test 6C"
        })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::CREATED, "reg: {body_reg}");
    let tid_tok = body_reg["data"]["id"].as_str().unwrap();

    let (st_del, _) = json_req(
        &app,
        "DELETE",
        &format!("/api/v1/auth/me/device-tokens/{tid_tok}"),
        Some(&tok_a),
        None,
        None,
    )
    .await;
    assert_eq!(st_del, StatusCode::OK);

    // 2. Worker enqueue_inventory_alerts: 2nd run immediately after must NOT duplicate within 24h
    let first = enqueue_inventory_alerts(&st.pg).await.expect("worker 1");
    assert!(
        first >= 1,
        "expected at least 1 alert enqueued, got {first}"
    );
    let second = enqueue_inventory_alerts(&st.pg).await.expect("worker 2");
    assert_eq!(
        second, 0,
        "24h dedup cooldown must suppress duplicate alerts"
    );
}

#[tokio::test]
async fn t_6c_02_digital_receipt_po_status_whatsapp_and_rls() {
    let (app, st) = setup_app().await;
    let fx = seed_fix(&st).await;
    let tok_a = issue_access_token(&st.config.jwt_secret, fx.own_a, "USER", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, fx.own_b, "USER", false, 15).unwrap();

    // 1. Send DIGITAL_RECEIPT via WhatsApp with explicit phone (masked + wa.me URL)
    let (st_wa, body_wa) = json_req(
        &app,
        "POST",
        &format!("/api/v1/orders/{}/notifications/send", fx.order_po_a),
        Some(&tok_a),
        Some(fx.ta),
        Some(json!({
            "channel": "WHATSAPP",
            "event_type": "DIGITAL_RECEIPT",
            "recipient": "081234567890"
        })),
    )
    .await;
    assert_eq!(st_wa, StatusCode::CREATED, "wa: {body_wa}");
    assert_eq!(body_wa["data"]["status"], "QUEUED");
    assert_eq!(body_wa["data"]["recipient_masked"], "081***890");
    assert!(body_wa["data"]["whatsapp_share_url"]
        .as_str()
        .unwrap()
        .starts_with("https://wa.me/6281234567890?text="));

    // 2. Send PO_READY via EMAIL (masked)
    let (st_em, body_em) = json_req(
        &app,
        "POST",
        &format!("/api/v1/orders/{}/notifications/send", fx.order_po_a),
        Some(&tok_a),
        Some(fx.ta),
        Some(json!({
            "channel": "EMAIL",
            "event_type": "PO_READY",
            "recipient": "budi.santoso@example.com"
        })),
    )
    .await;
    assert_eq!(st_em, StatusCode::CREATED, "email: {body_em}");
    assert_eq!(body_em["data"]["recipient_masked"], "bu***@example.com");
    assert!(body_em["data"]["whatsapp_share_url"].is_null());

    // 3. Tenant A sees >= 2 logs; Tenant B sees 0 (RLS isolation)
    let (st_la, body_la) = json_req(
        &app,
        "GET",
        "/api/v1/notifications/logs?per_page=20",
        Some(&tok_a),
        Some(fx.ta),
        None,
    )
    .await;
    assert_eq!(st_la, StatusCode::OK);
    assert!(body_la["data"].as_array().unwrap().len() >= 2);

    let (st_lb, body_lb) = json_req(
        &app,
        "GET",
        "/api/v1/notifications/logs?per_page=20",
        Some(&tok_b),
        Some(fx.tb),
        None,
    )
    .await;
    assert_eq!(st_lb, StatusCode::OK);
    assert_eq!(body_lb["data"].as_array().unwrap().len(), 0);
}
