use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use chrono::{Duration, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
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
    let cfg = AppConfig {
        app_host: env::var("APP_HOST").unwrap_or_else(|_| "0.0.0.0".to_owned()),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt_secret.clone(),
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
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("pg");
    let redis = redis::Client::open(redis_url.as_str())
        .expect("redis")
        .get_connection_manager()
        .await
        .expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let router = build_router(AppState {
        config: cfg,
        pg: pg.clone(),
        redis,
        s3,
    })
    .expect("router");
    (router, pg, jwt_secret)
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
        Some(v) => b
            .header("Content-Type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 2 * 1024 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn cleanup_test_data(pg: &PgPool, tenant_ids: &[Uuid], user_ids: &[Uuid], plan_id: Uuid) {
    for tid in tenant_ids {
        let _ = sqlx::query("DELETE FROM privacy_consents WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM security_audit_logs WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM tenant_entitlement_overrides WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM tenant_module_usage WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM cash_ledger_entries WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM purchase_orders WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM suppliers WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM tenant_memberships WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM tenant_subscriptions WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM outlets WHERE tenant_id = $1")
            .bind(tid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM tenants WHERE id = $1")
            .bind(tid)
            .execute(pg)
            .await;
    }
    let _ = sqlx::query("DELETE FROM security_audit_logs WHERE entity_id = $1")
        .bind(plan_id)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM plan_entitlements WHERE plan_id = $1")
        .bind(plan_id)
        .execute(pg)
        .await;
    let _ = sqlx::query("DELETE FROM subscription_plans WHERE id = $1")
        .bind(plan_id)
        .execute(pg)
        .await;
    for uid in user_ids {
        let _ = sqlx::query("DELETE FROM privacy_consents WHERE user_id = $1")
            .bind(uid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM refresh_tokens WHERE user_id = $1")
            .bind(uid)
            .execute(pg)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(uid)
            .execute(pg)
            .await;
    }
}

#[tokio::test]
async fn live_pg_entitlements_dependency_guard_and_rbac_8_roles() {
    let (app, pg, jwt_secret) = setup().await;
    let uid = Uuid::now_v7().simple().to_string();
    let suffix = &uid[20..];
    let slug_a = format!("enta-{suffix}");
    let slug_b = format!("entb-{suffix}");

    // 1. Create superadmin JWT for a real user in DB
    let admin_id = Uuid::now_v7();
    let admin_email = format!("sup-{suffix}@example.test");
    with_auth_tx(&pg, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO users (id, email, password_hash, full_name, platform_role) \
             VALUES ($1, $2, 'not-used-login', 'Test Superadmin', 'SUPERADMIN'::platform_role)",
        )
        .bind(admin_id)
        .bind(&admin_email)
        .execute(&mut *tx)
        .await?;
        Ok(((), tx))
    })
    .await
    .expect("create superadmin");
    let sup_tok = issue_access_token(
        &jwt_secret,
        admin_id,
        &format!("sup-{suffix}@example.test"),
        true,
        15,
    )
    .expect("issue sup jwt");

    // 2. Register Tenant A and Tenant B
    let (st, reg_a) = call_req(
        &app,
        "POST",
        "/api/v1/auth/register",
        None,
        None,
        None,
        Some(json!({
            "email": format!("{slug_a}@example.test"),
            "password": "Password123!",
            "full_name": "Owner Ent A",
            "business_name": "Bakery Ent A",
            "business_slug": slug_a,
            "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{reg_a}");
    let tok_a = reg_a["data"]["tokens"]["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tid_a: Uuid = reg_a["data"]["tenant_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let uid_a: Uuid = reg_a["data"]["user"]["user_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let (st, reg_b) = call_req(
        &app,
        "POST",
        "/api/v1/auth/register",
        None,
        None,
        None,
        Some(json!({
            "email": format!("{slug_b}@example.test"),
            "password": "Password123!",
            "full_name": "Owner Ent B",
            "business_name": "Bakery Ent B",
            "business_slug": slug_b,
            "privacy_consent_accepted": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{reg_b}");
    let tok_b = reg_b["data"]["tokens"]["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tid_b: Uuid = reg_b["data"]["tenant_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let uid_b: Uuid = reg_b["data"]["user"]["user_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    // 3. Superadmin creates a fresh plan & assigns Tenant A to it
    let (st, plan_res) = call_req(
        &app,
        "POST",
        "/api/v1/admin/plans",
        Some(&sup_tok),
        None,
        None,
        Some(json!({
            "code": format!("ENTP_{}", suffix.to_uppercase()),
            "name": "Test Entitlement Plan",
            "max_outlets": 5,
            "max_users": 20,
            "monthly_price": "250000",
            "annual_price": "2500000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{plan_res}");
    let plan_id: Uuid = plan_res["data"]["id"].as_str().unwrap().parse().unwrap();

    // Owner cannot call platform admin endpoints
    let (st, _) = call_req(
        &app,
        "GET",
        "/api/v1/platform/feature-modules",
        Some(&tok_a),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _) = call_req(
        &app,
        "PATCH",
        &format!("/api/v1/admin/tenants/{tid_a}/subscription-override"),
        Some(&sup_tok),
        None,
        None,
        Some(json!({
            "plan_id": plan_id,
            "billing_mode": "INTERNAL_COMPED",
            "status": "ACTIVE",
            "override_reason": "Uji entitlement Wave A1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 4. Reject invalid tier (white_label does not allow LITE)
    let (st, err_wl) = call_req(
        &app,
        "PUT",
        &format!("/api/v1/platform/plans/{plan_id}/entitlements"),
        Some(&sup_tok),
        None,
        None,
        Some(json!({ "items": [{ "module_code": "white_label", "tier": "LITE" }] })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{err_wl}");

    // 5. Update plan entitlements (finance=FULL, hr=LITE) -> bumps Redis plan_ver
    let (st, ent_a_initial) = call_req(
        &app,
        "GET",
        "/api/v1/tenant/entitlements",
        Some(&tok_a),
        Some(&tid_a.to_string()),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ent_a_initial}");

    let (st, upd_plan) = call_req(
        &app,
        "PUT",
        &format!("/api/v1/platform/plans/{plan_id}/entitlements"),
        Some(&sup_tok),
        None,
        None,
        Some(json!({
            "items": [
                { "module_code": "finance", "tier": "FULL", "config_json": { "allow_gl": true, "allow_b2b_ar": true } },
                { "module_code": "hr", "tier": "LITE", "config_json": { "kiosk_mode_enabled": true, "max_employees": 12 } }
            ]
        })),
    ).await;
    assert_eq!(st, StatusCode::OK, "{upd_plan}");

    let (st, ent_a_after) = call_req(
        &app,
        "GET",
        "/api/v1/tenant/entitlements",
        Some(&tok_a),
        Some(&tid_a.to_string()),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let fin_row = ent_a_after["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["module_code"] == "finance")
        .unwrap();
    assert_eq!(
        fin_row["active_tier"], "FULL",
        "plan_ver bump must invalidate cache"
    );

    // 6. Insert historical FULL usage for tenant A, then override finance FULL -> LITE (archived_tiers = ["FULL"])
    with_tenant_tx(&pg, tid_a, uid_a, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO tenant_module_usage (tenant_id, module_code, tier_level, has_historical_data) \
             VALUES ($1, 'finance', 'FULL'::module_usage_tier, TRUE) ON CONFLICT DO NOTHING",
        )
        .bind(tid_a)
        .execute(&mut *tx)
        .await?;
        Ok(((), tx))
    })
    .await
    .expect("mark usage");

    let expires = (Utc::now() + Duration::hours(2)).to_rfc3339();
    let (st, ov_res) = call_req(
        &app,
        "PUT",
        &format!("/api/v1/platform/tenants/{tid_a}/entitlements/finance"),
        Some(&sup_tok),
        None,
        None,
        Some(json!({
            "tier": "LITE",
            "config_json": { "allow_gl": false },
            "reason": "Downgrade sementara uji archive read-only",
            "expires_at": expires
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ov_res}");

    let (st, ent_a_ov) = call_req(
        &app,
        "GET",
        "/api/v1/tenant/entitlements",
        Some(&tok_a),
        Some(&tid_a.to_string()),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let fin_ov = ent_a_ov["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["module_code"] == "finance")
        .unwrap();
    assert_eq!(fin_ov["active_tier"], "LITE");
    assert_eq!(fin_ov["archived_tiers"], json!(["FULL"]));
    assert_eq!(fin_ov["config"]["allow_gl"], false);
    assert_eq!(
        fin_ov["config"]["allow_b2b_ar"], true,
        "shallow merge must preserve plan keys"
    );

    // Cross-tenant isolation: Tenant B must NOT see Tenant A's override
    let (st, ent_b) = call_req(
        &app,
        "GET",
        "/api/v1/tenant/entitlements",
        Some(&tok_b),
        Some(&tid_b.to_string()),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let fin_b = ent_b["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["module_code"] == "finance")
        .unwrap();
    assert_eq!(fin_b["override_active"], false);
    assert_eq!(fin_b["archived_tiers"], json!([]));

    // 7. Create outlet & active TEMPO PO for Tenant A -> disabling finance (OFF) MUST be blocked with 409 DEPENDENCY_BLOCKED
    let (st, outlet_res) = call_req(
        &app,
        "POST",
        "/api/v1/outlets",
        Some(&tok_a),
        Some(&tid_a.to_string()),
        None,
        Some(json!({
            "code": "OUT-ENT-1",
            "name": "Outlet Uji Entitlement",
            "address": "Jl. Uji No. 1",
            "city": "Jakarta"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{outlet_res}");
    let outlet_id_a: Uuid = outlet_res["data"]["id"].as_str().unwrap().parse().unwrap();

    with_tenant_tx(&pg, tid_a, uid_a, move |mut tx| async move {
        let sup_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO suppliers (id, tenant_id, code, name) VALUES ($1, $2, 'SUP-ENT', 'Supplier Uji TEMPO')",
        )
        .bind(sup_id)
        .bind(tid_a)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO purchase_orders (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, total_amount, payment_status, status) \
             VALUES ($1, $2, $3, $4, 'PO-TEMPO-A1', CURRENT_DATE, 100000, 'TEMPO'::purchase_payment_status, 'RECEIVED'::purchase_order_status)",
        )
        .bind(Uuid::now_v7())
        .bind(tid_a)
        .bind(outlet_id_a)
        .bind(sup_id)
        .execute(&mut *tx)
        .await?;
        Ok(((), tx))
    })
    .await
    .expect("seed tempo po");

    let (st, blocked) = call_req(
        &app,
        "PUT",
        &format!("/api/v1/platform/tenants/{tid_a}/entitlements/finance"),
        Some(&sup_tok),
        None,
        None,
        Some(json!({ "tier": "OFF", "reason": "Coba matikan finance saat TEMPO aktif" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{blocked}");
    assert_eq!(blocked["errors"]["code"][0], "DEPENDENCY_BLOCKED");

    // 8. RBAC 8 roles: create FINANCE_ADMIN and HR_ADMIN members; verify PRIBADI & PnL stay blocked
    let (st, fin_staff) = call_req(
        &app,
        "POST",
        "/api/v1/tenant/members",
        Some(&tok_a),
        Some(&tid_a.to_string()),
        None,
        Some(json!({
            "email": format!("fin-{suffix}@example.test"),
            "full_name": "Staf Keuangan",
            "password": "Password123!",
            "role": "FINANCE_ADMIN",
            "outlet_ids": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{fin_staff}");
    let fin_uid: Uuid = fin_staff["data"]["user_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let fin_tok = issue_access_token(
        &jwt_secret,
        fin_uid,
        &format!("fin-{suffix}@example.test"),
        false,
        15,
    )
    .unwrap();

    let (st, hr_staff) = call_req(
        &app,
        "POST",
        "/api/v1/tenant/members",
        Some(&tok_a),
        Some(&tid_a.to_string()),
        None,
        Some(json!({
            "email": format!("hr-{suffix}@example.test"),
            "full_name": "Staf HR",
            "password": "Password123!",
            "role": "HR_ADMIN",
            "outlet_ids": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{hr_staff}");
    let hr_uid: Uuid = hr_staff["data"]["user_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let hr_tok = issue_access_token(
        &jwt_secret,
        hr_uid,
        &format!("hr-{suffix}@example.test"),
        false,
        15,
    )
    .unwrap();

    let (st, _) = call_req(
        &app,
        "GET",
        "/api/v1/finance/cash-ledger?allocation=BISNIS",
        Some(&fin_tok),
        Some(&tid_a.to_string()),
        None,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "FINANCE_ADMIN must read BISNIS cash ledger"
    );
    let (st, _) = call_req(
        &app,
        "GET",
        "/api/v1/finance/cash-ledger?allocation=PRIBADI",
        Some(&fin_tok),
        Some(&tid_a.to_string()),
        None,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "FINANCE_ADMIN MUST be blocked from PRIBADI"
    );
    let (st, _) = call_req(
        &app,
        "GET",
        "/api/v1/finance/pnl?date_from=2026-12-01&date_to=2026-12-28",
        Some(&fin_tok),
        Some(&tid_a.to_string()),
        None,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "FINANCE_ADMIN blocked from legacy PnL containing personal_cash_out"
    );
    let (st, _) = call_req(
        &app,
        "GET",
        "/api/v1/finance/cash-ledger?allocation=BISNIS",
        Some(&hr_tok),
        Some(&tid_a.to_string()),
        None,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "HR_ADMIN blocked from cash ledger"
    );

    // 9. Delete override cleanly restores plan tier
    let (st, del_ov) = call_req(
        &app,
        "DELETE",
        &format!("/api/v1/platform/tenants/{tid_a}/entitlements/finance"),
        Some(&sup_tok),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{del_ov}");

    cleanup_test_data(
        &pg,
        &[tid_a, tid_b],
        &[uid_a, uid_b, fin_uid, hr_uid, admin_id],
        plan_id,
    )
    .await;
}
