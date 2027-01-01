use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

use craftelist_api::config::AppConfig;
use craftelist_api::storage::s3::S3Signer;
use craftelist_api::{build_router, AppState};

struct TestApp {
    router: Router,
}

struct ItemSpec<'a> {
    cat: &'a str,
    unit: &'a str,
    sku: &'a str,
    name: &'a str,
    item_type: &'a str,
    unit_cost: &'a str,
    sub_group: Option<&'a str>,
}

async fn setup_app() -> TestApp {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let redis_url = std::env::var("REDIS_URL").expect("REDIS_URL must be set");
    let jwt_secret = "live_pg_5c_jwt_secret_at_least_32_characters_long_001".to_owned();
    let cfg = AppConfig {
        app_host: "0.0.0.0".to_owned(),
        app_port: 8080,
        database_url: db_url.clone(),
        database_max_connections: 5,
        redis_url: redis_url.clone(),
        jwt_secret: jwt_secret.clone(),
        jwt_access_ttl_minutes: 15,
        jwt_refresh_ttl_days: 30,
        webhook_signature_secret: "live_pg_5c_webhook_secret_at_least_32_characters_002".to_owned(),
        data_encryption_key: [23u8; 32],
        cors_allowed_origins: vec!["https://app.craftelist.test".to_owned()],
        s3_endpoint: "https://minio.local.invalid".to_owned(),
        s3_public_endpoint: "https://minio.local.invalid".to_owned(),
        s3_region: "us-east-1".to_owned(),
        s3_access_key: "test_s3_key".to_owned(),
        s3_secret_key: "test_s3_secret".to_owned(),
        s3_public_media_bucket: "craftelist-public-media".to_owned(),
        s3_private_bucket: "craftelist-private-assets".to_owned(),
        s3_signed_url_ttl_seconds: 300,
        walk_in_reservation_ttl_minutes: 15,
        holiday_feed_url: None,
    };
    let pg = PgPoolOptions::new()
        .max_connections(5)
        .connect(&db_url)
        .await
        .expect("connect pg");
    let redis =
        redis::aio::ConnectionManager::new(redis::Client::open(redis_url).expect("redis url"))
            .await
            .expect("connect redis");
    let s3 = S3Signer::from_config(&cfg);
    let router = build_router(AppState {
        config: cfg,
        pg,
        redis,
        s3,
    })
    .expect("build router");
    TestApp { router }
}

async fn send(
    router: &Router,
    method: Method,
    uri: &str,
    token: &str,
    tenant_id: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("X-Tenant-Id", tenant_id);
    let req = if let Some(val) = body {
        b = b.header(header::CONTENT_TYPE, "application/json");
        b.body(Body::from(val.to_string())).expect("request body")
    } else {
        b.body(Body::empty()).expect("empty body")
    };
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .expect("body bytes");
    let json: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

async fn register_tenant(app: &TestApp, label: &str) -> (String, String, String, String) {
    let tag = &Uuid::now_v7().simple().to_string()[..8];
    let email = format!("{label}_{tag}@craftelist.test");
    let payload = json!({
        "email": email,
        "password": "PasswordKu!2026",
        "full_name": format!("Owner {label}"),
        "business_name": format!("Bakery {label} {tag}"),
        "business_slug": format!("bakery-{}-{tag}", label.replace('_', "-")),
        "privacy_consent_accepted": true
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/register")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .expect("register req");
    let resp = app
        .router
        .clone()
        .oneshot(req)
        .await
        .expect("register call");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("reg bytes");
    let val: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    assert_eq!(status, StatusCode::CREATED, "register failed: {val}");
    let tid = val["data"]["tenant_id"]
        .as_str()
        .expect("tenant_id")
        .to_owned();
    let tok = val["data"]["tokens"]["access_token"]
        .as_str()
        .expect("access_token")
        .to_owned();
    let (_, cats) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/categories?page=1&per_page=10",
        &tok,
        &tid,
        None,
    )
    .await;
    let cat_id = cats["data"][0]["id"].as_str().unwrap().to_owned();
    let (_, units) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/units?page=1&per_page=20",
        &tok,
        &tid,
        None,
    )
    .await;
    let unit_id = units["data"][0]["id"].as_str().unwrap().to_owned();
    (tok, tid, cat_id, unit_id)
}

async fn find_or_create_unit(
    app: &TestApp,
    tok: &str,
    tid: &str,
    code: &str,
    name: &str,
    dim: &str,
) -> String {
    let (_, units) = send(
        &app.router,
        Method::GET,
        "/api/v1/masters/units?page=1&per_page=50",
        tok,
        tid,
        None,
    )
    .await;
    if let Some(found) = units["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["code"].as_str().unwrap_or("").eq_ignore_ascii_case(code))
    {
        return found["id"].as_str().unwrap().to_owned();
    }
    let (st, res) = send(
        &app.router,
        Method::POST,
        "/api/v1/masters/units",
        tok,
        tid,
        Some(json!({ "code": code, "name": name, "dimension": dim, "is_base_unit": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create unit {code}: {res}");
    res["data"]["id"].as_str().unwrap().to_owned()
}

async fn create_item(app: &TestApp, tok: &str, tid: &str, spec: ItemSpec<'_>) -> String {
    let (st, res) = send(
        &app.router,
        Method::POST,
        "/api/v1/inventory-items",
        tok,
        tid,
        Some(json!({
            "sku_code": spec.sku, "name": spec.name, "item_type": spec.item_type,
            "category_id": spec.cat, "base_unit_id": spec.unit, "pack_size_base_qty": "1",
            "reference_unit_cost": spec.unit_cost, "min_stock_alert": "0",
            "substitution_group": spec.sub_group
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create item {}: {res}", spec.sku);
    res["data"]["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn t_5c_01_inventory_items_crud_and_filter() {
    let app = setup_app().await;
    let (tok, tid, cat, unit) = register_tenant(&app, "inv").await;
    let raw = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "RAW-1",
            name: "Tepung",
            item_type: "RAW_MATERIAL",
            unit_cost: "13",
            sub_group: None,
        },
    )
    .await;
    let _pkg = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "PKG-1",
            name: "Box",
            item_type: "PACKAGING",
            unit_cost: "2000",
            sub_group: None,
        },
    )
    .await;
    let (st, dup) = send(
        &app.router,
        Method::POST,
        "/api/v1/inventory-items",
        &tok,
        &tid,
        Some(json!({
            "sku_code": "RAW-1", "name": "Dup", "item_type": "RAW_MATERIAL", "category_id": cat,
            "base_unit_id": unit, "reference_unit_cost": "10"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "duplicate sku must 409: {dup}");
    let (st, list) = send(
        &app.router,
        Method::GET,
        "/api/v1/inventory-items?item_type=PACKAGING",
        &tok,
        &tid,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list["data"].as_array().unwrap().len(), 1);
    let (st, upd) = send(
        &app.router,
        Method::PATCH,
        &format!("/api/v1/inventory-items/{raw}"),
        &tok,
        &tid,
        Some(json!({
            "sku_code": "RAW-1", "name": "Tepung Protein Sedang", "item_type": "RAW_MATERIAL",
            "category_id": cat, "base_unit_id": unit, "reference_unit_cost": "14.5"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "patch item: {upd}");
    assert_eq!(upd["data"]["reference_unit_cost"], "14.5");
    let (st, _) = send(
        &app.router,
        Method::DELETE,
        &format!("/api/v1/inventory-items/{raw}"),
        &tok,
        &tid,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn t_5c_02_product_with_recipe_ammonia_and_variants() {
    let app = setup_app().await;
    let (tok, tid, cat, unit) = register_tenant(&app, "prod").await;
    let flour = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "FL-1",
            name: "Tepung",
            item_type: "RAW_MATERIAL",
            unit_cost: "13",
            sub_group: None,
        },
    )
    .await;
    let (st, prod) = send(&app.router, Method::POST, "/api/v1/products/with-recipe", &tok, &tid, Some(json!({
        "product": {
            "category_id": cat, "name": "Brownies XSS Test", "slug": "brownies-xss",
            "description": "<p>Brownies <b>Premium</b></p><script>alert(1)</script>",
            "is_preorder_enabled": true, "is_ready_stock_enabled": true, "is_published_storefront": true
        },
        "sku_code": "BRW-XSS-1", "variant_name": "Reguler", "base_unit_id": unit, "selling_price": "50000",
        "product_fulfillment_mode": "HYBRID", "po_quota_weight": 2,
        "recipe": {
            "name": "Resep XSS", "base_recipe_multiplier": "1", "expected_yield_qty": "1",
            "ingredients": [{ "inventory_item_id": flour, "qty_per_base_recipe": "100", "scales_with_yield": true, "is_packaging": false }]
        }
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "with-recipe failed: {prod}");
    let desc = prod["data"]["description"].as_str().unwrap();
    assert!(desc.contains("<b>Premium</b>"), "safe HTML kept: {desc}");
    assert!(!desc.contains("<script>"), "script stripped: {desc}");
    let pid = prod["data"]["id"].as_str().unwrap();
    assert!(prod["data"]["variants"][0]["live_hpp_murni_low"]
        .as_str()
        .is_some());
    assert_eq!(prod["data"]["variants"][0]["is_margin_eroded"], false);
    let fg_id = prod["data"]["variants"][0]["linked_inventory_item_id"]
        .as_str()
        .unwrap();
    let (st, var) = send(&app.router, Method::POST, &format!("/api/v1/products/{pid}/variants"), &tok, &tid, Some(json!({
        "sku_code": "BRW-XSS-2", "name": "Large", "linked_inventory_item_id": fg_id,
        "product_fulfillment_mode": "MADE_TO_ORDER_PO", "po_quota_weight": 3, "selling_price": "85000"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "create variant: {var}");
    let vid = var["data"]["id"].as_str().unwrap();
    let (st, _) = send(
        &app.router,
        Method::DELETE,
        &format!("/api/v1/products/{pid}/variants/{vid}"),
        &tok,
        &tid,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn t_5c_03_modifiers_crud_and_inventory_link_guard() {
    let app = setup_app().await;
    let (tok, tid, cat, unit) = register_tenant(&app, "mod").await;
    let almond = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "ALM-1",
            name: "Almond",
            item_type: "RAW_MATERIAL",
            unit_cost: "220",
            sub_group: None,
        },
    )
    .await;
    let (st, grp) = send(&app.router, Method::POST, "/api/v1/modifiers/groups", &tok, &tid, Some(json!({
        "name": "Topping Ekstra", "selection_mode": "MULTI", "min_select": 0, "max_select": 3, "is_required": false
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "create group: {grp}");
    let gid = grp["data"]["id"].as_str().unwrap();
    let (st, bad) = send(&app.router, Method::POST, "/api/v1/modifiers", &tok, &tid, Some(json!({
        "modifier_group_id": gid, "name": "Broken Link", "price_delta": "5000", "linked_inventory_item_id": almond
    }))).await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "partial link must 422: {bad}"
    );
    let (st, ok) = send(&app.router, Method::POST, "/api/v1/modifiers", &tok, &tid, Some(json!({
        "modifier_group_id": gid, "name": "Extra Almond", "price_delta": "7000",
        "linked_inventory_item_id": almond, "linked_qty_base": "10", "deduction_trigger": "ON_PRODUCTION"
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "linked modifier: {ok}");
    assert_eq!(ok["data"]["deduction_trigger"], "ON_PRODUCTION");
}

#[tokio::test]
async fn t_5c_04_sub_recipe_one_level_ok_two_level_rejected_and_clone() {
    let app = setup_app().await;
    let (tok, tid, cat, unit) = register_tenant(&app, "sub").await;
    let butter = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "BTR-1",
            name: "Butter",
            item_type: "RAW_MATERIAL",
            unit_cost: "200",
            sub_group: None,
        },
    )
    .await;
    let sub1 = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "SUB-1",
            name: "Ganache Base",
            item_type: "SUB_RECIPE",
            unit_cost: "0",
            sub_group: None,
        },
    )
    .await;
    let sub2 = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "SUB-2",
            name: "Frosting L2",
            item_type: "SUB_RECIPE",
            unit_cost: "0",
            sub_group: None,
        },
    )
    .await;
    let fg = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "FG-1",
            name: "Cake",
            item_type: "FINISHED_GOOD",
            unit_cost: "0",
            sub_group: None,
        },
    )
    .await;
    let fg_clone = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &unit,
            sku: "FG-2",
            name: "Cake Clone",
            item_type: "FINISHED_GOOD",
            unit_cost: "0",
            sub_group: None,
        },
    )
    .await;

    let (st, _) = send(&app.router, Method::POST, "/api/v1/recipes", &tok, &tid, Some(json!({
        "output_inventory_item_id": sub1, "name": "Resep Ganache", "expected_yield_qty": "100",
        "ingredients": [{ "inventory_item_id": butter, "qty_per_base_recipe": "50", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, nested) = send(&app.router, Method::POST, "/api/v1/recipes", &tok, &tid, Some(json!({
        "output_inventory_item_id": sub2, "name": "Resep L2 Illegal", "expected_yield_qty": "100",
        "ingredients": [{ "inventory_item_id": sub1, "qty_per_base_recipe": "50", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(
        st,
        StatusCode::UNPROCESSABLE_ENTITY,
        "2-level sub-recipe must 422: {nested}"
    );

    let (st, parent) = send(&app.router, Method::POST, "/api/v1/recipes", &tok, &tid, Some(json!({
        "output_inventory_item_id": fg, "name": "Resep Cake", "expected_yield_qty": "1",
        "ingredients": [{ "inventory_item_id": sub1, "qty_per_base_recipe": "20", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "1-level sub-recipe ok: {parent}");
    let rid = parent["data"]["id"].as_str().unwrap();
    let (st, sim) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/recipes/{rid}/simulate-hpp"),
        &tok,
        &tid,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sub-recipe sim: {sim}");
    assert_eq!(sim["data"]["direct_cogs_batch"], "2000.0000");

    let (st, cloned) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/recipes/{rid}/clone"),
        &tok,
        &tid,
        Some(json!({
            "new_name": "Resep Cake Clone", "target_output_inventory_item_id": fg_clone
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "clone recipe: {cloned}");
    assert_eq!(cloned["data"]["ingredients"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn t_5c_05_brocit_ac1_live_http_hpp_parity_and_margin_erosion() {
    let app = setup_app().await;
    let (tok, tid, cat, _u) = register_tenant(&app, "brocit").await;
    let gr = find_or_create_unit(&app, &tok, &tid, "gr", "Gram", "MASS").await;
    let btr = find_or_create_unit(&app, &tok, &tid, "butir", "Butir", "COUNT").await;
    let pcs = find_or_create_unit(&app, &tok, &tid, "pcs", "Pieces", "COUNT").await;

    let raw_defs = [
        ("BHN-01", "DCC (Colatta)", &gr, "80.0000", "150", None),
        ("BHN-02", "MINYAK GORENG", &gr, "22.5000", "30", None),
        ("BHN-03", "BUTTER (Anchor)", &gr, "248.8889", "0", None),
        ("BHN-04", "MARGARIN", &gr, "45.0000", "60", None),
        ("BHN-05", "TELUR", &btr, "1875.0000", "2", None),
        ("BHN-06", "GULA PASIR", &gr, "20.0000", "100", None),
        ("BHN-07", "GARAM", &gr, "15.0000", "1", None),
        ("BHN-08", "TEPUNG PRODANG", &gr, "13.0000", "100", None),
        ("BHN-09", "ESPRESSO", &gr, "1100.0000", "0", None),
        (
            "BHN-10",
            "COKELAT BUBUK (Van Houten)",
            &gr,
            "272.7273",
            "20",
            Some("COKELAT_BUBUK"),
        ),
        ("BHN-12", "ALMOND SLICE", &gr, "220.0000", "5", None),
        ("BHN-13", "KEJU CHEDDAR", &gr, "60.0000", "5", None),
        ("BHN-15", "KACANG TANAH", &gr, "70.0000", "0", None),
        ("BHN-16", "CHOCOCHIP", &gr, "110.0000", "5", None),
    ];
    let mut ings = Vec::new();
    for (sku, name, u, cost, qty, grp) in raw_defs {
        let id = create_item(
            &app,
            &tok,
            &tid,
            ItemSpec {
                cat: &cat,
                unit: u,
                sku,
                name,
                item_type: "RAW_MATERIAL",
                unit_cost: cost,
                sub_group: grp,
            },
        )
        .await;
        ings.push(json!({ "inventory_item_id": id, "qty_per_base_recipe": qty, "scales_with_yield": true, "is_packaging": false, "substitution_group": grp }));
    }
    let bensdorp = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &gr,
            sku: "BHN-11",
            name: "COKELAT BUBUK (Bensdorp)",
            item_type: "RAW_MATERIAL",
            unit_cost: "110.0000",
            sub_group: Some("COKELAT_BUBUK"),
        },
    )
    .await;
    let box_id = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &pcs,
            sku: "KMS-02",
            name: "BOX 20X10",
            item_type: "PACKAGING",
            unit_cost: "2000.0000",
            sub_group: None,
        },
    )
    .await;
    let stiker = create_item(
        &app,
        &tok,
        &tid,
        ItemSpec {
            cat: &cat,
            unit: &pcs,
            sku: "KMS-04",
            name: "STIKER",
            item_type: "PACKAGING",
            unit_cost: "70.0000",
            sub_group: None,
        },
    )
    .await;
    ings.push(json!({ "inventory_item_id": box_id, "qty_per_base_recipe": "5", "scales_with_yield": false, "is_packaging": true }));
    ings.push(json!({ "inventory_item_id": stiker, "qty_per_base_recipe": "5", "scales_with_yield": false, "is_packaging": true }));

    let (st, prod) = send(&app.router, Method::POST, "/api/v1/products/with-recipe", &tok, &tid, Some(json!({
        "product": { "category_id": cat, "name": "Brownies Citra Reguler 20x10", "slug": "bcg-reg", "is_preorder_enabled": true, "is_ready_stock_enabled": true, "is_published_storefront": true },
        "sku_code": "BCG-REG", "variant_name": "Reguler 20x10", "base_unit_id": pcs, "selling_price": "55000",
        "recipe": { "name": "Resep BCG-REG", "base_recipe_multiplier": "4", "expected_yield_qty": "5", "labor_low_pct": "20", "labor_high_pct": "30", "ops_low_pct": "10", "ops_high_pct": "20", "risk_pct": "5", "profit_low_pct": "30", "profit_high_pct": "50", "ingredients": ings }
    }))).await;
    assert_eq!(st, StatusCode::CREATED, "BCG-REG create: {prod}");
    let pid = prod["data"]["id"].as_str().unwrap();
    let vid = prod["data"]["variants"][0]["id"].as_str().unwrap();
    let fg_id = prod["data"]["variants"][0]["linked_inventory_item_id"]
        .as_str()
        .unwrap();
    let (_, recs) = send(
        &app.router,
        Method::GET,
        "/api/v1/recipes",
        &tok,
        &tid,
        None,
    )
    .await;
    let rid = recs["data"][0]["id"].as_str().unwrap();

    let (st, sim) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/recipes/{rid}/simulate-hpp"),
        &tok,
        &tid,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sim ac1: {sim}");
    assert_eq!(sim["data"]["hpp_murni_unit_low_rounded"], "35027");
    assert_eq!(sim["data"]["net_profit_unit_low_rounded"], "19973");
    assert_eq!(sim["data"]["take_home_unit_low_rounded"], "25163");
    assert_eq!(sim["data"]["negative_margin_warning"], false);

    let (st, sub) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/recipes/{rid}/simulate-hpp"),
        &tok,
        &tid,
        Some(json!({
            "substitutions": { "COKELAT_BUBUK": bensdorp }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "sim sub: {sub}");
    assert_eq!(sub["data"]["hpp_murni_unit_low_rounded"], "31512");
    assert_eq!(sub["data"]["net_profit_unit_low_rounded"], "23488");

    let (st, ero) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/recipes/{rid}/simulate-hpp"),
        &tok,
        &tid,
        Some(json!({
            "custom_selling_price": "30000"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ero["data"]["negative_margin_warning"], true);
    let (st, _) = send(&app.router, Method::PATCH, &format!("/api/v1/products/{pid}/variants/{vid}"), &tok, &tid, Some(json!({
        "sku_code": "BCG-REG", "name": "Reguler 20x10", "linked_inventory_item_id": fg_id, "selling_price": "30000"
    }))).await;
    assert_eq!(st, StatusCode::OK);
    let (_, plist) = send(
        &app.router,
        Method::GET,
        "/api/v1/products",
        &tok,
        &tid,
        None,
    )
    .await;
    assert_eq!(plist["data"][0]["variants"][0]["is_margin_eroded"], true);
}

#[tokio::test]
async fn t_5c_06_cross_tenant_rls_isolation() {
    let app = setup_app().await;
    let (tok_a, tid_a, cat_a, unit_a) = register_tenant(&app, "rls_a").await;
    let (tok_b, tid_b, _cat_b, unit_b) = register_tenant(&app, "rls_b").await;
    let item_a = create_item(
        &app,
        &tok_a,
        &tid_a,
        ItemSpec {
            cat: &cat_a,
            unit: &unit_a,
            sku: "RLS-A",
            name: "Secret",
            item_type: "RAW_MATERIAL",
            unit_cost: "100",
            sub_group: None,
        },
    )
    .await;
    let fg_a = create_item(
        &app,
        &tok_a,
        &tid_a,
        ItemSpec {
            cat: &cat_a,
            unit: &unit_a,
            sku: "FG-RLSA",
            name: "Cake A",
            item_type: "FINISHED_GOOD",
            unit_cost: "0",
            sub_group: None,
        },
    )
    .await;
    let (_, rec_a) = send(&app.router, Method::POST, "/api/v1/recipes", &tok_a, &tid_a, Some(json!({
        "output_inventory_item_id": fg_a, "name": "Secret Recipe", "expected_yield_qty": "1",
        "ingredients": [{ "inventory_item_id": item_a, "qty_per_base_recipe": "10", "scales_with_yield": true, "is_packaging": false }]
    }))).await;
    let rid_a = rec_a["data"]["id"].as_str().unwrap();

    let (_, list_b) = send(
        &app.router,
        Method::GET,
        "/api/v1/inventory-items",
        &tok_b,
        &tid_b,
        None,
    )
    .await;
    assert!(list_b["data"].as_array().unwrap().is_empty());
    let (st, _) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/recipes/{rid_a}/simulate-hpp"),
        &tok_b,
        &tid_b,
        Some(json!({})),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "tenant B must not simulate tenant A recipe"
    );
    let (st, _) = send(
        &app.router,
        Method::POST,
        &format!("/api/v1/recipes/{rid_a}/clone"),
        &tok_b,
        &tid_b,
        Some(json!({
            "new_name": "Steal", "target_output_inventory_item_id": unit_b
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::NOT_FOUND,
        "tenant B must not clone tenant A recipe"
    );
}
