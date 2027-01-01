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

fn cfg() -> AppConfig {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis = env::var("REDIS_URL").unwrap_or_else(|_| "redis://redis:6379/0".to_owned());
    let jwt = env::var("JWT_SECRET").unwrap_or_else(|_| "test-jwt-secret-32-chars-minimum!".to_owned());
    AppConfig {
        app_host: "127.0.0.1".to_owned(), app_port: 8080, database_url: db, database_max_connections: 5,
        redis_url: redis, jwt_secret: jwt, jwt_access_ttl_minutes: 15, jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(), data_encryption_key: [9u8; 32],
        cors_allowed_origins: vec!["http://localhost:3102".to_owned()],
        s3_endpoint: "http://minio:9000".to_owned(), s3_public_endpoint: "http://localhost:9010".to_owned(),
        s3_region: "us-east-1".to_owned(), s3_access_key: "minioadmin".to_owned(), s3_secret_key: "minioadmin".to_owned(),
        s3_public_media_bucket: "craftelist-public".to_owned(), s3_private_bucket: "craftelist-private".to_owned(),
        s3_signed_url_ttl_seconds: 300, walk_in_reservation_ttl_minutes: 15, holiday_feed_url: None,
    }
}

async fn setup() -> (axum::Router, AppState) {
    let c = cfg();
    let pg = PgPoolOptions::new().max_connections(5).connect(&c.database_url).await.expect("pg");
    let redis = redis::Client::open(c.redis_url.as_str()).expect("redis").get_connection_manager().await.expect("rc");
    let s3 = S3Signer::from_config(&c);
    let st = AppState { config: c, pg, redis, s3 };
    let app = build_router(st.clone()).expect("router");
    (app, st)
}

async fn req(app: &axum::Router, method: &str, uri: &str, tok: &str, tid: Uuid, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder().method(method).uri(uri)
        .header("Authorization", format!("Bearer {tok}"))
        .header("X-Tenant-Id", tid.to_string());
    let r = match body {
        Some(v) => b.header("Content-Type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(r).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (st, serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})))
}

struct Fix {
    ta: Uuid, tb: Uuid, own_a: Uuid, kit_a: Uuid, own_b: Uuid, out_a: Uuid,
    raw_butter: Uuid, raw_oil: Uuid, sub_item: Uuid, fg_item: Uuid, sg_id: Uuid,
}

async fn seed_fix(st: &AppState) -> Fix {
    let sfx = &Uuid::now_v7().simple().to_string()[24..];
    let (own_a, kit_a, own_b) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (ta, tb) = (Uuid::now_v7(), Uuid::now_v7());
    with_auth_tx(&st.pg, move |mut tx| async move {
        for (uid, em) in [(own_a, "oa"), (kit_a, "ka"), (own_b, "ob")] {
            sqlx::query("INSERT INTO users (id, email, password_hash, full_name) VALUES ($1,$2,'hash','Rec Test')")
                .bind(uid).bind(format!("r21-{em}-{sfx}@test.local")).execute(&mut *tx).await.unwrap();
        }
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'Rec A',$3,'ACTIVE','Asia/Jakarta')")
            .bind(ta).bind(format!("tr21-a-{sfx}")).bind(own_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'Rec B',$3,'ACTIVE','Asia/Jakarta')")
            .bind(tb).bind(format!("tr21-b-{sfx}")).bind(own_b).execute(&mut *tx).await.unwrap();
        for (t, u, r) in [(ta, own_a, "OWNER"), (ta, kit_a, "KITCHEN_WAREHOUSE"), (tb, own_b, "OWNER")] {
            sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(t).bind(u).bind(r).execute(&mut *tx).await.unwrap();
        }
        Ok(((), tx))
    }).await.unwrap();

    let (out_a, cat_a, unit_gr, raw_butter, raw_oil, sub_item, fg_item, sg_id) = (
        Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(),
        Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(),
    );
    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, address, city, is_open, daily_po_quota, qr_token) VALUES ($1,$2,'O1','Cab 1','Jl 1','BDG',TRUE,10,$3)")
            .bind(out_a).bind(ta).bind(format!("qr-r21-{sfx}")).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO categories (id, tenant_id, category_scope, name) VALUES ($1,$2,'INVENTORY'::category_scope,'Bahan')")
            .bind(cat_a).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,'gr','Gram','MASS'::unit_dimension,TRUE)")
            .bind(unit_gr).bind(ta).execute(&mut *tx).await.unwrap();
        for (id, sku, name, itype, cost) in [
            (raw_butter, "BUT-1", "Butter 50%", "RAW_MATERIAL", "200"),
            (raw_oil, "OIL-1", "Minyak Cair", "RAW_MATERIAL", "25"),
            (sub_item, "SUB-1", "Ganache Sub", "SUB_RECIPE", "50"),
            (fg_item, "FG-1", "Brownies % Uji", "FINISHED_GOOD", "25000"),
        ] {
            sqlx::query("INSERT INTO inventory_items (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, pack_size_base_qty, reference_unit_cost, min_stock_alert) VALUES ($1,$2,$3,$4,$5::inventory_item_type,$6,$7,1,$8::numeric,0)")
                .bind(id).bind(ta).bind(sku).bind(name).bind(itype).bind(cat_a).bind(unit_gr).bind(cost)
                .execute(&mut *tx).await.unwrap();
        }
        sqlx::query("INSERT INTO substitution_groups (id, tenant_id, code, name, is_active) VALUES ($1,$2,'LEMAK_CAIR','Lemak Cair',TRUE)")
            .bind(sg_id).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO inventory_item_substitution_groups (id, tenant_id, inventory_item_id, substitution_group_id, substitution_ratio, quality_tier, is_default) VALUES ($1,$2,$3,$4,1.0,'PREMIUM'::substitution_tier,TRUE),($5,$2,$6,$4,0.8,'ECONOMY'::substitution_tier,TRUE)")
            .bind(Uuid::now_v7()).bind(ta).bind(raw_butter).bind(sg_id)
            .bind(Uuid::now_v7()).bind(raw_oil).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
    Fix { ta, tb, own_a, kit_a, own_b, out_a, raw_butter, raw_oil, sub_item, fg_item, sg_id }
}

async fn cleanup(f: &Fix) {
    let mig_url = env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let mig_pg = PgPoolOptions::new().max_connections(2).connect(&mig_url).await.expect("mig_pg");
    let mut tx = mig_pg.begin().await.unwrap();
    for sql in [
        "DELETE FROM security_audit_logs WHERE tenant_id = ANY($1) OR actor_user_id = ANY($2)",
        "DELETE FROM tenant_role_policies WHERE tenant_id = ANY($1)",
        "DELETE FROM production_batches WHERE tenant_id = ANY($1)",
        "DELETE FROM recipe_ingredients WHERE tenant_id = ANY($1)",
        "UPDATE recipes SET previous_recipe_id = NULL WHERE tenant_id = ANY($1)",
        "DELETE FROM recipes WHERE tenant_id = ANY($1)",
        "DELETE FROM inventory_item_substitution_groups WHERE tenant_id = ANY($1)",
        "DELETE FROM substitution_groups WHERE tenant_id = ANY($1)",
        "DELETE FROM inventory_items WHERE tenant_id = ANY($1)",
        "DELETE FROM units WHERE tenant_id = ANY($1)",
        "DELETE FROM categories WHERE tenant_id = ANY($1)",
        "DELETE FROM outlets WHERE tenant_id = ANY($1)",
        "DELETE FROM tenant_memberships WHERE tenant_id = ANY($1)",
        "DELETE FROM tenants WHERE id = ANY($1)",
    ] {
        let q = sqlx::query(sql).bind(vec![f.ta, f.tb]);
        let res = if sql.contains("$2") { q.bind(vec![f.own_a, f.kit_a, f.own_b]).execute(&mut *tx).await } else { q.execute(&mut *tx).await };
        res.expect("cleanup step");
    }
    sqlx::query("DELETE FROM users WHERE id = ANY($1)").bind(vec![f.own_a, f.kit_a, f.own_b]).execute(&mut *tx).await.expect("cleanup users");
    tx.commit().await.unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn t_enh21_recipes_rls_rbac_versioning_and_math() {
    let (app, st) = setup().await;
    let f = seed_fix(&st).await;
    let tok_own = issue_access_token(&st.config.jwt_secret, f.own_a, "oa@t", false, 15).unwrap();
    let tok_kit = issue_access_token(&st.config.jwt_secret, f.kit_a, "ka@t", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, f.own_b, "ob@t", false, 15).unwrap();

    // 1. Public role has ZERO SELECT grant on recipes & recipe_ingredients (42501)
    for tbl in ["recipes", "recipe_ingredients"] {
        let mut tx = st.pg.begin().await.unwrap();
        sqlx::query("SET LOCAL ROLE craftelist_role_public").execute(&mut *tx).await.unwrap();
        let err = sqlx::query(&format!("SELECT id FROM {tbl} LIMIT 1")).fetch_all(&mut *tx).await.unwrap_err();
        let code = err.as_database_error().and_then(|d| d.code().map(|c| c.to_string()));
        assert_eq!(code.as_deref(), Some("42501"), "public must be denied on {tbl}");
    }

    // 2. Overhead low > high rejected with 422
    let (s, _) = req(&app, "POST", "/api/v1/recipes", &tok_own, f.ta, Some(json!({
        "output_inventory_item_id": f.sub_item, "name": "Bad OH", "expected_yield_qty": "100",
        "labor_low_pct": "40", "labor_high_pct": "20",
        "ingredients": [{ "inventory_item_id": f.raw_butter, "qty_per_base_recipe": "50", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    // 3. Create active sub-recipe + parent FG recipe with bake_loss_pct=10 & M:N substitution group
    let (s, sub_r) = req(&app, "POST", "/api/v1/recipes", &tok_own, f.ta, Some(json!({
        "output_inventory_item_id": f.sub_item, "name": "Sub Ganache v1", "expected_yield_qty": "100",
        "estimated_prep_minutes": 30, "bake_loss_pct": "5",
        "ingredients": [{ "inventory_item_id": f.raw_butter, "qty_per_base_recipe": "100", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(s, StatusCode::CREATED, "sub create: {sub_r}");
    let sub_rid = Uuid::parse_str(sub_r["data"]["id"].as_str().unwrap()).unwrap();

    let (s, fg_r) = req(&app, "POST", "/api/v1/recipes", &tok_own, f.ta, Some(json!({
        "output_inventory_item_id": f.fg_item, "name": "Brownies % v1", "expected_yield_qty": "2",
        "estimated_prep_minutes": 90, "bake_loss_pct": "10", "change_note": "Initial v1",
        "ingredients": [
            { "inventory_item_id": f.raw_butter, "qty_per_base_recipe": "100", "scales_with_yield": true, "is_packaging": false, "substitution_group_id": f.sg_id },
            { "inventory_item_id": f.sub_item, "qty_per_base_recipe": "20", "scales_with_yield": true, "is_packaging": false }
        ]
    }))).await;
    assert_eq!(s, StatusCode::CREATED, "fg create: {fg_r}");
    let fg_v1 = Uuid::parse_str(fg_r["data"]["id"].as_str().unwrap()).unwrap();

    // 4. Anti-silent-reset on PATCH (omit prep & bake_loss)
    let (s, upd) = req(&app, "PATCH", &format!("/api/v1/recipes/{fg_v1}"), &tok_own, f.ta, Some(json!({
        "output_inventory_item_id": f.fg_item, "name": "Brownies % v1 Edit", "expected_yield_qty": "2",
        "ingredients": [
            { "inventory_item_id": f.raw_butter, "qty_per_base_recipe": "100", "scales_with_yield": true, "is_packaging": false, "substitution_group_id": f.sg_id },
            { "inventory_item_id": f.sub_item, "qty_per_base_recipe": "20", "scales_with_yield": true, "is_packaging": false }
        ]
    }))).await;
    assert_eq!(s, StatusCode::OK, "patch: {upd}");
    assert_eq!(upd["data"]["estimated_prep_minutes"], 90);
    assert_eq!(upd["data"]["bake_loss_pct"], "10");

    // 5. Simulate HPP: parent bake_loss_pct=10 reduces net weight; M:N oil ratio 0.8 -> eff cost 20 (25*0.8)
    let (s, sim_base) = req(&app, "POST", &format!("/api/v1/recipes/{fg_v1}/simulate-hpp"), &tok_own, f.ta, Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK, "sim base: {sim_base}");
    // Sub-recipe has bake_loss_pct=5 (100g butter -> 95g yield), so 20g sub = 21.0526g butter.
    // Total (100 + 21.05263) / 2 = 60.5263g -> * 0.90 (parent bake_loss_pct=10) = 54.4737g.
    let wt: Decimal = sim_base["data"]["net_weight_grams_per_unit"].as_str().unwrap().parse().unwrap();
    assert_eq!(wt, "54.4737".parse::<Decimal>().unwrap(), "child 5% + parent 10% bake_loss must yield 54.4737g");

    let (s, sim_oil) = req(&app, "POST", &format!("/api/v1/recipes/{fg_v1}/simulate-hpp"), &tok_own, f.ta, Some(json!({
        "substitutions": { "LEMAK_CAIR": f.raw_oil }
    }))).await;
    assert_eq!(s, StatusCode::OK, "sim oil: {sim_oil}");
    let oil_line = sim_oil["data"]["expanded_lines"].as_array().unwrap().iter().find(|l| l["item_code"] == "OIL-1").unwrap();
    let oil_cost: Decimal = oil_line["effective_unit_cost"].as_str().unwrap().parse().unwrap();
    assert_eq!(oil_cost, Decimal::from(20), "ratio 0.8 * 25 = 20");

    // 6. Active sub-recipe cannot be deactivated or deleted (409)
    let (s, _) = req(&app, "PATCH", &format!("/api/v1/recipes/{sub_rid}/toggle-active"), &tok_own, f.ta, Some(json!({ "is_active": false }))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = req(&app, "DELETE", &format!("/api/v1/recipes/{sub_rid}"), &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // 7. Immutable revision v2 -> rollback v1 -> history
    let (s, v2) = req(&app, "POST", &format!("/api/v1/recipes/{fg_v1}/revisions"), &tok_own, f.ta, Some(json!({
        "output_inventory_item_id": f.fg_item, "name": "Brownies % v2", "expected_yield_qty": "4",
        "change_note": "Scale batch 2x",
        "ingredients": [{ "inventory_item_id": f.raw_butter, "qty_per_base_recipe": "200", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(s, StatusCode::CREATED, "rev v2: {v2}");
    let fg_v2 = Uuid::parse_str(v2["data"]["id"].as_str().unwrap()).unwrap();
    assert_eq!(v2["data"]["version"], 2);
    assert_eq!(v2["data"]["previous_recipe_id"], fg_v1.to_string());

    let (s, rb) = req(&app, "POST", &format!("/api/v1/recipes/{fg_v1}/activate"), &tok_own, f.ta, Some(json!({ "reason": "Rollback uji" }))).await;
    assert_eq!(s, StatusCode::OK, "rollback: {rb}");
    assert_eq!(rb["data"]["is_active"], true);

    let (s, hist) = req(&app, "GET", &format!("/api/v1/recipes/{fg_v1}/history"), &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(hist["data"]["versions"].as_array().unwrap().len(), 2);
    assert!(hist["data"]["audit_events"].as_array().unwrap().len() >= 3);

    // 8. Production batch forces immutable revision on PATCH & blocks DELETE (409)
    with_tenant_tx(&st.pg, f.ta, f.own_a, move |mut tx| async move {
        sqlx::query("INSERT INTO production_batches (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier, expected_yield_qty, status) VALUES ($1,$2,$3,$4,'B-R21-1',1,2,'PLANNED'::production_batch_status)")
            .bind(Uuid::now_v7()).bind(f.ta).bind(f.out_a).bind(fg_v1).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
    let (s, _) = req(&app, "DELETE", &format!("/api/v1/recipes/{fg_v1}"), &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, auto_rev) = req(&app, "PATCH", &format!("/api/v1/recipes/{fg_v1}"), &tok_own, f.ta, Some(json!({
        "output_inventory_item_id": f.fg_item, "name": "Brownies % v3", "expected_yield_qty": "2",
        "ingredients": [{ "inventory_item_id": f.raw_butter, "qty_per_base_recipe": "120", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(s, StatusCode::OK);
    assert_ne!(auto_rev["data"]["id"], fg_v1.to_string(), "PATCH w/ batches must spawn v3");
    assert_eq!(auto_rev["data"]["version"], 3);

    // 9. Summary, ILIKE % escaping, dynamic RBAC KITCHEN_WAREHOUSE
    let (s, sum_own) = req(&app, "GET", "/api/v1/recipes/summary", &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(sum_own["data"]["cost_visible"], true);
    assert_eq!(sum_own["data"]["with_bake_loss"], 2);
    let (s, esc) = req(&app, "GET", "/api/v1/recipes?search=%25", &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(esc["data"].as_array().unwrap().len(), 1);

    let (s, kit_list) = req(&app, "GET", "/api/v1/recipes", &tok_kit, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(kit_list["data"][0]["cost_visible"], false);
    assert!(kit_list["data"][0]["ingredients"][0]["reference_unit_cost"].is_null());
    let (s, _) = req(&app, "POST", &format!("/api/v1/recipes/{sub_rid}/simulate-hpp"), &tok_kit, f.ta, Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, kit_sum) = req(&app, "GET", "/api/v1/recipes/summary", &tok_kit, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(kit_sum["data"]["margin_erosion_count"].is_null());

    // Owner grants catalog.view_costs to KITCHEN_WAREHOUSE -> simulate now 200
    let (s, _) = req(&app, "PUT", "/api/v1/settings/rbac", &tok_own, f.ta, Some(json!({
        "updates": [{ "permission_key": "catalog.view_costs", "role": "KITCHEN_WAREHOUSE", "is_allowed": true }]
    }))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = req(&app, "POST", &format!("/api/v1/recipes/{sub_rid}/simulate-hpp"), &tok_kit, f.ta, Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK);

    // 10. Cross-tenant RLS isolation
    let (s, b_list) = req(&app, "GET", "/api/v1/recipes", &tok_b, f.tb, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b_list["data"].as_array().unwrap().len(), 0);
    let (s, _) = req(&app, "GET", &format!("/api/v1/recipes/{fg_v2}"), &tok_b, f.tb, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = req(&app, "GET", &format!("/api/v1/recipes/{fg_v2}/history"), &tok_b, f.tb, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    cleanup(&f).await;
}
