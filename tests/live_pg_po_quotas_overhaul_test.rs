use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use chrono::{Datelike, Duration, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::db::create_pg_pool;
use craftelist_api::db::rls_tx::{with_auth_tx, with_public_tx, with_tenant_tx};
use craftelist_api::security::password::hash_password;
use craftelist_api::{build_router, AppState};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

async fn req_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    tenant: Option<Uuid>,
    idem: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(tok) = token { b = b.header("authorization", format!("Bearer {tok}")); }
    if let Some(tid) = tenant { b = b.header("x-tenant-id", tid.to_string()); }
    if let Some(k) = idem { b = b.header("idempotency-key", k); }
    let req = if let Some(json_body) = body {
        b.header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&json_body).unwrap()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn live_pg_po_quotas_enh18_guards_and_isolation() {
    if std::env::var("DATABASE_URL").is_err() { return; }
    let cfg = AppConfig::from_env().unwrap();
    let pg = create_pg_pool(&cfg).await.unwrap();
    let redis = redis::Client::open(cfg.redis_url.as_str()).unwrap().get_connection_manager().await.unwrap();
    let s3 = craftelist_api::storage::s3::S3Signer::from_config(&cfg);
    let st = AppState { config: cfg, pg: pg.clone(), redis, s3 };
    let app = build_router(st.clone()).unwrap();

    let tag = &Uuid::now_v7().simple().to_string()[..8];
    let (ta, tb) = (Uuid::now_v7(), Uuid::now_v7());
    let (oa, ob) = (Uuid::now_v7(), Uuid::now_v7());
    let (out_a, out_b) = (Uuid::now_v7(), Uuid::now_v7());
    let (slug_a, slug_b) = (format!("pq-a-{tag}"), format!("pq-b-{tag}"));
    let (em_a, em_b) = (format!("oa-{tag}@test.local"), format!("ob-{tag}@test.local"));
    let pw = hash_password("TestPass123!").unwrap();
    let (sa, sb) = (slug_a.clone(), slug_b.clone());
    let (ea, eb) = (em_a.clone(), em_b.clone());

    with_auth_tx(&st.pg, move |mut tx| async move {
        for (uid, em) in [(oa, ea), (ob, eb)] {
            sqlx::query("INSERT INTO users (id, email, full_name, password_hash) VALUES ($1,$2,'Owner',$3)")
                .bind(uid).bind(em).bind(&pw).execute(&mut *tx).await.unwrap();
        }
        for (tid, slug, uid) in [(ta, sa, oa), (tb, sb, ob)] {
            sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'Bakery',$3,'ACTIVE','Asia/Jakarta')")
                .bind(tid).bind(slug).bind(uid).execute(&mut *tx).await.unwrap();
        }
        for (tid, uid) in [(ta, oa), (tb, ob)] {
            sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,'OWNER'::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(tid).bind(uid).execute(&mut *tx).await.unwrap();
        }
        Ok(((), tx))
    }).await.unwrap();

    for (tid, uid, oid, code) in [(ta, oa, out_a, "OUT-A"), (tb, ob, out_b, "OUT-B")] {
        let c = code.to_owned();
        with_tenant_tx(&st.pg, tid, uid, move |mut tx| async move {
            sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, address, city, is_open, daily_po_quota, po_reservation_ttl_minutes, qr_token) VALUES ($1,$2,$3,'Main','Jl. Test 1','Bandung',TRUE,10,45,$4)")
                .bind(oid).bind(tid).bind(c).bind(Uuid::now_v7().simple().to_string()).execute(&mut *tx).await.unwrap();
            Ok(((), tx))
        }).await.unwrap();
    }

    let (_, la) = req_json(&app, "POST", "/api/v1/auth/login", None, None, None, Some(json!({"email": em_a, "password": "TestPass123!"}))).await;
    let tok_a = la["data"]["access_token"].as_str().unwrap().to_owned();
    let (_, lb) = req_json(&app, "POST", "/api/v1/auth/login", None, None, None, Some(json!({"email": em_b, "password": "TestPass123!"}))).await;
    let tok_b = lb["data"]["access_token"].as_str().unwrap().to_owned();

    let today = (Utc::now() + Duration::hours(7)).date_naive();
    let tomorrow = today + Duration::days(1);
    let d2 = today + Duration::days(2);
    let d3 = today + Duration::days(3);
    let yesterday = today - Duration::days(1);

    // P0-3: bulk CLOSE_AS_HOLIDAY actually marks skip_weekdays as is_closed=TRUE
    let skip_wd = d2.weekday().number_from_monday();
    let (sc, bulk) = req_json(&app, "POST", "/api/v1/po-quotas/bulk", Some(&tok_a), Some(ta), None, Some(json!({
        "outlet_id": out_a, "date_from": tomorrow.to_string(), "date_to": d3.to_string(),
        "quota_limit": 20, "skip_weekdays": [skip_wd], "skip_mode": "CLOSE_AS_HOLIDAY"
    }))).await;
    assert_eq!(sc, StatusCode::OK, "bulk failed: {bulk}");
    assert_eq!(bulk["data"]["closed_count"].as_u64(), Some(1));

    // P0-1: public po-slots must return status="CLOSED" for d2
    let (sc, slots) = req_json(&app, "GET", &format!("/api/v1/public/tenants/{slug_a}/po-slots?outlet_id={out_a}&days=5"), None, None, None, None).await;
    assert_eq!(sc, StatusCode::OK, "po-slots failed: {slots}");
    let d2_slot = slots["data"].as_array().unwrap().iter().find(|x| x["date"].as_str() == Some(&d2.to_string())).unwrap();
    assert_eq!(d2_slot["status"].as_str(), Some("CLOSED"), "closed date leaked as available: {d2_slot}");
    assert_eq!(d2_slot["quota_remaining"].as_i64(), Some(0));

    // P0-2: quota_limit=0 & !is_unlimited must show FULL and reject orders; is_unlimited=true shows UNLIMITED
    let (sc, zq) = req_json(&app, "PUT", "/api/v1/po-quotas", Some(&tok_a), Some(ta), None,
        Some(json!({"outlet_id": out_a, "target_date": d3.to_string(), "quota_limit": 0, "is_unlimited": false}))).await;
    assert_eq!(sc, StatusCode::OK);
    let qid_d3 = Uuid::parse_str(zq["data"]["id"].as_str().unwrap()).unwrap();
    let (_, slots2) = req_json(&app, "GET", &format!("/api/v1/public/tenants/{slug_a}/po-slots?outlet_id={out_a}&days=5"), None, None, None, None).await;
    let d3_zero = slots2["data"].as_array().unwrap().iter().find(|x| x["date"].as_str() == Some(&d3.to_string())).unwrap();
    assert_eq!(d3_zero["status"].as_str(), Some("FULL"));

    let (sc, _) = req_json(&app, "PATCH", &format!("/api/v1/po-quotas/{qid_d3}"), Some(&tok_a), Some(ta), None,
        Some(json!({"is_unlimited": true}))).await;
    assert_eq!(sc, StatusCode::OK);
    let (_, slots3) = req_json(&app, "GET", &format!("/api/v1/public/tenants/{slug_a}/po-slots?outlet_id={out_a}&days=5"), None, None, None, None).await;
    let d3_unlim = slots3["data"].as_array().unwrap().iter().find(|x| x["date"].as_str() == Some(&d3.to_string())).unwrap();
    assert_eq!(d3_unlim["status"].as_str(), Some("UNLIMITED"));
    assert_eq!(d3_unlim["is_unlimited"].as_bool(), Some(true));

    // P0-4: PATCH past date rejected
    let past_qid = Uuid::now_v7();
    with_tenant_tx(&st.pg, ta, oa, move |mut tx| async move {
        sqlx::query("INSERT INTO po_daily_quotas (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed) VALUES ($1,$2,$3,$4,10,5,3)")
            .bind(past_qid).bind(ta).bind(out_a).bind(yesterday).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
    let (sc, _) = req_json(&app, "PATCH", &format!("/api/v1/po-quotas/{past_qid}"), Some(&tok_a), Some(ta), None,
        Some(json!({"quota_limit": 50}))).await;
    assert_eq!(sc, StatusCode::UNPROCESSABLE_ENTITY, "PATCH past date must be 422");

    // P0-5: drift detected in /calendar & cleared by /reconcile
    let (sc, cal) = req_json(&app, "GET", &format!("/api/v1/po-quotas/calendar?outlet_id={out_a}&date_from={yesterday}&days=5"), Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(sc, StatusCode::OK, "calendar failed: {cal}");
    assert_eq!(cal["data"]["summary"]["drift_days"].as_i64(), Some(1));
    let (sc, rec) = req_json(&app, "POST", "/api/v1/po-quotas/reconcile", Some(&tok_a), Some(ta), None, Some(json!({"outlet_id": out_a}))).await;
    assert_eq!(sc, StatusCode::OK, "reconcile failed: {rec}");
    assert_eq!(rec["data"]["reconciled_count"].as_u64(), Some(1));
    let (_, cal2) = req_json(&app, "GET", &format!("/api/v1/po-quotas/calendar?outlet_id={out_a}&date_from={yesterday}&days=5"), Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(cal2["data"]["summary"]["drift_days"].as_i64(), Some(0));

    // P0-6: craftelist_role_public MUST be denied updating quota_limit & is_closed (42501)
    let pub_err = with_public_tx(&st.pg, Some(ta), move |mut tx| async move {
        let r = sqlx::query("UPDATE po_daily_quotas SET quota_limit = 99999 WHERE id = $1")
            .bind(qid_d3).execute(&mut *tx).await;
        Ok((r.unwrap_err().to_string(), tx))
    }).await.unwrap();
    assert!(pub_err.contains("permission denied"), "public role must NOT update quota_limit: {pub_err}");

    // DELETE reset override (works when used==0) & cross-tenant isolation
    let (sc, _) = req_json(&app, "DELETE", &format!("/api/v1/po-quotas/{qid_d3}"), Some(&tok_b), Some(tb), None, None).await;
    assert_eq!(sc, StatusCode::NOT_FOUND, "cross-tenant delete must 404");
    let (sc, _) = req_json(&app, "DELETE", &format!("/api/v1/po-quotas/{qid_d3}"), Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(sc, StatusCode::OK);

    // Dynamic holiday import & status check
    let (sc, imp) = req_json(&app, "POST", "/api/v1/po-quotas/holidays/import", Some(&tok_a), Some(ta), None,
        Some(json!({"entries": [{"holiday_date": d3.to_string(), "name": "Libur Toko Uji"}]}))).await;
    assert_eq!(sc, StatusCode::OK, "holiday import failed: {imp}");
    assert_eq!(imp["data"]["inserted_count"].as_u64(), Some(1));
    let (sc, hstat) = req_json(&app, "GET", &format!("/api/v1/po-quotas/holidays/status?year={}", d3.year()), Some(&tok_a), Some(ta), None, None).await;
    assert_eq!(sc, StatusCode::OK);
    assert!(hstat["data"]["tenant_count"].as_i64().unwrap() >= 1);
    let (_, hstat_b) = req_json(&app, "GET", &format!("/api/v1/po-quotas/holidays/status?year={}", d3.year()), Some(&tok_b), Some(tb), None, None).await;
    assert_eq!(hstat_b["data"]["tenant_count"].as_i64(), Some(0), "tenant holiday must stay isolated");
}
