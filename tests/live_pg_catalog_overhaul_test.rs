use std::env;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use craftelist_api::config::AppConfig;
use craftelist_api::db::rls_tx::{with_auth_tx, with_tenant_tx};
use craftelist_api::security::jwt::issue_access_token;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

fn test_config() -> AppConfig {
    let db = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis = env::var("REDIS_URL").unwrap_or_else(|_| "redis://redis:6379/0".to_owned());
    let jwt = env::var("JWT_SECRET").unwrap_or_else(|_| "test-jwt-secret-32-chars-minimum!".to_owned());
    AppConfig {
        app_host: "127.0.0.1".to_owned(), app_port: 8080, database_url: db, database_max_connections: 5,
        redis_url: redis, jwt_secret: jwt, jwt_access_ttl_minutes: 15, jwt_refresh_ttl_days: 7,
        webhook_signature_secret: "test-webhook-secret-32-chars-min!".to_owned(), data_encryption_key: [7u8; 32],
        cors_allowed_origins: vec!["http://localhost:3102".to_owned()],
        s3_endpoint: "http://minio:9000".to_owned(), s3_public_endpoint: "http://localhost:9010".to_owned(),
        s3_region: "us-east-1".to_owned(), s3_access_key: "minioadmin".to_owned(), s3_secret_key: "minioadmin".to_owned(),
        s3_public_media_bucket: "craftelist-public".to_owned(), s3_private_bucket: "craftelist-private".to_owned(),
        s3_signed_url_ttl_seconds: 300, walk_in_reservation_ttl_minutes: 15, holiday_feed_url: None,
    }
}

async fn setup_app() -> (axum::Router, AppState) {
    let cfg = test_config();
    let pg = PgPoolOptions::new().max_connections(5).connect(&cfg.database_url).await.expect("pg");
    let redis = redis::Client::open(cfg.redis_url.as_str()).expect("redis").get_connection_manager().await.expect("redis conn");
    let s3 = S3Signer::from_config(&cfg);
    let st = AppState { config: cfg, pg, redis, s3 };
    let app = build_router(st.clone()).expect("router");
    (app, st)
}

async fn req_json(app: &axum::Router, method: &str, uri: &str, tok: &str, tid: Uuid, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder().method(method).uri(uri)
        .header("Authorization", format!("Bearer {tok}"))
        .header("X-Tenant-Id", tid.to_string());
    let req = match body {
        Some(v) => b.header("Content-Type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})))
}

struct CatFix {
    ta: Uuid, tb: Uuid, own_a: Uuid, kit_a: Uuid, own_b: Uuid,
    cat_a: Uuid, unit_a: Uuid, out_a: Uuid, sup_a: Uuid, loc_a: Uuid,
    asset_live: Uuid, asset_deleted: Uuid,
}

async fn seed_fix(st: &AppState) -> CatFix {
    let sfx = &Uuid::now_v7().simple().to_string()[24..];
    let (own_a, kit_a, own_b) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let (ta, tb) = (Uuid::now_v7(), Uuid::now_v7());
    with_auth_tx(&st.pg, move |mut tx| async move {
        for (uid, em) in [(own_a, "oa"), (kit_a, "ka"), (own_b, "ob")] {
            sqlx::query("INSERT INTO users (id, email, password_hash, full_name) VALUES ($1,$2,'hash','Cat Test')")
                .bind(uid).bind(format!("c20-{em}-{sfx}@test.local")).execute(&mut *tx).await.unwrap();
        }
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'Cat A',$3,'ACTIVE','Asia/Jakarta')")
            .bind(ta).bind(format!("tc20-a-{sfx}")).bind(own_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO tenants (id, slug, business_name, owner_user_id, status, timezone) VALUES ($1,$2,'Cat B',$3,'ACTIVE','Asia/Jakarta')")
            .bind(tb).bind(format!("tc20-b-{sfx}")).bind(own_b).execute(&mut *tx).await.unwrap();
        for (t, u, r) in [(ta, own_a, "OWNER"), (ta, kit_a, "KITCHEN_WAREHOUSE"), (tb, own_b, "OWNER")] {
            sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) VALUES ($1,$2,$3,$4::tenant_member_role,TRUE)")
                .bind(Uuid::now_v7()).bind(t).bind(u).bind(r).execute(&mut *tx).await.unwrap();
        }
        Ok(((), tx))
    }).await.unwrap();

    let (cat_a, unit_a, out_a, sup_a, loc_a, asset_live, asset_deleted) = (
        Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(),
        Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(),
    );
    with_tenant_tx(&st.pg, ta, own_a, move |mut tx| async move {
        let wh_id = Uuid::now_v7();
        sqlx::query("INSERT INTO outlets (id, tenant_id, code, name, address, city, is_open, daily_po_quota, qr_token) VALUES ($1,$2,'O1','Cab 1','Jl 1','BDG',TRUE,10,$3)")
            .bind(out_a).bind(ta).bind(format!("qr-c20-{sfx}")).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO categories (id, tenant_id, category_scope, name) VALUES ($1,$2,'PRODUCT'::category_scope,'Kue')")
            .bind(cat_a).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) VALUES ($1,$2,'gr','Gram','MASS'::unit_dimension,TRUE)")
            .bind(unit_a).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO warehouses (id, tenant_id, outlet_id, code, name, is_central_kitchen) VALUES ($1,$2,$3,'WH','Gudang',TRUE)")
            .bind(wh_id).bind(ta).bind(out_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name) VALUES ($1,$2,$3,'RK','Rak')")
            .bind(loc_a).bind(ta).bind(wh_id).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO suppliers (id, tenant_id, code, name) VALUES ($1,$2,'SUP1','Supplier 1')")
            .bind(sup_a).bind(ta).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO public_media_assets (id, tenant_id, media_kind, storage_bucket, object_key, public_url, mime_type, size_bytes) VALUES ($1,$2,'PRODUCT_IMAGE'::public_media_kind,'craftelist-public',$3,$4,'image/jpeg',1234)")
            .bind(asset_live).bind(ta).bind(format!("tenants/{ta}/live-{sfx}.jpg")).bind(format!("http://localhost:9010/craftelist-public/live-{sfx}.jpg")).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO public_media_assets (id, tenant_id, media_kind, storage_bucket, object_key, public_url, mime_type, size_bytes, deleted_at) VALUES ($1,$2,'PRODUCT_IMAGE'::public_media_kind,'craftelist-public',$3,$4,'image/jpeg',1234,NOW())")
            .bind(asset_deleted).bind(ta).bind(format!("tenants/{ta}/del-{sfx}.jpg")).bind(format!("http://localhost:9010/craftelist-public/del-{sfx}.jpg")).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
    CatFix { ta, tb, own_a, kit_a, own_b, cat_a, unit_a, out_a, sup_a, loc_a, asset_live, asset_deleted }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn t_enh20_catalog_integrity_rbac_media_sync_and_rls() {
    let (app, st) = setup_app().await;
    let f = seed_fix(&st).await;
    let tok_own = issue_access_token(&st.config.jwt_secret, f.own_a, "oa@t", false, 15).unwrap();
    let tok_kit = issue_access_token(&st.config.jwt_secret, f.kit_a, "ka@t", false, 15).unwrap();
    let tok_b = issue_access_token(&st.config.jwt_secret, f.own_b, "ob@t", false, 15).unwrap();

    // 1. Create inventory item with soft-deleted image must fail 422
    let (s, _) = req_json(&app, "POST", "/api/v1/inventory-items", &tok_own, f.ta, Some(json!({
        "sku_code": "CHOC-50%", "name": "Cokelat 50%", "item_type": "RAW_MATERIAL",
        "category_id": f.cat_a, "base_unit_id": f.unit_a, "reference_unit_cost": "100",
        "image_asset_id": f.asset_deleted
    }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "soft-deleted media must be rejected");

    // 2. Create valid item + check-sku case-insensitive + ILIKE % escape
    let (s, item_res) = req_json(&app, "POST", "/api/v1/inventory-items", &tok_own, f.ta, Some(json!({
        "sku_code": "CHOC-50%", "name": "Cokelat 50%", "item_type": "RAW_MATERIAL",
        "category_id": f.cat_a, "base_unit_id": f.unit_a, "reference_unit_cost": "120",
        "default_shelf_life_days": 30, "image_asset_id": f.asset_live
    }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let item_id = Uuid::parse_str(item_res["data"]["id"].as_str().unwrap()).unwrap();
    assert_eq!(item_res["data"]["cost_visible"], true);
    assert_eq!(item_res["data"]["reference_unit_cost"], "120");

    let (s, chk) = req_json(&app, "GET", "/api/v1/inventory-items/check-sku?sku=choc-50%25", &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(chk["data"]["is_available"], false);

    // Clear shelf_life_days on PATCH
    let (s, upd) = req_json(&app, "PATCH", &format!("/api/v1/inventory-items/{item_id}"), &tok_own, f.ta, Some(json!({
        "clear_shelf_life": true
    }))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(upd["data"]["default_shelf_life_days"].is_null());

    // 3. KITCHEN_WAREHOUSE cannot see costs by default & cannot mutate
    let (s, list_kit) = req_json(&app, "GET", "/api/v1/inventory-items?page=1&per_page=10", &tok_kit, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list_kit["data"][0]["cost_visible"], false);
    assert!(list_kit["data"][0]["reference_unit_cost"].is_null());
    let (s, _) = req_json(&app, "POST", "/api/v1/inventory-items", &tok_kit, f.ta, Some(json!({
        "sku_code": "NOPE", "name": "Nope", "item_type": "RAW_MATERIAL",
        "category_id": f.cat_a, "base_unit_id": f.unit_a, "reference_unit_cost": "10"
    }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Dynamic RBAC: OWNER grants catalog.view_costs to KITCHEN_WAREHOUSE
    let (s, _) = req_json(&app, "PUT", "/api/v1/settings/rbac", &tok_own, f.ta, Some(json!({
        "updates": [{ "permission_key": "catalog.view_costs", "role": "KITCHEN_WAREHOUSE", "is_allowed": true }]
    }))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, list_kit2) = req_json(&app, "GET", "/api/v1/inventory-items?page=1&per_page=10", &tok_kit, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list_kit2["data"][0]["cost_visible"], true);
    assert_eq!(list_kit2["data"][0]["reference_unit_cost"], "120");

    // 4. Slug regex guard & product_images primary sync
    let (s, _) = req_json(&app, "POST", "/api/v1/products", &tok_own, f.ta, Some(json!({
        "category_id": f.cat_a, "name": "Bad Slug", "slug": "bad slug!", "is_published_storefront": true
    }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let (s, prod_res) = req_json(&app, "POST", "/api/v1/products", &tok_own, f.ta, Some(json!({
        "category_id": f.cat_a, "name": "Brownies Tes", "slug": "brownies-tes-50",
        "is_published_storefront": true, "image_asset_id": f.asset_live
    }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let prod_id = Uuid::parse_str(prod_res["data"]["id"].as_str().unwrap()).unwrap();

    let (s, gal) = req_json(&app, "GET", &format!("/api/v1/products/{prod_id}/images"), &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(gal["data"].as_array().unwrap().len(), 1);
    assert_eq!(gal["data"][0]["is_primary"], true);

    let (s, sc) = req_json(&app, "GET", "/api/v1/products/check-slug?slug=brownies-tes-50", &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(sc["data"]["is_available"], false);

    // ILIKE wildcard escape test: searching "50%" returns only "brownies-tes-50" (not unrelated) -> 0 here since no % in slug
    let (s, search_pct) = req_json(&app, "GET", "/api/v1/products?q=50%25", &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(search_pct["data"].as_array().unwrap().len(), 0);

    // 5. Modifier bounds, non-negative price_delta, GET /{id}, and summary
    let (s, _) = req_json(&app, "POST", "/api/v1/modifiers/groups", &tok_own, f.ta, Some(json!({
        "name": "Bad Bounds", "selection_mode": "MULTI", "min_select": 3, "max_select": 1
    }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let (s, grp_res) = req_json(&app, "POST", "/api/v1/modifiers/groups", &tok_own, f.ta, Some(json!({
        "name": "Topping", "selection_mode": "MULTI", "min_select": 0, "max_select": 3, "is_required": false
    }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let grp_id = Uuid::parse_str(grp_res["data"]["id"].as_str().unwrap()).unwrap();

    let (s, _) = req_json(&app, "POST", "/api/v1/modifiers", &tok_own, f.ta, Some(json!({
        "modifier_group_id": grp_id, "name": "Diskon Ilegal", "price_delta": "-5000"
    }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let (s, mod_res) = req_json(&app, "POST", "/api/v1/modifiers", &tok_own, f.ta, Some(json!({
        "modifier_group_id": grp_id, "name": "Extra Cokelat", "price_delta": "5000",
        "linked_inventory_item_id": item_id, "linked_qty_base": "20", "deduction_trigger": "ON_PRODUCTION"
    }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let mod_id = Uuid::parse_str(mod_res["data"]["id"].as_str().unwrap()).unwrap();
    assert_eq!(mod_res["data"]["linked_unit_code"], "gr");
    assert_eq!(mod_res["data"]["linked_unit_cost"], "120");

    let (s, get_m) = req_json(&app, "GET", &format!("/api/v1/modifiers/{mod_id}"), &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(get_m["data"]["name"], "Extra Cokelat");

    let (s, m_sum) = req_json(&app, "GET", "/api/v1/modifiers/summary", &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(m_sum["data"]["stock_linked_total"], 1);

    // 6. Delete guard blocks deleting item used by DRAFT PO (after removing modifier link or separate item)
    let (s, item2_res) = req_json(&app, "POST", "/api/v1/inventory-items", &tok_own, f.ta, Some(json!({
        "sku_code": "FLOUR-1", "name": "Tepung", "item_type": "RAW_MATERIAL",
        "category_id": f.cat_a, "base_unit_id": f.unit_a, "reference_unit_cost": "15"
    }))).await;
    assert_eq!(s, StatusCode::CREATED);
    let item2_id = Uuid::parse_str(item2_res["data"]["id"].as_str().unwrap()).unwrap();

    with_tenant_tx(&st.pg, f.ta, f.own_a, move |mut tx| async move {
        let po_id = Uuid::now_v7();
        sqlx::query("INSERT INTO purchase_orders (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, total_amount, payment_status, status) VALUES ($1,$2,$3,$4,'PO-C20-1',CURRENT_DATE,15000,'TEMPO'::purchase_payment_status,'DRAFT'::purchase_order_status)")
            .bind(po_id).bind(f.ta).bind(f.out_a).bind(f.sup_a).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO purchase_order_items (id, tenant_id, purchase_order_id, inventory_item_id, qty_purchased, qty_base_received, pack_price, actual_total_cost, lot_code, storage_location_id) VALUES ($1,$2,$3,$4,1,1000,15000,15000,'L-PO-1',$5)")
            .bind(Uuid::now_v7()).bind(f.ta).bind(po_id).bind(item2_id).bind(f.loc_a).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();

    let (s, _) = req_json(&app, "DELETE", &format!("/api/v1/inventory-items/{item2_id}"), &tok_own, f.ta, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "item referenced by DRAFT PO cannot be deleted");

    // 7. Cross-tenant RLS isolation: tenant B sees 0 of tenant A's items/products/modifiers
    let (s, b_items) = req_json(&app, "GET", "/api/v1/inventory-items", &tok_b, f.tb, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b_items["data"].as_array().unwrap().len(), 0);
    let (s, b_prods) = req_json(&app, "GET", "/api/v1/products", &tok_b, f.tb, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b_prods["data"].as_array().unwrap().len(), 0);
    let (s, b_mods) = req_json(&app, "GET", "/api/v1/modifiers", &tok_b, f.tb, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b_mods["data"].as_array().unwrap().len(), 0);

    // Cleanup test tenants safely
    with_auth_tx(&st.pg, move |mut tx| async move {
        let _ = sqlx::query("DELETE FROM tenant_role_policies WHERE tenant_id = ANY($1)").bind(vec![f.ta, f.tb]).execute(&mut *tx).await;
        Ok(((), tx))
    }).await.unwrap();
}
