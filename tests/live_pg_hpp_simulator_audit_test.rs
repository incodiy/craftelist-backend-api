//! Live PG16 audit tests for Enh-23 HPP Simulator overhaul (`PRD-F-05`):
//! M:N pivot multi-group, per-item `line_substitutions` (no group collision),
//! true replacement `item_name`, self-substitution skip, active supplier quote override,
//! deactivated variant exclusion, sub-recipe `price_not_set`, Option B profit monotonicity,
//! dynamic RBAC (`ADMIN_OUTLET` vs `KITCHEN_WAREHOUSE`), and cross-tenant isolation.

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
    let st = AppState { config: c.clone(), pg, redis, s3: S3Signer::from_config(&c) };
    (build_router(st.clone()).expect("router"), st)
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
    ta: Uuid, tb: Uuid, own_a: Uuid, adm_a: Uuid, kit_a: Uuid, own_b: Uuid,
    fg_item: Uuid, sub_item: Uuid, but: Uuid, marg: Uuid, oil: Uuid,
    quote_cheap: Uuid, active_var: Uuid,
}

async fn seed(st: &AppState) -> Fix {
    let sfx = &Uuid::now_v7().simple().to_string()[24..];
    let (own_a, adm_a, kit_a, own_b) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (ta, tb) = (Uuid::now_v7(), Uuid::now_v7());
    with_auth_tx(&st.pg, move |mut tx| async move {
        for (uid, em) in [(own_a, "oa"), (adm_a, "aa"), (kit_a, "ka"), (own_b, "ob")] {
            sqlx::query("INSERT INTO users (id, email, password_hash, full_name) VALUES ($1,$2,'hash','Hpp Audit')")
                .bind(uid).bind(format!("h23-{em}-{sfx}@test.local")).execute(&mut *tx).await.unwrap();
        }
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'Hpp A',$3,'ACTIVE','Asia/Jakarta')")
            .bind(ta).bind(format!("th23-a-{sfx}")).bind(own_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'Hpp B',$3,'ACTIVE','Asia/Jakarta')")
            .bind(tb).bind(format!("th23-b-{sfx}")).bind(own_b).execute(&mut *tx).await.unwrap();
        for (t, u, r) in [
            (ta, own_a, "OWNER"), (ta, adm_a, "ADMIN_OUTLET"),
            (ta, kit_a, "KITCHEN_WAREHOUSE"), (tb, own_b, "OWNER"),
        ] {
            sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(t).bind(u).bind(r).execute(&mut *tx).await.unwrap();
        }
        Ok(((), tx))
    }).await.unwrap();

    let (cat_inv, cat_prd, unit_gr, sup_id, prod_id) = (
        Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(),
    );
    let (but, marg, oil, sub_item, fg_item) = (
        Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(),
    );
    let (sg_fat, sg_liq, quote_cheap, old_var, active_var) = (
        Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(),
    );
    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        sqlx::query("INSERT INTO categories (id, tenant_id, category_scope, name) VALUES ($1,$2,'INVENTORY'::category_scope,'Bahan'), ($3,$2,'PRODUCT'::category_scope,'Cake')")
            .bind(cat_inv).bind(ta).bind(cat_prd).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,'gr','Gram','MASS'::unit_dimension,TRUE)")
            .bind(unit_gr).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO suppliers (id, tenant_id, code, name) VALUES ($1,$2,'SUP-1','Supplier Murah')")
            .bind(sup_id).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO substitution_groups (id, tenant_id, code, name) VALUES ($1,$2,'MENTEGA_MARGARIN','Mentega & Margarin'), ($3,$2,'LEMAK_CAIR_CAKE','Lemak Cair')")
            .bind(sg_fat).bind(ta).bind(sg_liq).execute(&mut *tx).await.unwrap();
        for (id, sku, name, itype, cost, sg_def) in [
            (but, "BUT-1", "Butter Anchor", "RAW_MATERIAL", "200", Some(sg_fat)),
            (marg, "MARG-1", "Margarin", "RAW_MATERIAL", "45", Some(sg_fat)),
            (oil, "OIL-1", "Minyak Cair", "RAW_MATERIAL", "25", Some(sg_liq)),
            (sub_item, "SUB-1", "Ganache Sub", "SUB_RECIPE", "50", None),
            (fg_item, "FG-1", "Brownies Dual", "FINISHED_GOOD", "0", None),
        ] {
            sqlx::query("INSERT INTO inventory_items (id, tenant_id, category_id, base_unit_id, sku_code, name, item_type, reference_unit_cost, substitution_group_id) VALUES ($1,$2,$3,$4,$5,$6,$7::inventory_item_type,$8,$9)")
                .bind(id).bind(ta).bind(cat_inv).bind(unit_gr).bind(sku).bind(name).bind(itype)
                .bind(cost.parse::<Decimal>().unwrap()).bind(sg_def).execute(&mut *tx).await.unwrap();
        }
        // BUT-1 belongs to BOTH MENTEGA_MARGARIN and LEMAK_CAIR_CAKE (M:N multi-group).
        for (iid, sg, ratio, tier, is_def) in [
            (but, sg_fat, "1", "PREMIUM", true),
            (but, sg_liq, "1", "PREMIUM", false),
            (marg, sg_fat, "1", "STANDARD", true),
            (oil, sg_liq, "0.8", "ECONOMY", true),
        ] {
            sqlx::query("INSERT INTO inventory_item_substitution_groups (id, tenant_id, inventory_item_id, substitution_group_id, substitution_ratio, quality_tier, is_default) VALUES ($1,$2,$3,$4,$5,$6::substitution_tier,$7)")
                .bind(Uuid::now_v7()).bind(ta).bind(iid).bind(sg).bind(ratio.parse::<Decimal>().unwrap()).bind(tier).bind(is_def)
                .execute(&mut *tx).await.unwrap();
        }
        // Active cheap quote on BUT-1 (150/gr vs ref 200/gr).
        sqlx::query("INSERT INTO supplier_item_prices (id, tenant_id, supplier_id, inventory_item_id, pack_size_base_qty, pack_price, unit_price_base, is_active, quoted_at) VALUES ($1,$2,$3,$4,1000,150000,150,TRUE,CURRENT_DATE)")
            .bind(quote_cheap).bind(ta).bind(sup_id).bind(but).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO products (id, tenant_id, category_id, name, slug, is_published_storefront) VALUES ($1,$2,$3,'Brownies Dual',$4,TRUE)")
            .bind(prod_id).bind(ta).bind(cat_prd).bind(format!("br-dual-{sfx}")).execute(&mut *tx).await.unwrap();
        // Old deactivated variant (must be ignored!) + active variant (55000).
        sqlx::query("INSERT INTO product_variants (id, tenant_id, product_id, linked_inventory_item_id, sku_code, name, selling_price, is_active) VALUES ($1,$2,$3,$4,'FG-OLD','Arsip',1000,FALSE), ($5,$2,$3,$4,'FG-ACT','Aktif',55000,TRUE)")
            .bind(old_var).bind(ta).bind(prod_id).bind(fg_item).bind(active_var).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();

    Fix { ta, tb, own_a, adm_a, kit_a, own_b, fg_item, sub_item, but, marg, oil, quote_cheap, active_var }
}

async fn cleanup(tenants: &[Uuid], users: &[Uuid]) {
    let mig_url = env::var("MIGRATION_DATABASE_URL").unwrap_or_else(|_| env::var("DATABASE_URL").unwrap());
    let pg = PgPoolOptions::new().max_connections(2).connect(&mig_url).await.expect("mig pg");
    let tables = [
        "security_audit_logs", "recipe_ingredients", "recipes", "supplier_item_prices",
        "inventory_item_substitution_groups", "product_variants", "products",
        "inventory_items", "substitution_groups", "suppliers", "units", "categories",
        "tenant_memberships",
    ];
    for t in tables {
        let _ = sqlx::query(&format!("DELETE FROM {t} WHERE tenant_id = ANY($1)")).bind(tenants).execute(&pg).await;
    }
    let _ = sqlx::query("DELETE FROM tenants WHERE id = ANY($1)").bind(tenants).execute(&pg).await;
    let _ = sqlx::query("DELETE FROM users WHERE id = ANY($1)").bind(users).execute(&pg).await;
}

#[tokio::test]
async fn live_hpp_simulator_mn_substitution_quotes_rbac_and_parity() {
    let (app, st) = setup().await;
    let f = seed(&st).await;
    let tok_own = issue_access_token(&st.config.jwt_secret, f.own_a, "oa@t", false, 15).unwrap();
    let tok_adm = issue_access_token(&st.config.jwt_secret, f.adm_a, "aa@t", false, 15).unwrap();
    let tok_kit = issue_access_token(&st.config.jwt_secret, f.kit_a, "ka@t", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, f.own_b, "ob@t", false, 15).unwrap();

    let (s, sub_r) = req(&app, "POST", "/api/v1/recipes", &tok_own, f.ta, Some(json!({
        "output_inventory_item_id": f.sub_item, "name": "Sub Ganache", "expected_yield_qty": "100",
        "ingredients": [{ "inventory_item_id": f.but, "qty_per_base_recipe": "50", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(s, StatusCode::CREATED, "sub: {sub_r}");
    let sub_rid = Uuid::parse_str(sub_r["data"]["id"].as_str().unwrap()).unwrap();

    let (s, fg_r) = req(&app, "POST", "/api/v1/recipes", &tok_own, f.ta, Some(json!({
        "output_inventory_item_id": f.fg_item, "name": "Dual Fat Brownies", "expected_yield_qty": "1",
        "ingredients": [
            { "inventory_item_id": f.but, "qty_per_base_recipe": "100", "scales_with_yield": true, "is_packaging": false },
            { "inventory_item_id": f.marg, "qty_per_base_recipe": "50", "scales_with_yield": true, "is_packaging": false }
        ]
    }))).await;
    assert_eq!(s, StatusCode::CREATED, "fg: {fg_r}");
    let fg_rid = Uuid::parse_str(fg_r["data"]["id"].as_str().unwrap()).unwrap();

    // 1. Context loads BOTH M:N pivot groups on BUT-1, excludes deactivated variant, flags BEP access.
    let (s, ctx_own) = req(&app, "GET", &format!("/api/v1/recipes/{fg_rid}/hpp-context"), &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK, "ctx: {ctx_own}");
    assert_eq!(ctx_own["data"]["can_read_bep_defaults"], true);
    let vars = ctx_own["data"]["variants"].as_array().unwrap();
    assert_eq!(vars.len(), 1, "deactivated variant must be excluded");
    assert_eq!(vars[0]["id"], f.active_var.to_string());
    let but_ctx = ctx_own["data"]["ingredients"].as_array().unwrap().iter().find(|i| i["sku_code"] == "BUT-1").unwrap();
    assert_eq!(but_ctx["supplier_quotes"].as_array().unwrap().len(), 1);
    let sub_codes: Vec<&str> = but_ctx["substitution_candidates"].as_array().unwrap()
        .iter().map(|c| c["substitution_group_code"].as_str().unwrap()).collect();
    assert!(sub_codes.contains(&"MENTEGA_MARGARIN") && sub_codes.contains(&"LEMAK_CAIR_CAKE"), "both M:N groups missing: {sub_codes:?}");

    // 2. Per-item `line_substitutions`: swap ONLY BUT-1 -> OIL-1 (ratio 0.8 => 20/gr), keep MARG-1 untouched, true item_name!
    let (s, sim_sub) = req(&app, "POST", &format!("/api/v1/recipes/{fg_rid}/simulate-hpp"), &tok_own, f.ta, Some(json!({
        "line_substitutions": { "BUT-1": f.oil }
    }))).await;
    assert_eq!(s, StatusCode::OK, "sim_sub: {sim_sub}");
    let lines = sim_sub["data"]["expanded_lines"].as_array().unwrap();
    let oil_ln = lines.iter().find(|l| l["item_code"] == "OIL-1").expect("OIL-1 line missing");
    assert_eq!(oil_ln["item_name"], "Minyak Cair", "replacement name must replace old Butter name");
    assert_eq!(oil_ln["substituted_from"], "BUT-1");
    assert_eq!(oil_ln["effective_unit_cost"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(20));
    assert!(lines.iter().any(|l| l["item_code"] == "MARG-1" && l["substituted_from"].is_null()), "MARG-1 must NOT be overwritten");

    // 3. Self-substitution skip + supplier quote override (150 vs ref 200).
    let (s, sim_q) = req(&app, "POST", &format!("/api/v1/recipes/{fg_rid}/simulate-hpp"), &tok_own, f.ta, Some(json!({
        "line_substitutions": { "BUT-1": f.but },
        "supplier_price_overrides": { (f.but.to_string()): f.quote_cheap }
    }))).await;
    assert_eq!(s, StatusCode::OK, "sim_q: {sim_q}");
    let but_ln = sim_q["data"]["expanded_lines"].as_array().unwrap().iter().find(|l| l["item_code"] == "BUT-1").unwrap();
    assert!(but_ln["substituted_from"].is_null(), "self-sub must be skipped");
    assert_eq!(but_ln["cost_source"], "SELECTED_QUOTE");
    assert_eq!(but_ln["supplier_label"], "Supplier Murah");
    assert_eq!(but_ln["effective_unit_cost"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(150));

    // 4. Conservative vs optimistic profit range + Option B monotonicity + active variant price 55000.
    assert_eq!(sim_q["data"]["active_selling_price_low"].as_str().unwrap().parse::<Decimal>().unwrap(), Decimal::from(55000));
    let cons: Decimal = sim_q["data"]["profit_unit_conservative_low"].as_str().unwrap().parse().unwrap();
    let opt: Decimal = sim_q["data"]["profit_unit_optimistic_high"].as_str().unwrap().parse().unwrap();
    assert!(opt > cons, "optimistic ({opt}) must exceed conservative ({cons})");
    let rec_lo: Decimal = sim_q["data"]["recommended_price_low"].as_str().unwrap().parse().unwrap();
    let rec_hi: Decimal = sim_q["data"]["recommended_price_high"].as_str().unwrap().parse().unwrap();
    assert!(rec_hi >= rec_lo, "Option B rec_hi ({rec_hi}) must be >= rec_lo ({rec_lo})");

    // 5. Sub-recipe with 0 variants -> price_not_set=true and negative_margin_warning=false!
    let (s, sim_sr) = req(&app, "POST", &format!("/api/v1/recipes/{sub_rid}/simulate-hpp"), &tok_own, f.ta, Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK, "sim_sr: {sim_sr}");
    assert_eq!(sim_sr["data"]["price_not_set"], true);
    assert_eq!(sim_sr["data"]["negative_margin_warning"], false);

    // 6. RBAC: ADMIN_OUTLET gets 200 with can_read_bep_defaults=false; KITCHEN_WAREHOUSE gets 403 by default.
    let (s, ctx_adm) = req(&app, "GET", &format!("/api/v1/recipes/{fg_rid}/hpp-context"), &tok_adm, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(ctx_adm["data"]["can_read_bep_defaults"], false);
    assert_eq!(req(&app, "GET", &format!("/api/v1/recipes/{fg_rid}/hpp-context"), &tok_kit, f.ta, None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(req(&app, "POST", &format!("/api/v1/recipes/{fg_rid}/simulate-hpp"), &tok_kit, f.ta, Some(json!({}))).await.0, StatusCode::FORBIDDEN);

    // 7. Cross-tenant isolation: Tenant B gets 404.
    assert_eq!(req(&app, "GET", &format!("/api/v1/recipes/{fg_rid}/hpp-context"), &tok_b, f.tb, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(req(&app, "POST", &format!("/api/v1/recipes/{fg_rid}/simulate-hpp"), &tok_b, f.tb, Some(json!({}))).await.0, StatusCode::NOT_FOUND);

    cleanup(&[f.ta, f.tb], &[f.own_a, f.adm_a, f.kit_a, f.own_b]).await;
}
