//! Atomic 1-transaction promotion from R&D `product_plans` scenario into live
//! `inventory_items` (`FINISHED_GOOD`), `products` (`NEW_PRODUCT` or `ADD_VARIANT`),
//! `product_variants`, `recipes`, and `recipe_ingredients` (`PRD-F-05`, `OWNER`-only).

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::catalog_service::{ensure_media_asset_owned, insert_catalog_audit};
use crate::services::import_parser::slugify_ascii;
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};

#[derive(Debug, Deserialize, ToSchema)]
pub struct PromotePlanRequest {
    pub scenario_id: Uuid,
    /// `NEW_PRODUCT` or `ADD_VARIANT`
    pub mode: String,
    pub target_product_id: Option<Uuid>,
    pub product_name: Option<String>,
    pub product_slug: Option<String>,
    pub description_html: Option<String>,
    pub variant_name: String,
    pub sku_code: String,
    pub chosen_selling_price: String,
    pub image_asset_id: Option<Uuid>,
    pub is_published_storefront: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PromotePlanResponseDto {
    pub plan_id: Uuid,
    pub scenario_id: Uuid,
    pub launched_product_id: Uuid,
    pub launched_variant_id: Uuid,
    pub launched_inventory_item_id: Uuid,
    pub launched_recipe_id: Uuid,
    pub status: String,
}

pub async fn promote_plan_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    plan_id: Uuid,
    req: PromotePlanRequest,
) -> AppResult<PromotePlanResponseDto> {
    let plan: Option<(String, String, Uuid, Uuid, i32, Option<Uuid>)> = sqlx::query_as(
        "SELECT status::text, name, category_id, output_unit_id, estimated_prep_minutes, image_asset_id \
         FROM product_plans WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(plan_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((status, plan_name, category_id, output_unit_id, est_prep, plan_image_id)) = plan else {
        return Err(AppError::NotFound("Rencana produk tidak ditemukan".to_owned()));
    };
    if status == "LAUNCHED" {
        return Err(AppError::Conflict("Rencana produk ini sudah pernah diluncurkan ke katalog aktif".to_owned()));
    }
    if status == "ARCHIVED" {
        return Err(AppError::Conflict("Rencana produk berstatus ARCHIVED tidak dapat diluncurkan".to_owned()));
    }

    let mode = req.mode.trim().to_ascii_uppercase();
    if mode != "NEW_PRODUCT" && mode != "ADD_VARIANT" {
        return Err(AppError::validation("mode", "Mode peluncuran wajib NEW_PRODUCT atau ADD_VARIANT"));
    }
    let sku = req.sku_code.trim().to_ascii_uppercase();
    let variant_name = req.variant_name.trim().to_owned();
    if sku.is_empty() || variant_name.is_empty() {
        return Err(AppError::validation("sku_code", "SKU dan nama varian wajib diisi"));
    }
    let selling_price = parse_pos_dec("chosen_selling_price", &req.chosen_selling_price)?;
    let effective_image_id = req.image_asset_id.or(plan_image_id);
    ensure_media_asset_owned(tx, tenant_id, effective_image_id).await?;

    let sku_exists_inv: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM inventory_items WHERE tenant_id = $1 AND UPPER(sku_code) = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id).bind(&sku).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let sku_exists_var: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM product_variants WHERE tenant_id = $1 AND UPPER(sku_code) = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id).bind(&sku).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if sku_exists_inv.is_some() || sku_exists_var.is_some() {
        return Err(AppError::Conflict(format!("SKU '{sku}' sudah digunakan pada katalog aktif")));
    }

    #[derive(sqlx::FromRow)]
    struct Scen {
        recipe_multiplier: Decimal, expected_yield_qty: Decimal, bake_loss_pct: Decimal,
        labor_low_pct: Decimal, labor_high_pct: Decimal, ops_low_pct: Decimal, ops_high_pct: Decimal,
        risk_pct: Decimal, profit_low_pct: Decimal, profit_high_pct: Decimal,
        po_quota_weight: i32, fulfillment_mode: String,
    }
    let scen: Option<Scen> = sqlx::query_as(
        "SELECT recipe_multiplier, expected_yield_qty, bake_loss_pct, labor_low_pct, labor_high_pct, \
                ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, po_quota_weight, \
                fulfillment_mode::text AS fulfillment_mode \
         FROM product_plan_scenarios WHERE id = $1 AND plan_id = $2 AND tenant_id = $3 AND deleted_at IS NULL",
    )
    .bind(req.scenario_id).bind(plan_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some(sc) = scen else {
        return Err(AppError::NotFound("Skenario tidak ditemukan pada rencana ini".to_owned()));
    };

    type PlanLinePromoteRow = (Uuid, Decimal, bool, bool, Option<Uuid>, Option<String>);
    let line_rows: Vec<PlanLinePromoteRow> = sqlx::query_as(
        "SELECT ppl.inventory_item_id, ppl.qty_per_base_recipe, ppl.scales_with_yield, \
                ppl.is_packaging, ppl.substitution_group_id, sg.code \
         FROM product_plan_lines ppl \
         JOIN inventory_items ii ON ii.id = ppl.inventory_item_id AND ii.tenant_id = ppl.tenant_id AND ii.deleted_at IS NULL \
         LEFT JOIN substitution_groups sg ON sg.id = ppl.substitution_group_id AND sg.tenant_id = ppl.tenant_id AND sg.deleted_at IS NULL \
         WHERE ppl.tenant_id = $1 AND ppl.scenario_id = $2 AND ppl.deleted_at IS NULL",
    )
    .bind(tenant_id).bind(req.scenario_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    if line_rows.is_empty() {
        return Err(AppError::validation("lines", "Skenario wajib memiliki minimal 1 bahan aktif sebelum diluncurkan"));
    }

    let product_id = if mode == "ADD_VARIANT" {
        let target = req.target_product_id.ok_or_else(|| {
            AppError::validation("target_product_id", "Produk tujuan wajib dipilih untuk mode ADD_VARIANT")
        })?;
        let exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM products WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(target).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if exists.is_none() {
            return Err(AppError::NotFound("Produk tujuan tidak ditemukan".to_owned()));
        }
        target
    } else {
        let pname = req.product_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&plan_name);
        let slug_src = req.product_slug.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(pname);
        let slug = slugify_ascii(slug_src);
        if slug.is_empty() {
            return Err(AppError::validation("product_slug", "Slug produk tidak valid"));
        }
        let slug_dup: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM products WHERE tenant_id = $1 AND slug = $2 AND deleted_at IS NULL",
        )
        .bind(tenant_id).bind(&slug).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if slug_dup.is_some() {
            return Err(AppError::Conflict(format!("Slug produk '{slug}' sudah terdaftar")));
        }
        let clean_html = req.description_html.as_deref().map(|h| ammonia::clean(h.trim()));
        let pid = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO products (id, tenant_id, category_id, name, slug, description, \
             is_preorder_enabled, is_ready_stock_enabled, is_published_storefront, image_asset_id) \
             VALUES ($1,$2,$3,$4,$5,$6,TRUE,TRUE,$7,$8)",
        )
        .bind(pid).bind(tenant_id).bind(category_id).bind(pname).bind(&slug)
        .bind(&clean_html).bind(req.is_published_storefront.unwrap_or(false)).bind(effective_image_id)
        .execute(&mut **tx).await.map_err(map_db_err)?;
        pid
    };

    let inv_id = Uuid::now_v7();
    let var_id = Uuid::now_v7();
    let recipe_id = Uuid::now_v7();
    let fg_name = format!("{plan_name} — {variant_name}");
    sqlx::query(
        "INSERT INTO inventory_items \
         (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, pack_size_base_qty, \
          reference_unit_cost, min_stock_alert, image_asset_id) \
         VALUES ($1,$2,$3,$4,'FINISHED_GOOD'::inventory_item_type,$5,$6,1,0,0,$7)",
    )
    .bind(inv_id).bind(tenant_id).bind(&sku).bind(&fg_name).bind(category_id).bind(output_unit_id).bind(effective_image_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO product_variants \
         (id, tenant_id, product_id, sku_code, name, linked_inventory_item_id, \
          product_fulfillment_mode, po_quota_weight, selling_price, is_active, prep_time_minutes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7::product_fulfillment_mode,$8,$9,TRUE,$10)",
    )
    .bind(var_id).bind(tenant_id).bind(product_id).bind(&sku).bind(&variant_name).bind(inv_id)
    .bind(&sc.fulfillment_mode).bind(sc.po_quota_weight.max(1)).bind(selling_price).bind(est_prep)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO recipes \
         (id, tenant_id, output_inventory_item_id, name, version, is_active, base_recipe_multiplier, \
          expected_yield_qty, bake_loss_pct, labor_low_pct, labor_high_pct, ops_low_pct, ops_high_pct, \
          risk_pct, profit_low_pct, profit_high_pct, estimated_prep_minutes) \
         VALUES ($1,$2,$3,$4,1,TRUE,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)",
    )
    .bind(recipe_id).bind(tenant_id).bind(inv_id).bind(format!("Resep {fg_name}"))
    .bind(sc.recipe_multiplier).bind(sc.expected_yield_qty).bind(sc.bake_loss_pct)
    .bind(sc.labor_low_pct).bind(sc.labor_high_pct).bind(sc.ops_low_pct).bind(sc.ops_high_pct)
    .bind(sc.risk_pct).bind(sc.profit_low_pct).bind(sc.profit_high_pct).bind(est_prep)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    for (item_id, qty, scales, is_pkg, sg_id, sg_code) in line_rows {
        sqlx::query(
            "INSERT INTO recipe_ingredients \
             (id, tenant_id, recipe_id, inventory_item_id, qty_per_base_recipe, scales_with_yield, \
              is_packaging, substitution_group_id, substitution_group) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(recipe_id).bind(item_id).bind(qty)
        .bind(scales).bind(is_pkg).bind(sg_id).bind(&sg_code)
        .execute(&mut **tx).await.map_err(map_db_err)?;
    }

    sqlx::query(
        "UPDATE product_plans SET status = 'LAUNCHED'::product_plan_status, \
           launched_product_id = $3, launched_variant_id = $4, launched_recipe_id = $5, \
           launched_scenario_id = $6, updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(plan_id).bind(tenant_id).bind(product_id).bind(var_id).bind(recipe_id).bind(req.scenario_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    insert_catalog_audit(
        tx, tenant_id, actor_user_id, "PRODUCT_PLAN_PROMOTE", "product_plans", plan_id,
        serde_json::json!({
            "mode": mode, "sku_code": sku, "launched_product_id": product_id,
            "launched_variant_id": var_id, "launched_recipe_id": recipe_id, "scenario_id": req.scenario_id
        }),
    ).await?;

    Ok(PromotePlanResponseDto {
        plan_id, scenario_id: req.scenario_id, launched_product_id: product_id,
        launched_variant_id: var_id, launched_inventory_item_id: inv_id,
        launched_recipe_id: recipe_id, status: "LAUNCHED".to_owned(),
    })
}
