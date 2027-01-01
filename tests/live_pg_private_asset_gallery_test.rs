//! Live PostgreSQL integration test for `GET /api/v1/assets` role-scoped private asset gallery.
//! Verifies strict `INV-04`, `ADR-016` (`PRIBADI` isolation), outlet scoping, unlinked-only
//! scoping for `KITCHEN_WAREHOUSE`, forbidden kinds (`PRIVACY_EXPORT`), and cross-tenant isolation.

use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use craftelist_api::config::AppConfig;
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use serde_json::Value;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn test_cfg() -> AppConfig {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis = env::var("REDIS_URL").unwrap_or_else(|_| "redis://redis:6379/0".to_owned());
    let jwt = env::var("JWT_SECRET").unwrap_or_else(|_| "test-jwt-secret-32-chars-minimum!".to_owned());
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
        data_encryption_key: [9u8; 32],
        cors_allowed_origins: vec!["http://localhost:3102".to_owned()],
        s3_endpoint: "http://minio:9000".to_owned(),
        s3_public_endpoint: "http://localhost:9010".to_owned(),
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

async fn send_req(
    app: &axum::Router,
    uri: &str,
    token: &str,
    tenant_id: Uuid,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("X-Tenant-Id", tenant_id.to_string())
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 2 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

fn ids_of(v: &Value) -> Vec<String> {
    v["data"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x["id"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn test_live_pg_private_asset_gallery_rbac_and_isolation() {
    let cfg = test_cfg();
    let mig_url = env::var("MIGRATION_DATABASE_URL").unwrap_or_else(|_| cfg.database_url.clone());
    let mig_pool = PgPool::connect(&mig_url).await.expect("connect migration pg");
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&cfg.database_url)
        .await
        .expect("connect app pg");
    let redis = redis::Client::open(cfg.redis_url.as_str())
        .expect("redis client")
        .get_connection_manager()
        .await
        .expect("redis conn");
    let state = AppState {
        config: cfg.clone(),
        pg,
        redis,
        s3: S3Signer::from_config(&cfg),
    };
    let app = build_router(state).expect("build router");

    let suffix = Uuid::new_v4().simple().to_string()[..10].to_owned();
    let t_a = Uuid::now_v7();
    let t_b = Uuid::now_v7();
    let out_a = Uuid::now_v7();
    let out_b = Uuid::now_v7();
    let u_owner = Uuid::now_v7();
    let u_fin = Uuid::now_v7();
    let u_adm = Uuid::now_v7();
    let u_kit = Uuid::now_v7();
    let u_other_owner = Uuid::now_v7();

    let a_bisnis = Uuid::now_v7();
    let a_pribadi = Uuid::now_v7();
    let a_capex_out_b = Uuid::now_v7();
    let a_kit_own = Uuid::now_v7();
    let a_privacy = Uuid::now_v7();
    let a_tenant_b = Uuid::now_v7();
    let capex_b_id = Uuid::now_v7();
    let cash_bis_id = Uuid::now_v7();
    let cash_pri_id = Uuid::now_v7();

    for (uid, tag) in [
        (u_owner, "own"),
        (u_fin, "fin"),
        (u_adm, "adm"),
        (u_kit, "kit"),
        (u_other_owner, "ob"),
    ] {
        let email = format!("pag-{tag}-{suffix}@test.local");
        sqlx::query("INSERT INTO users (id, email, full_name, password_hash) VALUES ($1,$2,$3,'hash')")
            .bind(uid)
            .bind(&email)
            .bind(tag)
            .execute(&mig_pool)
            .await
            .unwrap();
    }
    for (tid, own, slug) in [
        (t_a, u_owner, format!("pag-a-{suffix}")),
        (t_b, u_other_owner, format!("pag-b-{suffix}")),
    ] {
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id) VALUES ($1,$2,$3,$4)")
            .bind(tid)
            .bind(&slug)
            .bind(&slug)
            .bind(own)
            .execute(&mig_pool)
            .await
            .unwrap();
    }
    for (uid, tid, role) in [
        (u_owner, t_a, "OWNER"),
        (u_fin, t_a, "FINANCE_ADMIN"),
        (u_adm, t_a, "ADMIN_OUTLET"),
        (u_kit, t_a, "KITCHEN_WAREHOUSE"),
        (u_other_owner, t_b, "OWNER"),
    ] {
        sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
            .bind(Uuid::now_v7())
            .bind(tid)
            .bind(uid)
            .bind(role)
            .execute(&mig_pool)
            .await
            .unwrap();
    }
    for (oid, code) in [(out_a, "OUT-A"), (out_b, "OUT-B")] {
        let qr = format!("qr-{code}-{suffix}");
        sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, qr_token, is_open) VALUES ($1,$2,$3,$3,$4,TRUE)")
            .bind(oid)
            .bind(t_a)
            .bind(code)
            .bind(&qr)
            .execute(&mig_pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO outlet_member_assignments (id, tenant_id, membership_id, outlet_id) \
         SELECT $1,$2,id,$3 FROM tenant_memberships WHERE tenant_id=$2 AND user_id=$4",
    )
    .bind(Uuid::now_v7())
    .bind(t_a)
    .bind(out_a)
    .bind(u_adm)
    .execute(&mig_pool)
    .await
    .unwrap();

    for (aid, tid, owner, kind, key) in [
        (a_bisnis, t_a, u_owner, "CASH_RECEIPT", format!("{t_a}/bis-{suffix}.png")),
        (a_pribadi, t_a, u_owner, "CASH_RECEIPT", format!("{t_a}/pri-{suffix}.png")),
        (a_capex_out_b, t_a, u_owner, "CASH_RECEIPT", format!("{t_a}/cpxb-{suffix}.png")),
        (a_kit_own, t_a, u_kit, "PAYMENT_PROOF", format!("{t_a}/kit-{suffix}.png")),
        (a_privacy, t_a, u_owner, "PRIVACY_EXPORT", format!("{t_a}/prv-{suffix}.json")),
        (a_tenant_b, t_b, u_other_owner, "CASH_RECEIPT", format!("{t_b}/tb-{suffix}.png")),
    ] {
        let mime = if kind == "PRIVACY_EXPORT" { "application/json" } else { "image/png" };
        sqlx::query(
            "INSERT INTO private_assets (id, tenant_id, owner_user_id, asset_kind, storage_bucket, object_key, mime_type, size_bytes) \
             VALUES ($1,$2,$3,$4::private_asset_kind,'craftelist-private-assets',$5,$6,1234)",
        )
        .bind(aid)
        .bind(tid)
        .bind(owner)
        .bind(kind)
        .bind(&key)
        .bind(mime)
        .execute(&mig_pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO cash_ledger_entries (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, notes, idempotency_key, proof_asset_id) \
         VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,'OPERATIONAL_EXPENSE'::cash_entry_kind,10000,NOW(),'Struk Listrik',$5,$4)",
    )
    .bind(cash_bis_id)
    .bind(t_a)
    .bind(out_a)
    .bind(a_bisnis)
    .bind(format!("pag-bis-{suffix}"))
    .execute(&mig_pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO cash_ledger_entries (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, notes, idempotency_key, proof_asset_id) \
         VALUES ($1,$2,$3,'PRIBADI'::expense_allocation,'OUT'::cash_direction,'OWNER_DRAW'::cash_entry_kind,50000,NOW(),'Prive Owner',$5,$4)",
    )
    .bind(cash_pri_id)
    .bind(t_a)
    .bind(out_a)
    .bind(a_pribadi)
    .bind(format!("pag-pri-{suffix}"))
    .execute(&mig_pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO capex_assets (id, tenant_id, outlet_id, name, purchase_date, acquisition_cost, salvage_value, proof_asset_id) \
         VALUES ($1,$2,$3,'Oven Outlet B',CURRENT_DATE,5000000,0,$4)",
    )
    .bind(capex_b_id)
    .bind(t_a)
    .bind(out_b)
    .bind(a_capex_out_b)
    .execute(&mig_pool)
    .await
    .unwrap();

    let tok_owner = issue_access_token(&cfg.jwt_secret, u_owner, "own@t", false, 15).unwrap();
    let tok_fin = issue_access_token(&cfg.jwt_secret, u_fin, "fin@t", false, 15).unwrap();
    let tok_adm = issue_access_token(&cfg.jwt_secret, u_adm, "adm@t", false, 15).unwrap();
    let tok_kit = issue_access_token(&cfg.jwt_secret, u_kit, "kit@t", false, 15).unwrap();
    let tok_b = issue_access_token(&cfg.jwt_secret, u_other_owner, "ob@t", false, 15).unwrap();

    let (st_own, body_own) = send_req(&app, "/api/v1/assets?asset_kinds=CASH_RECEIPT,PAYMENT_PROOF", &tok_owner, t_a).await;
    assert_eq!(st_own, StatusCode::OK, "owner body={body_own}");
    let own_ids = ids_of(&body_own);
    assert!(own_ids.contains(&a_bisnis.to_string()));
    assert!(own_ids.contains(&a_pribadi.to_string()));
    assert!(own_ids.contains(&a_capex_out_b.to_string()));
    assert!(own_ids.contains(&a_kit_own.to_string()));
    assert!(!own_ids.contains(&a_privacy.to_string()));
    assert!(!own_ids.contains(&a_tenant_b.to_string()));

    let (st_prv, _) = send_req(&app, "/api/v1/assets?asset_kinds=PRIVACY_EXPORT", &tok_owner, t_a).await;
    assert_eq!(st_prv, StatusCode::FORBIDDEN);

    let (st_fin, body_fin) = send_req(&app, "/api/v1/assets?asset_kinds=CASH_RECEIPT,PAYMENT_PROOF", &tok_fin, t_a).await;
    assert_eq!(st_fin, StatusCode::OK, "fin body={body_fin}");
    let fin_ids = ids_of(&body_fin);
    assert!(fin_ids.contains(&a_bisnis.to_string()));
    assert!(!fin_ids.contains(&a_pribadi.to_string()), "FINANCE_ADMIN must never see PRIBADI");

    let (st_adm, body_adm) = send_req(&app, "/api/v1/assets?asset_kinds=CASH_RECEIPT,PAYMENT_PROOF", &tok_adm, t_a).await;
    assert_eq!(st_adm, StatusCode::OK, "adm body={body_adm}");
    let adm_ids = ids_of(&body_adm);
    assert!(adm_ids.contains(&a_bisnis.to_string()));
    assert!(!adm_ids.contains(&a_pribadi.to_string()), "ADMIN_OUTLET must never see PRIBADI");
    assert!(!adm_ids.contains(&a_capex_out_b.to_string()), "ADMIN_OUTLET must never see Outlet B CapEx proof");

    let (st_kit_deny, _) = send_req(&app, "/api/v1/assets?asset_kinds=CASH_RECEIPT", &tok_kit, t_a).await;
    assert_eq!(st_kit_deny, StatusCode::FORBIDDEN);
    let (st_kit_ok, body_kit) = send_req(&app, "/api/v1/assets", &tok_kit, t_a).await;
    assert_eq!(st_kit_ok, StatusCode::OK, "kit body={body_kit}");
    assert_eq!(ids_of(&body_kit), vec![a_kit_own.to_string()]);

    let (st_b, body_b) = send_req(&app, "/api/v1/assets", &tok_b, t_b).await;
    assert_eq!(st_b, StatusCode::OK);
    assert_eq!(ids_of(&body_b), vec![a_tenant_b.to_string()]);

    // Cleanup synthetic records (temporarily disable append-only trigger inside single tx)
    let mut tx = mig_pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE cash_ledger_entries DISABLE TRIGGER trg_cash_ledger_append_only")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM cash_ledger_entries WHERE tenant_id = ANY($1)")
        .bind([t_a, t_b].as_slice())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE cash_ledger_entries ENABLE TRIGGER trg_cash_ledger_append_only")
        .execute(&mut *tx)
        .await
        .unwrap();
    for q in [
        "DELETE FROM capex_assets WHERE tenant_id = ANY($1)",
        "DELETE FROM private_assets WHERE tenant_id = ANY($1)",
        "DELETE FROM outlet_member_assignments WHERE tenant_id = ANY($1)",
        "DELETE FROM tenant_memberships WHERE tenant_id = ANY($1)",
        "DELETE FROM outlets WHERE tenant_id = ANY($1)",
        "DELETE FROM tenants WHERE id = ANY($1)",
    ] {
        sqlx::query(q).bind([t_a, t_b].as_slice()).execute(&mut *tx).await.unwrap();
    }
    sqlx::query("DELETE FROM users WHERE id = ANY($1)")
        .bind([u_owner, u_fin, u_adm, u_kit, u_other_owner].as_slice())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
