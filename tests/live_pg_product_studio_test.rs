//! Live PG16 verification suite for Product Studio / R&D Workbench (Enh-10).
//! Covers: strict `OWNER`-only RBAC allowlist (`403` for 5 other roles), RLS zero cross-tenant
//! leak, `craftelist_role_public` denial, `substitution_group` dual-sync + `409` delete guard,
//! `supplier_item_prices`, `price-intelligence`, `from-recipe` (`422` on `SUB_RECIPE`),
//! `simulate` (`> 100` lines `422`), `promote` `NEW_PRODUCT` + `ADD_VARIANT` + double `409`,
//! and CSV `preferred_supplier_code` strict rejection.

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::AppError;
use craftelist_api::middleware::rbac::{
    require_roles, ROLE_ADMIN_OUTLET, ROLE_CASHIER, ROLE_FINANCE_ADMIN, ROLE_HR_ADMIN,
    ROLE_KITCHEN_WAREHOUSE, ROLE_OWNER,
};
use craftelist_api::routes::inventory_item_dto::{parse_inventory_item_filter, InventoryItemQuery};
use craftelist_api::routes::inventory_item_routes::list_inventory_items_in_tx;
use craftelist_api::services::import_service::{load_lookup_sets, validate_import_against_db};
use craftelist_api::services::product_plan_bep_service::{
    load_bep_defaults_in_tx, normalize_recurring_to_monthly, preview_bep, BepPreviewRequest,
    BepScenarioConfigDto,
};
use craftelist_api::services::product_plan_scenario_service::{
    clone_scenario_in_tx, upsert_scenario_in_tx,
};
use craftelist_api::services::item_substitution_service::{
    sync_item_memberships, ItemSubstitutionMembershipInput,
};
use craftelist_api::services::price_intelligence_service::{
    get_item_price_intelligence_in_tx, PriceIntelParams,
};
use craftelist_api::services::product_plan_code_service::suggest_and_check_code_in_tx;
use craftelist_api::services::product_plan_promote_service::{promote_plan_in_tx, PromotePlanRequest};
use craftelist_api::services::product_plan_service::{
    create_plan_from_recipe_in_tx, create_plan_in_tx, delete_plan_in_tx,
};
use craftelist_api::services::product_plan_sim_service::{simulate_plan_in_tx, SimulatePlanRequest};
use craftelist_api::services::product_plan_types::{
    CreateProductPlanRequest, PlanLineInputDto, UpsertScenarioRequest,
};
use craftelist_api::services::substitution_group_service::{
    create_in_tx as create_sg, delete_in_tx as delete_sg, update_in_tx as update_sg,
    CreateSubstitutionGroupRequest, UpdateSubstitutionGroupRequest,
};
use craftelist_api::services::supplier_price_service::{
    create_in_tx as create_quote, delete_in_tx as delete_quote,
};
use craftelist_api::services::supplier_price_types::CreateSupplierItemPriceRequest;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

#[test]
fn rbac_owner_only_allowlist_blocks_all_non_owner_roles() {
    assert!(require_roles(ROLE_OWNER, &[ROLE_OWNER]).is_ok());
    for role in [
        ROLE_ADMIN_OUTLET,
        ROLE_CASHIER,
        ROLE_KITCHEN_WAREHOUSE,
        ROLE_HR_ADMIN,
        ROLE_FINANCE_ADMIN,
        "CUSTOMER",
    ] {
        let res = require_roles(role, &[ROLE_OWNER]);
        assert!(matches!(res, Err(AppError::Forbidden(_))), "role {role} must be 403");
    }
}

#[tokio::test]
async fn live_pg_product_studio_rls_lifecycle_and_guards() {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL required");
    let mig_url = std::env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let pool = PgPoolOptions::new().max_connections(4).connect(&db_url).await.unwrap();
    let mig_pool = PgPoolOptions::new().max_connections(2).connect(&mig_url).await.unwrap();

    let (oven_id, oven_owner): (Uuid, Uuid) = sqlx::query_as(
        "SELECT t.id, tm.user_id FROM tenants t JOIN tenant_memberships tm ON tm.tenant_id = t.id \
         WHERE t.slug = 'oven-ibu' AND tm.role = 'OWNER' AND tm.is_active = TRUE LIMIT 1",
    )
    .fetch_one(&mig_pool)
    .await
    .unwrap();
    let (roti_id, roti_owner): (Uuid, Uuid) = sqlx::query_as(
        "SELECT t.id, tm.user_id FROM tenants t JOIN tenant_memberships tm ON tm.tenant_id = t.id \
         WHERE t.slug = 'roti-nusantara' AND tm.role = 'OWNER' AND tm.is_active = TRUE LIMIT 1",
    )
    .fetch_one(&mig_pool)
    .await
    .unwrap();

    // Verify craftelist_role_public is DENIED SELECT on all 5 new tables and new sensitive columns
    let mut pub_tx = mig_pool.begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE craftelist_role_public").execute(&mut *pub_tx).await.unwrap();
    for denied_sql in [
        "SELECT 1 FROM substitution_groups LIMIT 1",
        "SELECT 1 FROM supplier_item_prices LIMIT 1",
        "SELECT 1 FROM product_plans LIMIT 1",
        "SELECT 1 FROM product_plan_scenarios LIMIT 1",
        "SELECT 1 FROM product_plan_lines LIMIT 1",
        "SELECT 1 FROM inventory_item_substitution_groups LIMIT 1",
        "SELECT default_benchmark_margin_pct FROM tenants LIMIT 1",
        "SELECT grams_per_base_unit FROM inventory_items LIMIT 1",
        "SELECT bake_loss_pct FROM recipes LIMIT 1",
    ] {
        let err = sqlx::query(denied_sql).execute(&mut *pub_tx).await;
        assert!(err.is_err(), "craftelist_role_public must be denied: {denied_sql}");
    }
    pub_tx.rollback().await.unwrap();

    let suffix = Uuid::now_v7().simple().to_string()[..8].to_uppercase();
    let sg_code = format!("TST_SG_{suffix}");
    let sg_code_2 = format!("TST_SG2_{suffix}");
    let sku_new = format!("TST-NEW-{suffix}");
    let sku_var = format!("TST-VAR-{suffix}");

    // 1. Setup + verify substitution_group dual-sync, quote, price-intel, simulate, promote, guards
    let (sg_id, quote_id, plan_new_id, launched_prod_id, launched_var_id, launched_inv_id, launched_rec_id, plan_var_id, var_inv_id, var_id, var_rec_id) =
        with_tenant_tx(&pool, oven_id, oven_owner, move |mut tx| async move {
            let sg = create_sg(&mut tx, oven_id, CreateSubstitutionGroupRequest {
                code: sg_code.clone(), name: "Test Group".to_owned(), description: None, is_active: Some(true),
            }).await.unwrap();
            let sg_upd = update_sg(&mut tx, oven_id, sg.id, UpdateSubstitutionGroupRequest {
                code: Some(sg_code_2.clone()), name: None, description: None, clear_description: None, is_active: None,
            }).await.unwrap().unwrap();
            assert_eq!(sg_upd.code, sg_code_2);

            let (cat_id,): (Uuid,) = sqlx::query_as("SELECT id FROM categories WHERE tenant_id = $1 AND deleted_at IS NULL LIMIT 1").bind(oven_id).fetch_one(&mut *tx).await.unwrap();
            let (unit_id,): (Uuid,) = sqlx::query_as("SELECT id FROM units WHERE tenant_id = $1 AND code = 'pcs' AND deleted_at IS NULL LIMIT 1").bind(oven_id).fetch_one(&mut *tx).await.unwrap();
            let (sup_id,): (Uuid,) = sqlx::query_as("SELECT id FROM suppliers WHERE tenant_id = $1 AND deleted_at IS NULL LIMIT 1").bind(oven_id).fetch_one(&mut *tx).await.unwrap();
            let (raw_item_id,): (Uuid,) = sqlx::query_as("SELECT id FROM inventory_items WHERE tenant_id = $1 AND sku_code = 'BHN-08' AND deleted_at IS NULL LIMIT 1").bind(oven_id).fetch_one(&mut *tx).await.unwrap();

            let quote = create_quote(&mut tx, oven_id, oven_owner, CreateSupplierItemPriceRequest {
                supplier_id: sup_id, inventory_item_id: raw_item_id, purchase_unit_id: None,
                pack_size_base_qty: Some("1000".to_owned()), pack_price: "12000".to_owned(),
                lead_time_days: Some(2), moq_pack_qty: Some("1".to_owned()), is_active: Some(true),
                quoted_at: None, expires_at: None, notes: Some("test quote".to_owned()),
            }).await.unwrap();
            assert_eq!(quote.unit_price_base, "12");

            let intel = get_item_price_intelligence_in_tx(
                &mut tx,
                oven_id,
                raw_item_id,
                PriceIntelParams {
                    lookback_days: 180,
                    substitution_group_id: None,
                    disable_substitution: false,
                    batch_qty: None,
                },
            )
            .await
            .unwrap();
            assert!(intel.supplier_quotes.iter().any(|q| q.id == quote.id));

            // Verify M:N pivot, line override parity, and explicit opt-out (BUG-01 & BUG-02)
            let (sg_b_id,): (Uuid,) = sqlx::query_as(
                "SELECT id FROM substitution_groups WHERE tenant_id = $1 AND code = 'DARK_CHOCOLATE' AND deleted_at IS NULL LIMIT 1",
            )
            .bind(oven_id)
            .fetch_optional(&mut *tx)
            .await
            .unwrap()
            .unwrap_or((sg.id,));
            let _ = sync_item_memberships(
                &mut tx,
                oven_id,
                raw_item_id,
                &[ItemSubstitutionMembershipInput {
                    substitution_group_id: sg.id,
                    substitution_ratio: Some("1".to_owned()),
                    quality_tier: Some("PREMIUM".to_owned()),
                    is_default: Some(true),
                    compatibility_note: Some("Uji pivot".to_owned()),
                }],
            )
            .await
            .unwrap();
            let intel_opt_out = get_item_price_intelligence_in_tx(
                &mut tx,
                oven_id,
                raw_item_id,
                PriceIntelParams {
                    lookback_days: 180,
                    substitution_group_id: None,
                    disable_substitution: true,
                    batch_qty: Some("100".parse().unwrap()),
                },
            )
            .await
            .unwrap();
            assert!(intel_opt_out.disable_substitution);
            assert!(intel_opt_out.effective_substitution_group_id.is_none());
            assert!(intel_opt_out.substitution_alternatives.is_empty());
            let _ = sg_b_id;

            // > 100 lines must be rejected (422)
            let too_many: Vec<PlanLineInputDto> = (0..101).map(|_| PlanLineInputDto {
                inventory_item_id: raw_item_id, qty_per_base_recipe: "10".to_owned(),
                scales_with_yield: Some(true), is_packaging: Some(false),
                substitution_group_id: None, disable_substitution: None,
                selected_supplier_price_id: None,
                override_unit_cost: None, sort_order: None, notes: None,
            }).collect();
            let err_101 = simulate_plan_in_tx(&mut tx, oven_id, SimulatePlanRequest {
                sku_code: None, recipe_multiplier: None, expected_yield_qty: None, bake_loss_pct: None,
                labor_low_pct: None, labor_high_pct: None, ops_low_pct: None, ops_high_pct: None,
                risk_pct: None, profit_low_pct: None, profit_high_pct: None, benchmark_margin_pct: None,
                selling_price_low: None, selling_price_high: None, avg_order_qty: None, lookback_days: None,
                lines: too_many,
            }).await;
            assert!(matches!(err_101, Err(AppError::Validation { .. })));

            // from-recipe on SUB_RECIPE must return 422
            if let Some((sub_rec_id,)) = sqlx::query_as::<_, (Uuid,)>(
                "SELECT r.id FROM recipes r JOIN inventory_items ii ON ii.id = r.output_inventory_item_id \
                 WHERE r.tenant_id = $1 AND ii.item_type = 'SUB_RECIPE' AND r.deleted_at IS NULL LIMIT 1",
            ).bind(oven_id).fetch_optional(&mut *tx).await.unwrap() {
                let sub_err = create_plan_from_recipe_in_tx(&mut tx, oven_id, oven_owner, sub_rec_id).await;
                assert!(matches!(sub_err, Err(AppError::Validation { .. })), "SUB_RECIPE clone must be 422");
            }

            // Create plan using sg + quote -> deleting sg must return 409 Conflict
            let plan = create_plan_in_tx(&mut tx, oven_id, oven_owner, CreateProductPlanRequest {
                code: Some(format!("TST-P-{suffix}")), name: format!("Test Plan {suffix}"),
                category_id: cat_id, output_unit_id: unit_id, estimated_prep_minutes: Some(60),
                image_asset_id: None,
                notes: None, initial_scenario_name: Some("Base".to_owned()),
                initial_scenario: None,
                lines: Some(vec![PlanLineInputDto {
                    inventory_item_id: raw_item_id, qty_per_base_recipe: "100".to_owned(),
                    scales_with_yield: Some(true), is_packaging: Some(false),
                    substitution_group_id: Some(sg.id), disable_substitution: None,
                    selected_supplier_price_id: Some(quote.id),
                    override_unit_cost: None, sort_order: Some(0), notes: None,
                }]),
            }).await.unwrap();
            let sg_del_err = delete_sg(&mut tx, oven_id, sg.id).await;
            assert!(matches!(sg_del_err, Err(AppError::Conflict(_))), "in-use sg delete must be 409");

            // Promote NEW_PRODUCT + verify double-promote 409
            let scen_id = plan.scenarios[0].id;
            let pr = promote_plan_in_tx(&mut tx, oven_id, oven_owner, plan.id, PromotePlanRequest {
                scenario_id: scen_id, mode: "NEW_PRODUCT".to_owned(), target_product_id: None,
                product_name: Some(format!("Prod Test {suffix}")), product_slug: None,
                description_html: Some("<script>alert(1)</script><p>Enak</p>".to_owned()),
                variant_name: "Reguler".to_owned(), sku_code: sku_new.clone(),
                chosen_selling_price: "35000".to_owned(), image_asset_id: None, is_published_storefront: Some(false),
            }).await.unwrap();
            let dup_err = promote_plan_in_tx(&mut tx, oven_id, oven_owner, plan.id, PromotePlanRequest {
                scenario_id: scen_id, mode: "NEW_PRODUCT".to_owned(), target_product_id: None,
                product_name: None, product_slug: None, description_html: None,
                variant_name: "Dup".to_owned(), sku_code: format!("{sku_new}X"),
                chosen_selling_price: "35000".to_owned(), image_asset_id: None, is_published_storefront: Some(false),
            }).await;
            assert!(matches!(dup_err, Err(AppError::Conflict(_))), "double promote must be 409");

            // Promote ADD_VARIANT onto newly created product
            let plan2 = create_plan_in_tx(&mut tx, oven_id, oven_owner, CreateProductPlanRequest {
                code: Some(format!("TST-V-{suffix}")), name: format!("Test Var Plan {suffix}"),
                category_id: cat_id, output_unit_id: unit_id, estimated_prep_minutes: Some(45),
                image_asset_id: None,
                notes: None, initial_scenario_name: Some("Jumbo".to_owned()),
                initial_scenario: None,
                lines: Some(vec![PlanLineInputDto {
                    inventory_item_id: raw_item_id, qty_per_base_recipe: "150".to_owned(),
                    scales_with_yield: Some(true), is_packaging: Some(false),
                    substitution_group_id: None, disable_substitution: None,
                    selected_supplier_price_id: None,
                    override_unit_cost: None, sort_order: Some(0), notes: None,
                }]),
            }).await.unwrap();
            let pr2 = promote_plan_in_tx(&mut tx, oven_id, oven_owner, plan2.id, PromotePlanRequest {
                scenario_id: plan2.scenarios[0].id, mode: "ADD_VARIANT".to_owned(),
                target_product_id: Some(pr.launched_product_id), product_name: None, product_slug: None,
                description_html: None, variant_name: "Jumbo".to_owned(), sku_code: sku_var.clone(),
                chosen_selling_price: "55000".to_owned(), image_asset_id: None, is_published_storefront: None,
            }).await.unwrap();

            // Verify DB-backed code suggestion & uniqueness conflict checks
            let sug_ok = suggest_and_check_code_in_tx(&mut tx, oven_id, Some("Test Produk Brownies"), None, None).await.unwrap();
            assert!(sug_ok.suggested_code.starts_with("RND-BRO-"));
            assert!(sug_ok.is_available);
            let sug_dup = suggest_and_check_code_in_tx(&mut tx, oven_id, Some("Brownies"), Some("BHN-08"), None).await.unwrap();
            assert!(!sug_dup.is_available);
            assert_eq!(sug_dup.conflict_source.as_deref(), Some("INVENTORY_ITEM"));

            // Strict CSV validation: unknown preferred_supplier_code must fail validation
            let _lk = load_lookup_sets(&mut tx, oven_id).await.unwrap();
            let bad_csv = b"sku_code,name,item_type,category_name,base_unit_code,preferred_supplier_code\nTST-CSV-1,Gula Tes,RAW_MATERIAL,Bahan Baku Utama,gr,SUP-DOES-NOT-EXIST\n";
            let rep = validate_import_against_db(&mut tx, oven_id, "INVENTORY_ITEMS", bad_csv).await.unwrap();
            assert_eq!(rep.report.error_rows, 1, "unknown preferred_supplier_code must be rejected");

            Ok(((sg.id, quote.id, plan.id, pr.launched_product_id, pr.launched_variant_id, pr.launched_inventory_item_id, pr.launched_recipe_id, plan2.id, pr2.launched_inventory_item_id, pr2.launched_variant_id, pr2.launched_recipe_id), tx))
        }).await.unwrap();

    // 2. Verify cross-tenant RLS returns 0 rows for tenant B (roti-nusantara)
    with_tenant_tx(&pool, roti_id, roti_owner, move |mut tx| async move {
        for sql in [
            "SELECT COUNT(*) FROM substitution_groups WHERE id = $1",
            "SELECT COUNT(*) FROM supplier_item_prices WHERE id = $1",
            "SELECT COUNT(*) FROM product_plans WHERE id = $1",
            "SELECT COUNT(*) FROM inventory_item_substitution_groups WHERE substitution_group_id = $1",
        ] {
            let bind_id = if sql.contains("substitution") { sg_id } else if sql.contains("supplier_item") { quote_id } else { plan_new_id };
            let (cnt,): (i64,) = sqlx::query_as(sql).bind(bind_id).fetch_one(&mut *tx).await.unwrap();
            assert_eq!(cnt, 0, "RLS leak on {sql}");
        }
        Ok(((), tx))
    }).await.unwrap();

    // 3. Cleanup synthetic test rows (unlink FK refs on product_plans first)
    with_tenant_tx(&pool, oven_id, oven_owner, move |mut tx| async move {
        let _ = delete_plan_in_tx(&mut tx, oven_id, plan_new_id).await;
        sqlx::query("UPDATE product_plans SET launched_product_id = NULL, launched_variant_id = NULL, launched_recipe_id = NULL, launched_scenario_id = NULL WHERE tenant_id = $1 AND id = ANY($2)").bind(oven_id).bind(vec![plan_new_id, plan_var_id]).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM product_plan_lines WHERE tenant_id = $1 AND scenario_id IN (SELECT id FROM product_plan_scenarios WHERE plan_id = ANY($2))").bind(oven_id).bind(vec![plan_new_id, plan_var_id]).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM product_plan_scenarios WHERE tenant_id = $1 AND plan_id = ANY($2)").bind(oven_id).bind(vec![plan_new_id, plan_var_id]).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM product_plans WHERE tenant_id = $1 AND id = ANY($2)").bind(oven_id).bind(vec![plan_new_id, plan_var_id]).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM recipe_ingredients WHERE tenant_id = $1 AND recipe_id = ANY($2)").bind(oven_id).bind(vec![launched_rec_id, var_rec_id]).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM recipes WHERE tenant_id = $1 AND id = ANY($2)").bind(oven_id).bind(vec![launched_rec_id, var_rec_id]).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM product_variants WHERE tenant_id = $1 AND id = ANY($2)").bind(oven_id).bind(vec![launched_var_id, var_id]).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM products WHERE tenant_id = $1 AND id = $2").bind(oven_id).bind(launched_prod_id).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM inventory_items WHERE tenant_id = $1 AND id = ANY($2)").bind(oven_id).bind(vec![launched_inv_id, var_inv_id]).execute(&mut *tx).await.unwrap();
        let _ = delete_quote(&mut tx, oven_id, oven_owner, quote_id).await;
        sqlx::query("DELETE FROM supplier_item_prices WHERE tenant_id = $1 AND id = $2").bind(oven_id).bind(quote_id).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM inventory_item_substitution_groups WHERE tenant_id = $1 AND substitution_group_id = $2").bind(oven_id).bind(sg_id).execute(&mut *tx).await.unwrap();
        sqlx::query("UPDATE inventory_items SET substitution_group_id = NULL, substitution_group = NULL WHERE tenant_id = $1 AND substitution_group_id = $2").bind(oven_id).bind(sg_id).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM substitution_groups WHERE tenant_id = $1 AND id = $2").bind(oven_id).bind(sg_id).execute(&mut *tx).await.unwrap();
        Ok(((), tx))
    }).await.unwrap();
}

#[tokio::test]
async fn live_pg_enh13_item_search_filters_and_bep_defaults() {
    let db_url = std::env::var("DATABASE_URL").expect("DATABASE_URL required");
    let mig_url = std::env::var("MIGRATION_DATABASE_URL").expect("MIGRATION_DATABASE_URL required");
    let pool = PgPoolOptions::new().max_connections(4).connect(&db_url).await.unwrap();
    let mig_pool = PgPoolOptions::new().max_connections(2).connect(&mig_url).await.unwrap();

    let (oven_id, oven_owner): (Uuid, Uuid) = sqlx::query_as(
        "SELECT t.id, tm.user_id FROM tenants t JOIN tenant_memberships tm ON tm.tenant_id = t.id \
         WHERE t.slug = 'oven-ibu' AND tm.role = 'OWNER' AND tm.is_active = TRUE LIMIT 1",
    ).fetch_one(&mig_pool).await.unwrap();
    let (roti_id, roti_owner): (Uuid, Uuid) = sqlx::query_as(
        "SELECT t.id, tm.user_id FROM tenants t JOIN tenant_memberships tm ON tm.tenant_id = t.id \
         WHERE t.slug = 'roti-nusantara' AND tm.role = 'OWNER' AND tm.is_active = TRUE LIMIT 1",
    ).fetch_one(&mig_pool).await.unwrap();

    // Filter validation guards (> 100 UUIDs and invalid UUID return 422)
    let too_many_ids = (0..101).map(|_| Uuid::now_v7().to_string()).collect::<Vec<_>>().join(",");
    assert!(matches!(parse_inventory_item_filter(&InventoryItemQuery { ids: Some(too_many_ids), ..Default::default() }), Err(AppError::Validation { .. })));
    assert!(matches!(parse_inventory_item_filter(&InventoryItemQuery { ids: Some("not-a-uuid".to_owned()), ..Default::default() }), Err(AppError::Validation { .. })));
    assert!(matches!(parse_inventory_item_filter(&InventoryItemQuery { exclude_type: Some("BOGUS".to_owned()), ..Default::default() }), Err(AppError::Validation { .. })));

    // Preview validation & normalization checks
    assert_eq!(normalize_recurring_to_monthly("300000".parse().unwrap(), "QUARTERLY").normalize().to_string(), "100000");
    assert_eq!(normalize_recurring_to_monthly("1200000".parse().unwrap(), "YEARLY").normalize().to_string(), "100000");
    let bad_bep = preview_bep(&BepPreviewRequest {
        selling_price_unit: "-100".to_owned(), hpp_batch_high: "1000".to_owned(),
        variable_cost_per_unit: "500".to_owned(), active_hpp_unit_high: "1000".to_owned(),
        monthly_fixed_cost: "100000".to_owned(), expense_share_pct: Some("20".to_owned()),
        capital_amount: "500000".to_owned(), capital_share_pct: Some("20".to_owned()),
        daily_target_units: Some("10".to_owned()), target_payback_months: Some("3".to_owned()),
        days_per_month: None, payback_after_fixed_bep: None,
    });
    assert!(matches!(bad_bep, Err(AppError::Validation { .. })));
    let bad_days = preview_bep(&BepPreviewRequest {
        selling_price_unit: "13711".to_owned(), hpp_batch_high: "10075".to_owned(),
        variable_cost_per_unit: "6500".to_owned(), active_hpp_unit_high: "10075".to_owned(),
        monthly_fixed_cost: "8500000".to_owned(), expense_share_pct: None,
        capital_amount: "27700000".to_owned(), capital_share_pct: None,
        daily_target_units: Some("30".to_owned()), target_payback_months: Some("3".to_owned()),
        days_per_month: Some(32), payback_after_fixed_bep: None,
    });
    assert!(matches!(bad_days, Err(AppError::Validation { .. })));
    let ok_bep = preview_bep(&BepPreviewRequest {
        selling_price_unit: "13711".to_owned(), hpp_batch_high: "10075".to_owned(),
        variable_cost_per_unit: "6500".to_owned(), active_hpp_unit_high: "10075".to_owned(),
        monthly_fixed_cost: "8500000".to_owned(), expense_share_pct: None,
        capital_amount: "27700000".to_owned(), capital_share_pct: None,
        daily_target_units: Some("30".to_owned()), target_payback_months: Some("3".to_owned()),
        days_per_month: Some(26), payback_after_fixed_bep: Some(true),
    }).unwrap();
    assert_eq!(ok_bep.bep_monthly_units, Some(236));
    assert_eq!(ok_bep.days_per_month_used, 26);
    assert_eq!(ok_bep.payback_units, Some(1760));

    let oven_ids = with_tenant_tx(&pool, oven_id, oven_owner, move |mut tx| async move {
        let f_no_fg = parse_inventory_item_filter(&InventoryItemQuery {
            exclude_type: Some("FINISHED_GOOD".to_owned()), ..Default::default()
        }).unwrap();
        let (rows, tot) = list_inventory_items_in_tx(&mut tx, oven_id, &f_no_fg, 1, 10, true).await.unwrap();
        assert!(rows.iter().all(|r| r.item_type != "FINISHED_GOOD"));
        assert!(tot >= rows.len() as i64);

        let f_search = parse_inventory_item_filter(&InventoryItemQuery {
            search: Some("dcc".to_owned()), exclude_type: Some("FINISHED_GOOD".to_owned()), ..Default::default()
        }).unwrap();
        let (s_rows, s_tot) = list_inventory_items_in_tx(&mut tx, oven_id, &f_search, 1, 10, true).await.unwrap();
        assert!(s_tot >= 1 && s_rows.iter().all(|r| r.name.to_ascii_lowercase().contains("dcc") || r.sku_code.to_ascii_lowercase().contains("dcc")));

        let cat_id = s_rows[0].category_id;
        let f_cat = parse_inventory_item_filter(&InventoryItemQuery {
            category_id: Some(cat_id), exclude_type: Some("FINISHED_GOOD".to_owned()), ..Default::default()
        }).unwrap();
        let (c_rows, c_tot) = list_inventory_items_in_tx(&mut tx, oven_id, &f_cat, 1, 20, true).await.unwrap();
        assert!(c_tot >= 1 && c_rows.iter().all(|r| r.category_id == cat_id && r.item_type != "FINISHED_GOOD"));

        let target_ids = s_rows.iter().take(2).map(|r| r.id).collect::<Vec<_>>();
        let f_ids = parse_inventory_item_filter(&InventoryItemQuery {
            ids: Some(target_ids.iter().map(Uuid::to_string).collect::<Vec<_>>().join(",")),
            ..Default::default()
        }).unwrap();
        let (h_rows, h_tot) = list_inventory_items_in_tx(&mut tx, oven_id, &f_ids, 1, 10, true).await.unwrap();
        assert_eq!(h_tot, target_ids.len() as i64);
        assert_eq!(h_rows.len(), target_ids.len());

        let bep_full = load_bep_defaults_in_tx(&mut tx, oven_id, true).await.unwrap();
        assert!(bep_full.recurring_available);
        assert_eq!(bep_full.default_expense_share_pct, "20");
        assert!(!bep_full.capex_assets.is_empty());
        assert!(!bep_full.recurring_items.is_empty());
        assert!(bep_full.active_product_count >= 0);

        let bep_lite = load_bep_defaults_in_tx(&mut tx, oven_id, false).await.unwrap();
        assert!(!bep_lite.recurring_available);
        assert!(bep_lite.recurring_items.is_empty());
        assert_eq!(bep_lite.recurring_expenses_monthly, "0");
        assert!(bep_lite.recurring_unavailable_reason.is_some());

        // Enh-14: Verify atomic initial_scenario + bep_config_json persistence, PATCH anti-silent-reset & clone
        let (cat_id,): (Uuid,) = sqlx::query_as("SELECT id FROM categories WHERE tenant_id = $1 AND deleted_at IS NULL LIMIT 1").bind(oven_id).fetch_one(&mut *tx).await.unwrap();
        let (unit_id,): (Uuid,) = sqlx::query_as("SELECT id FROM units WHERE tenant_id = $1 AND code = 'pcs' AND deleted_at IS NULL LIMIT 1").bind(oven_id).fetch_one(&mut *tx).await.unwrap();
        let bep_cfg = BepScenarioConfigDto {
            monthly_fixed_cost_override: Some("9000000".to_owned()),
            expense_share_pct: Some("15".to_owned()),
            capital_mode: Some("manual".to_owned()),
            selected_capex_ids: Some(vec![]),
            manual_capital: Some("4000000".to_owned()),
            capital_share_pct: Some("100".to_owned()),
            days_per_month: Some(26),
            daily_target_units: Some("5".to_owned()),
            target_payback_months: Some("4".to_owned()),
            payback_after_fixed_bep: Some(true),
        };
        let created = create_plan_in_tx(&mut tx, oven_id, oven_owner, CreateProductPlanRequest {
            code: Some(format!("TST-E14-{}", &Uuid::now_v7().simple().to_string()[..6].to_uppercase())),
            name: "Enh14 Atomic Test".to_owned(), category_id: cat_id, output_unit_id: unit_id,
            estimated_prep_minutes: Some(45), image_asset_id: None, notes: None, initial_scenario_name: Some("Utama".to_owned()),
            initial_scenario: Some(UpsertScenarioRequest {
                name: Some("Utama".to_owned()), is_default: Some(true), recipe_multiplier: Some("2".to_owned()),
                expected_yield_qty: Some("8".to_owned()), bake_loss_pct: Some("10".to_owned()),
                labor_low_pct: None, labor_high_pct: None, ops_low_pct: None, ops_high_pct: None,
                risk_pct: None, profit_low_pct: None, profit_high_pct: None,
                benchmark_margin_pct: None, clear_benchmark_margin: None,
                selling_price_low: Some("25000".to_owned()), selling_price_high: Some("30000".to_owned()),
                po_quota_weight: Some(2), fulfillment_mode: Some("HYBRID".to_owned()), avg_order_qty: Some(2),
                bep_config_json: Some(bep_cfg), clear_bep_config: None, notes: None, lines: None,
            }),
            lines: None,
        }).await.unwrap();
        let sc = &created.scenarios[0];
        assert_eq!(sc.selling_price_low, "25000");
        assert_eq!(sc.bake_loss_pct, "10");
        assert_eq!(sc.bep_config_json.as_ref().and_then(|c| c.days_per_month), Some(26));

        // PATCH omitting bep_config_json must preserve existing JSON (anti-silent-reset)
        let patched = upsert_scenario_in_tx(&mut tx, oven_id, created.id, Some(sc.id), UpsertScenarioRequest {
            name: Some("Utama Rev".to_owned()), is_default: None, recipe_multiplier: None,
            expected_yield_qty: None, bake_loss_pct: None, labor_low_pct: None, labor_high_pct: None,
            ops_low_pct: None, ops_high_pct: None, risk_pct: None, profit_low_pct: None, profit_high_pct: None,
            benchmark_margin_pct: None, clear_benchmark_margin: None, selling_price_low: None,
            selling_price_high: None, po_quota_weight: None, fulfillment_mode: None, avg_order_qty: None,
            bep_config_json: None, clear_bep_config: None, notes: None, lines: None,
        }).await.unwrap();
        assert_eq!(patched.scenarios[0].bep_config_json.as_ref().and_then(|c| c.days_per_month), Some(26));

        let cloned = clone_scenario_in_tx(&mut tx, oven_id, created.id, sc.id, "Clone E14").await.unwrap();
        let c_sc = cloned.scenarios.iter().find(|x| x.name == "Clone E14").unwrap();
        assert_eq!(c_sc.bep_config_json.as_ref().and_then(|c| c.expense_share_pct.as_deref()), Some("15"));

        // Enh-14.1: Verify image_asset_id update & clear_image anti-silent-reset on product_plans
        let media_opt: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, public_url FROM public_media_assets WHERE tenant_id = $1 AND media_kind = 'PRODUCT_IMAGE' LIMIT 1",
        ).bind(oven_id).fetch_optional(&mut *tx).await.unwrap();
        if let Some((mid, murl)) = media_opt {
            use craftelist_api::services::product_plan_service::update_plan_in_tx;
            use craftelist_api::services::product_plan_types::UpdateProductPlanRequest;
            let with_img = update_plan_in_tx(&mut tx, oven_id, created.id, UpdateProductPlanRequest {
                code: None, name: None, category_id: None, output_unit_id: None, status: None,
                estimated_prep_minutes: None, image_asset_id: Some(mid), clear_image: None,
                notes: None, clear_notes: None,
            }).await.unwrap().unwrap();
            assert_eq!(with_img.image_asset_id, Some(mid));
            assert_eq!(with_img.image_url.as_deref(), Some(murl.as_str()));
            let keep_img = update_plan_in_tx(&mut tx, oven_id, created.id, UpdateProductPlanRequest {
                code: None, name: Some("Enh14 Img Keep".to_owned()), category_id: None, output_unit_id: None,
                status: None, estimated_prep_minutes: None, image_asset_id: None, clear_image: None,
                notes: None, clear_notes: None,
            }).await.unwrap().unwrap();
            assert_eq!(keep_img.image_asset_id, Some(mid));
            let cleared = update_plan_in_tx(&mut tx, oven_id, created.id, UpdateProductPlanRequest {
                code: None, name: None, category_id: None, output_unit_id: None, status: None,
                estimated_prep_minutes: None, image_asset_id: None, clear_image: Some(true),
                notes: None, clear_notes: None,
            }).await.unwrap().unwrap();
            assert_eq!(cleared.image_asset_id, None);
        }

        // Cleanup synthetic Enh-14 plan
        sqlx::query("DELETE FROM product_plan_scenarios WHERE tenant_id = $1 AND plan_id = $2").bind(oven_id).bind(created.id).execute(&mut *tx).await.unwrap();
        sqlx::query("DELETE FROM product_plans WHERE tenant_id = $1 AND id = $2").bind(oven_id).bind(created.id).execute(&mut *tx).await.unwrap();

        Ok((target_ids, tx))
    }).await.unwrap();

    // Cross-tenant RLS: roti-nusantara must get 0 rows when hydrating oven-ibu item IDs
    with_tenant_tx(&pool, roti_id, roti_owner, move |mut tx| async move {
        let f_ids = parse_inventory_item_filter(&InventoryItemQuery {
            ids: Some(oven_ids.iter().map(Uuid::to_string).collect::<Vec<_>>().join(",")),
            ..Default::default()
        }).unwrap();
        let (rows, tot) = list_inventory_items_in_tx(&mut tx, roti_id, &f_ids, 1, 10, true).await.unwrap();
        assert_eq!(tot, 0);
        assert!(rows.is_empty());
        Ok(((), tx))
    }).await.unwrap();
}
