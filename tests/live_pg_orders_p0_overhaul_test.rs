use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use chrono::{Duration, Utc};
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

async fn setup() -> (axum::Router, AppState) {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL");
    let redis_url = env::var("REDIS_URL").expect("REDIS_URL");
    let jwt = env::var("JWT_SECRET").expect("JWT_SECRET");
    let cfg = AppConfig {
        app_host: "127.0.0.1".to_owned(),
        app_port: 8080,
        database_url: db.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt,
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(),
        data_encryption_key: [6u8; 32],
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
    };
    let pg = PgPoolOptions::new().max_connections(5).connect(&db).await.unwrap();
    let redis = redis::Client::open(redis_url.as_str()).unwrap().get_connection_manager().await.unwrap();
    let s3 = S3Signer::from_config(&cfg);
    let st = AppState { config: cfg, pg, redis, s3 };
    (build_router(st.clone()).unwrap(), st)
}

async fn req_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    tok: Option<&str>,
    tid: Option<Uuid>,
    idem: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(tk) = tok { b = b.header("Authorization", format!("Bearer {tk}")); }
    if let Some(t) = tid { b = b.header("X-Tenant-Id", t.to_string()); }
    if let Some(k) = idem { b = b.header("Idempotency-Key", k); }
    let req = if let Some(v) = body {
        b.header("Content-Type", "application/json").body(Body::from(v.to_string())).unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})))
}

#[tokio::test]
async fn live_pg_orders_enh17_guards_and_isolation() {
    let (app, st) = setup().await;
    let hex = Uuid::now_v7().simple().to_string();
    let tag = &hex[hex.len() - 8..];
    let (ta, tb) = (Uuid::now_v7(), Uuid::now_v7());
    let (own_a, own_b) = (Uuid::now_v7(), Uuid::now_v7());
    let (slug_a, out_a, wh_a, loc_a) = (format!("orda-{tag}"), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (out_b, unit_a, pcat_a, icat_a) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (fg_a, prod_a, var_a, lot_a) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (cash_pm, trf_pm, dyn_pm, cust_a) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());

    let slug_a_c = slug_a.clone();
    with_auth_tx(&st.pg, |mut tx| async move {
        for (uid, em) in [(own_a, format!("oa-{tag}@t.local")), (own_b, format!("ob-{tag}@t.local"))] {
            sqlx::query("INSERT INTO users (id,email,password_hash,full_name) VALUES ($1,$2,'h','Owner')")
                .bind(uid).bind(em).execute(&mut *tx).await.unwrap();
        }
        sqlx::query("INSERT INTO tenants (id,slug,business_name,owner_user_id,status,timezone) VALUES ($1,$2,'Order A',$3,'ACTIVE','Asia/Jakarta')")
            .bind(ta).bind(&slug_a_c).bind(own_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tenants (id,slug,business_name,owner_user_id,status,timezone) VALUES ($1,$2,'Order B',$3,'ACTIVE','Asia/Jakarta')")
            .bind(tb).bind(format!("ordb-{tag}")).bind(own_b).execute(&mut *tx).await.unwrap();
        for (tid, uid) in [(ta, own_a), (tb, own_b)] {
            sqlx::query("INSERT INTO tenant_memberships (id,tenant_id,user_id,role,is_active) VALUES ($1,$2,$3,'OWNER'::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(tid).bind(uid).execute(&mut *tx).await.unwrap();
        }
        Ok(((), tx))
    }).await.unwrap();

    with_tenant_tx(&st.pg, tb, own_b, move |mut tx| async move {
        sqlx::query("INSERT INTO outlets (id,tenant_id,code,name,address,city,is_open,qr_token) VALUES ($1,$2,'OB','Out B','Jl B','Bandung',TRUE,$3)")
            .bind(out_b).bind(tb).bind(format!("qrb-{out_b}")).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();

    let qr_a = format!("qra-{tag}");
    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query("INSERT INTO outlets (id,tenant_id,code,name,address,city,is_open,daily_po_quota,po_reservation_ttl_minutes,qr_token) VALUES ($1,$2,'OA','Out A','Jl A','Bandung',TRUE,10,60,$3)")
            .bind(out_a).bind(ta).bind(&qr_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO cashier_shifts (id,tenant_id,outlet_id,cashier_user_id,device_id,opened_at,opening_cash,status) VALUES ($1,$2,$3,$4,'DEV',NOW(),100000,'OPEN'::cashier_shift_status)")
            .bind(Uuid::now_v7()).bind(ta).bind(out_a).bind(own_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO warehouses (id,tenant_id,outlet_id,code,name) VALUES ($1,$2,$3,'WH','Main')")
            .bind(wh_a).bind(ta).bind(out_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO storage_locations (id,tenant_id,warehouse_id,code,name,temperature_zone) VALUES ($1,$2,$3,'L1','Rack','AMBIENT')")
            .bind(loc_a).bind(ta).bind(wh_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO units (id,tenant_id,code,name,dimension,is_base_unit) VALUES ($1,$2,'pcs','Pcs','COUNT'::unit_dimension,TRUE)")
            .bind(unit_a).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO categories (id,tenant_id,category_scope,name) VALUES ($1,$2,'PRODUCT','Kue')")
            .bind(pcat_a).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO categories (id,tenant_id,category_scope,name) VALUES ($1,$2,'INVENTORY','FG')")
            .bind(icat_a).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO inventory_items (id,tenant_id,category_id,base_unit_id,sku_code,name,item_type,reference_unit_cost) VALUES ($1,$2,$3,$4,'FG-1','Kue','FINISHED_GOOD',10000)")
            .bind(fg_a).bind(ta).bind(icat_a).bind(unit_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO inventory_lots (id,tenant_id,outlet_id,storage_location_id,inventory_item_id,source_type,lot_code,expiry_date,qty_initial,qty_remaining,actual_unit_cost,initial_total_value,remaining_value) VALUES ($1,$2,$3,$4,$5,'PRODUCTION','LOT1',CURRENT_DATE+10,20,20,10000,200000,200000)")
            .bind(lot_a).bind(ta).bind(out_a).bind(loc_a).bind(fg_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO products (id,tenant_id,category_id,name,slug,is_ready_stock_enabled,is_preorder_enabled,is_published_storefront) VALUES ($1,$2,$3,'Brownies','brownies',TRUE,TRUE,TRUE)")
            .bind(prod_a).bind(ta).bind(pcat_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO product_variants (id,tenant_id,product_id,linked_inventory_item_id,sku_code,name,selling_price,product_fulfillment_mode,po_quota_weight,prep_time_minutes,is_active) VALUES ($1,$2,$3,$4,'BRN-1','Reg',50000,'HYBRID',2,0,TRUE)")
            .bind(var_a).bind(ta).bind(prod_a).bind(fg_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO payment_methods (id,tenant_id,code,name,channel_type,is_offline_allowed,requires_manual_verification,is_active) VALUES ($1,$2,'CASH','Tunai','CASH'::payment_channel_type,TRUE,FALSE,TRUE)")
            .bind(cash_pm).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO payment_methods (id,tenant_id,code,name,channel_type,is_offline_allowed,requires_manual_verification,is_active) VALUES ($1,$2,'TRF','Transfer','MANUAL_TRANSFER'::payment_channel_type,FALSE,TRUE,TRUE)")
            .bind(trf_pm).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO payment_methods (id,tenant_id,code,name,channel_type,is_offline_allowed,requires_manual_verification,is_active) VALUES ($1,$2,'DYN','DynQRIS','DYNAMIC_QRIS'::payment_channel_type,FALSE,FALSE,TRUE)")
            .bind(dyn_pm).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tenant_customers (id,tenant_id,display_name,phone,email) VALUES ($1,$2,'Budi Santoso','081234567890','budi@demo.local')")
            .bind(cust_a).bind(ta).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();

    let tok_a = issue_access_token(&st.config.jwt_secret, own_a, "oa@t.local", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, own_b, "ob@t.local", false, 15).unwrap();
    let today = Utc::now().date_naive();
    let tomorrow = today + Duration::days(1);
    let yesterday = today - Duration::days(1);

    // P0-10: reject past date quota + test bulk + is_closed blocks PO
    let (sc, _) = req_json(&app, "PUT", "/api/v1/po-quotas", Some(&tok_a), Some(ta), None,
        Some(json!({"outlet_id": out_a, "target_date": yesterday.to_string(), "quota_limit": 10}))).await;
    assert_eq!(sc, StatusCode::UNPROCESSABLE_ENTITY, "past quota date must be rejected");

    let (sc, bulk) = req_json(&app, "POST", "/api/v1/po-quotas/bulk", Some(&tok_a), Some(ta), None,
        Some(json!({"outlet_id": out_a, "date_from": tomorrow.to_string(), "date_to": (tomorrow + Duration::days(3)).to_string(), "quota_limit": 4, "skip_weekdays": []}))).await;
    assert_eq!(sc, StatusCode::OK, "bulk quota failed: {bulk}");
    assert_eq!(bulk["data"]["affected_count"].as_i64(), Some(4));

    let closed_date = tomorrow + Duration::days(1);
    let (sc, _) = req_json(&app, "PUT", "/api/v1/po-quotas", Some(&tok_a), Some(ta), None,
        Some(json!({"outlet_id": out_a, "target_date": closed_date.to_string(), "quota_limit": 10, "is_closed": true}))).await;
    assert_eq!(sc, StatusCode::OK);
    let (sc, _) = req_json(&app, "POST", "/api/v1/orders", Some(&tok_a), Some(ta), Some(&format!("k-po-closed-{tag}")),
        Some(json!({"outlet_id": out_a, "customer_id": cust_a, "channel": "WEB_POS", "order_type": "PRE_ORDER", "fulfillment_type": "PICKUP", "pickup_date": closed_date.to_string(), "items": [{"product_variant_id": var_a, "qty": "1"}]}))).await;
    assert_eq!(sc, StatusCode::CONFLICT, "closed PO date must block new PO");

    // P0-4 + P0-8: Create PO, pay DP, transition READY, atomic complete_if_paid
    let (sc, po_res) = req_json(&app, "POST", "/api/v1/orders", Some(&tok_a), Some(ta), Some(&format!("k-po-ok-{tag}")),
        Some(json!({"outlet_id": out_a, "customer_id": cust_a, "channel": "WEB_POS", "order_type": "PRE_ORDER", "fulfillment_type": "PICKUP", "pickup_date": tomorrow.to_string(), "items": [{"product_variant_id": var_a, "qty": "1"}]}))).await;
    assert_eq!(sc, StatusCode::CREATED, "PO create failed: {po_res}");
    let po_id = Uuid::parse_str(po_res["data"]["id"].as_str().unwrap()).unwrap();
    let (sc, _) = req_json(&app, "POST", &format!("/api/v1/orders/{po_id}/payments"), Some(&tok_a), Some(ta), Some(&format!("k-po-dp-{tag}")),
        Some(json!({"payment_method_id": cash_pm, "payment_kind": "DEPOSIT_DP", "amount": "20000"}))).await;
    assert_eq!(sc, StatusCode::CREATED);
    for target in ["IN_PRODUCTION", "READY"] {
        let (sc, _) = req_json(&app, "PATCH", &format!("/api/v1/orders/{po_id}/status"), Some(&tok_a), Some(ta), None,
            Some(json!({"target_status": target}))).await;
        assert_eq!(sc, StatusCode::OK);
    }
    let (sc, _) = req_json(&app, "POST", &format!("/api/v1/orders/{po_id}/payments"), Some(&tok_a), Some(ta), Some(&format!("k-po-final-{tag}")),
        Some(json!({"payment_method_id": cash_pm, "payment_kind": "BALANCE_SETTLEMENT", "amount": "30000", "complete_if_paid": true}))).await;
    assert_eq!(sc, StatusCode::CREATED);
    let (sc, det) = req_json(&app, "GET", &format!("/api/v1/orders/{po_id}"), Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(det["data"]["status"].as_str(), Some("COMPLETED"), "complete_if_paid must atomically complete READY order");
    assert_eq!(det["data"]["customer_email"].as_str(), Some("budi@demo.local"));

    // P0-9: Guest payment-proof must reject gateway channel & NOT regress CONFIRMED/COMPLETED
    let track_tok = "tracktoken1234567890abcdef123456";
    let token_hash = {
        use sha2::{Digest, Sha256};
        hex::encode(Sha256::digest(track_tok.as_bytes()))
    };
    let proof_asset = Uuid::now_v7();
    let order_no_po = po_res["data"]["order_no"].as_str().unwrap().to_owned();
    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query("UPDATE orders SET tracking_token_hash=$3 WHERE id=$1 AND tenant_id=$2")
            .bind(po_id).bind(ta).bind(&token_hash).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO private_assets (id,tenant_id,owner_user_id,asset_kind,storage_bucket,object_key,mime_type,size_bytes) VALUES ($1,$2,$3,'PAYMENT_PROOF'::private_asset_kind,'b',$4,'image/png',100)")
            .bind(proof_asset).bind(ta).bind(own_a).bind(format!("private/{ta}/{proof_asset}.png")).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
    let (sc, _) = req_json(&app, "POST", &format!("/api/v1/public/tenants/{slug_a}/orders/{order_no_po}/payment-proof"), None, None, None,
        Some(json!({"tracking_token": track_tok, "payment_method_id": dyn_pm, "proof_asset_id": proof_asset, "amount": "10000"}))).await;
    assert_eq!(sc, StatusCode::UNPROCESSABLE_ENTITY, "guest proof must reject gateway channel");
    let (sc, _) = req_json(&app, "POST", &format!("/api/v1/public/tenants/{slug_a}/orders/{order_no_po}/payment-proof"), None, None, None,
        Some(json!({"tracking_token": track_tok, "payment_method_id": trf_pm, "proof_asset_id": proof_asset, "amount": "10000"}))).await;
    assert_eq!(sc, StatusCode::OK);
    let (_, det2) = req_json(&app, "GET", &format!("/api/v1/orders/{po_id}"), Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(det2["data"]["status"].as_str(), Some("COMPLETED"), "guest proof must NEVER regress COMPLETED order");

    // P1-3: Notification order_id link, email fallback, 15m dedup cooldown & force_resend
    let (sc, n1) = req_json(&app, "POST", &format!("/api/v1/orders/{po_id}/notifications/send"), Some(&tok_a), Some(ta), None,
        Some(json!({"channel": "EMAIL", "event_type": "DIGITAL_RECEIPT"}))).await;
    assert_eq!(sc, StatusCode::CREATED, "email fallback failed: {n1}");
    let (sc, _) = req_json(&app, "POST", &format!("/api/v1/orders/{po_id}/notifications/send"), Some(&tok_a), Some(ta), None,
        Some(json!({"channel": "EMAIL", "event_type": "DIGITAL_RECEIPT"}))).await;
    assert_eq!(sc, StatusCode::CONFLICT, "duplicate notif <15m must return 409");
    let (sc, _) = req_json(&app, "POST", &format!("/api/v1/orders/{po_id}/notifications/send"), Some(&tok_a), Some(ta), None,
        Some(json!({"channel": "EMAIL", "event_type": "DIGITAL_RECEIPT", "force_resend": true}))).await;
    assert_eq!(sc, StatusCode::CREATED);
    let (sc, logs) = req_json(&app, "GET", &format!("/api/v1/notifications/logs?order_id={po_id}"), Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(sc, StatusCode::OK);
    // 2 auto status logs (PO_IN_PRODUCTION + PO_READY, masked phone) + 2 manual DIGITAL_RECEIPT emails = 4.
    let log_arr = logs["data"].as_array().unwrap();
    assert_eq!(log_arr.len(), 4, "expected 4 linked notification logs: {logs}");
    for entry in log_arr {
        assert_ne!(entry["recipient_masked"].as_str(), Some(po_id.to_string().as_str()), "must never store raw order UUID");
    }

    // P0-8 + Cross-tenant isolation on /orders/summary, multi-status CSV & /orders?q=
    let (sc, sum_a) = req_json(&app, "GET", "/api/v1/orders/summary?q=Budi", Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(sc, StatusCode::OK, "summary failed: {sum_a}");
    assert_eq!(sum_a["data"]["total"].as_i64(), Some(1));
    assert_eq!(sum_a["data"]["completed_count"].as_i64(), Some(1));
    assert_eq!(sum_a["data"]["pending_payment_count"].as_i64(), Some(0));
    assert_eq!(sum_a["data"]["awaiting_verification_count"].as_i64(), Some(0));
    assert_eq!(sum_a["data"]["voided_count"].as_i64(), Some(0));
    assert_eq!(sum_a["data"]["refunded_count"].as_i64(), Some(0));
    assert_eq!(sum_a["data"]["expired_count"].as_i64(), Some(0));
    assert_eq!(sum_a["data"]["gross_total"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(50000));
    let (sc, csv_match) = req_json(&app, "GET", "/api/v1/orders?q=Budi&status=READY,COMPLETED", Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(csv_match["meta"]["total"].as_i64(), Some(1), "CSV READY,COMPLETED must match COMPLETED order");
    let (sc, csv_miss) = req_json(&app, "GET", "/api/v1/orders?q=Budi&status=CONFIRMED,IN_PRODUCTION", Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(csv_miss["meta"]["total"].as_i64(), Some(0), "CSV CONFIRMED,IN_PRODUCTION must exclude COMPLETED order");
    let (sc, sum_b) = req_json(&app, "GET", "/api/v1/orders/summary", Some(&tok_b), Some(tb), None, None).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(sum_b["data"]["total"].as_i64(), Some(0), "cross-tenant summary must be 0");
}
