//! Product Studio CRUD service (`product_plans`) and `from-recipe` clone bridge (`PRD-F-05`).

use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::catalog_service::{
    ensure_category_owned, ensure_media_asset_owned, ensure_unit_owned,
};
use crate::services::master_validation::validate_opt_text_len;
use crate::services::product_plan_bep_service::BepScenarioConfigDto;
use crate::services::product_plan_scenario_service::{
    fetch_scenario_lines, sync_scenario_lines, upsert_scenario_in_tx,
};
use crate::services::product_plan_types::{
    CreateProductPlanRequest, ProductPlanDetailDto, ProductPlanScenarioDto, ProductPlanSummaryDto,
    UpdateProductPlanRequest,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};

const VALID_STATUSES: &[&str] = &["DRAFT", "READY_FOR_LAUNCH", "LAUNCHED", "ARCHIVED"];

pub async fn list_plans_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    status: Option<&str>,
    page: u32,
    per_page: u32,
) -> AppResult<(Vec<ProductPlanSummaryDto>, i64)> {
    let st_filter = status.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let off = i64::from((page - 1) * per_page);
    let tot: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_plans WHERE tenant_id = $1 AND deleted_at IS NULL \
         AND ($2::text IS NULL OR status::text = $2)",
    )
    .bind(tenant_id).bind(st_filter.as_deref()).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid, code: Option<String>, name: String, category_id: Uuid, category_name: String,
        output_unit_id: Uuid, output_unit_code: String, status: String, estimated_prep_minutes: i32,
        image_asset_id: Option<Uuid>, image_url: Option<String>,
        scenario_count: i64, launched_product_id: Option<Uuid>, launched_variant_id: Option<Uuid>,
        launched_recipe_id: Option<Uuid>, launched_scenario_id: Option<Uuid>,
        updated_at: chrono::DateTime<chrono::Utc>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT pp.id, pp.code, pp.name, pp.category_id, c.name AS category_name, pp.output_unit_id, \
                u.code AS output_unit_code, pp.status::text AS status, pp.estimated_prep_minutes, \
                pp.image_asset_id, pma.public_url AS image_url, \
                (SELECT COUNT(*) FROM product_plan_scenarios s WHERE s.tenant_id = pp.tenant_id AND s.plan_id = pp.id AND s.deleted_at IS NULL) AS scenario_count, \
                pp.launched_product_id, pp.launched_variant_id, pp.launched_recipe_id, pp.launched_scenario_id, pp.updated_at \
         FROM product_plans pp \
         JOIN categories c ON c.id = pp.category_id AND c.tenant_id = pp.tenant_id \
         JOIN units u ON u.id = pp.output_unit_id AND u.tenant_id = pp.tenant_id \
         LEFT JOIN public_media_assets pma ON pma.id = pp.image_asset_id AND pma.tenant_id = pp.tenant_id \
         WHERE pp.tenant_id = $1 AND pp.deleted_at IS NULL AND ($2::text IS NULL OR pp.status::text = $2) \
         ORDER BY pp.updated_at DESC LIMIT $3 OFFSET $4",
    )
    .bind(tenant_id).bind(st_filter.as_deref()).bind(i64::from(per_page)).bind(off)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok((rows.into_iter().map(|r| ProductPlanSummaryDto {
        id: r.id, code: r.code, name: r.name, category_id: r.category_id, category_name: r.category_name,
        output_unit_id: r.output_unit_id, output_unit_code: r.output_unit_code, status: r.status,
        estimated_prep_minutes: r.estimated_prep_minutes, image_asset_id: r.image_asset_id,
        image_url: r.image_url, scenario_count: r.scenario_count,
        launched_product_id: r.launched_product_id, launched_variant_id: r.launched_variant_id,
        launched_recipe_id: r.launched_recipe_id, launched_scenario_id: r.launched_scenario_id,
        updated_at: r.updated_at,
    }).collect(), tot.0))
}

pub async fn get_plan_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    plan_id: Uuid,
) -> AppResult<Option<ProductPlanDetailDto>> {
    #[derive(sqlx::FromRow)]
    struct Hdr {
        id: Uuid, code: Option<String>, name: String, category_id: Uuid, category_name: String,
        output_unit_id: Uuid, output_unit_code: String, status: String, estimated_prep_minutes: i32,
        image_asset_id: Option<Uuid>, image_url: Option<String>,
        notes: Option<String>, launched_product_id: Option<Uuid>, launched_variant_id: Option<Uuid>,
        launched_recipe_id: Option<Uuid>, launched_scenario_id: Option<Uuid>,
        created_at: chrono::DateTime<chrono::Utc>, updated_at: chrono::DateTime<chrono::Utc>,
    }
    let hdr: Option<Hdr> = sqlx::query_as(
        "SELECT pp.id, pp.code, pp.name, pp.category_id, c.name AS category_name, pp.output_unit_id, \
                u.code AS output_unit_code, pp.status::text AS status, pp.estimated_prep_minutes, \
                pp.image_asset_id, pma.public_url AS image_url, pp.notes, \
                pp.launched_product_id, pp.launched_variant_id, pp.launched_recipe_id, pp.launched_scenario_id, \
                pp.created_at, pp.updated_at \
         FROM product_plans pp \
         JOIN categories c ON c.id = pp.category_id AND c.tenant_id = pp.tenant_id \
         JOIN units u ON u.id = pp.output_unit_id AND u.tenant_id = pp.tenant_id \
         LEFT JOIN public_media_assets pma ON pma.id = pp.image_asset_id AND pma.tenant_id = pp.tenant_id \
         WHERE pp.id = $1 AND pp.tenant_id = $2 AND pp.deleted_at IS NULL",
    )
    .bind(plan_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some(h) = hdr else { return Ok(None); };

    #[derive(sqlx::FromRow)]
    struct Scen {
        id: Uuid, plan_id: Uuid, name: String, is_default: bool, recipe_multiplier: Decimal,
        expected_yield_qty: Decimal, bake_loss_pct: Decimal, labor_low_pct: Decimal, labor_high_pct: Decimal,
        ops_low_pct: Decimal, ops_high_pct: Decimal, risk_pct: Decimal, profit_low_pct: Decimal,
        profit_high_pct: Decimal, benchmark_margin_pct: Option<Decimal>, selling_price_low: Decimal,
        selling_price_high: Decimal, po_quota_weight: i32, fulfillment_mode: String, avg_order_qty: i32,
        bep_config_json: Option<serde_json::Value>, notes: Option<String>,
    }
    let scens: Vec<Scen> = sqlx::query_as(
        "SELECT id, plan_id, name, is_default, recipe_multiplier, expected_yield_qty, bake_loss_pct, \
                labor_low_pct, labor_high_pct, ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, \
                profit_high_pct, benchmark_margin_pct, selling_price_low, selling_price_high, \
                po_quota_weight, fulfillment_mode::text AS fulfillment_mode, avg_order_qty, bep_config_json, notes \
         FROM product_plan_scenarios WHERE tenant_id = $1 AND plan_id = $2 AND deleted_at IS NULL \
         ORDER BY is_default DESC, created_at ASC",
    )
    .bind(tenant_id).bind(plan_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    let mut scen_dtos = Vec::with_capacity(scens.len());
    for s in scens {
        let lines = fetch_scenario_lines(tx, tenant_id, s.id).await?;
        let bep_cfg = s
            .bep_config_json
            .and_then(|v| serde_json::from_value::<BepScenarioConfigDto>(v).ok());
        scen_dtos.push(ProductPlanScenarioDto {
            id: s.id, plan_id: s.plan_id, name: s.name, is_default: s.is_default,
            recipe_multiplier: s.recipe_multiplier.normalize().to_string(),
            expected_yield_qty: s.expected_yield_qty.normalize().to_string(),
            bake_loss_pct: s.bake_loss_pct.normalize().to_string(),
            labor_low_pct: s.labor_low_pct.normalize().to_string(),
            labor_high_pct: s.labor_high_pct.normalize().to_string(),
            ops_low_pct: s.ops_low_pct.normalize().to_string(),
            ops_high_pct: s.ops_high_pct.normalize().to_string(),
            risk_pct: s.risk_pct.normalize().to_string(),
            profit_low_pct: s.profit_low_pct.normalize().to_string(),
            profit_high_pct: s.profit_high_pct.normalize().to_string(),
            benchmark_margin_pct: s.benchmark_margin_pct.map(|v| v.normalize().to_string()),
            selling_price_low: s.selling_price_low.normalize().to_string(),
            selling_price_high: s.selling_price_high.normalize().to_string(),
            po_quota_weight: s.po_quota_weight, fulfillment_mode: s.fulfillment_mode,
            avg_order_qty: s.avg_order_qty, bep_config_json: bep_cfg, notes: s.notes, lines,
        });
    }
    Ok(Some(ProductPlanDetailDto {
        id: h.id, code: h.code, name: h.name, category_id: h.category_id, category_name: h.category_name,
        output_unit_id: h.output_unit_id, output_unit_code: h.output_unit_code, status: h.status,
        estimated_prep_minutes: h.estimated_prep_minutes,
        image_asset_id: h.image_asset_id, image_url: h.image_url, notes: h.notes,
        launched_product_id: h.launched_product_id, launched_variant_id: h.launched_variant_id,
        launched_recipe_id: h.launched_recipe_id, launched_scenario_id: h.launched_scenario_id,
        created_at: h.created_at, updated_at: h.updated_at, scenarios: scen_dtos,
    }))
}

pub async fn create_plan_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: CreateProductPlanRequest,
) -> AppResult<ProductPlanDetailDto> {
    let name = req.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 160 {
        return Err(AppError::validation("name", "Nama rencana wajib 1-160 karakter"));
    }
    let code = validate_opt_text_len("code", req.code, 60)?;
    let notes = validate_opt_text_len("notes", req.notes, 2000)?;
    let prep = req.estimated_prep_minutes.unwrap_or(0);
    if !(0..=10080).contains(&prep) {
        return Err(AppError::validation("estimated_prep_minutes", "Durasi produksi harus 0-10080 menit"));
    }
    ensure_category_owned(tx, tenant_id, req.category_id).await?;
    ensure_unit_owned(tx, tenant_id, req.output_unit_id, "output_unit_id").await?;
    ensure_media_asset_owned(tx, tenant_id, req.image_asset_id).await?;
    let plan_id = Uuid::now_v7();
    let scen_id = Uuid::now_v7();
    let scen_name = req.initial_scenario_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Standar");
    sqlx::query(
        "INSERT INTO product_plans (id, tenant_id, category_id, output_unit_id, code, name, status, estimated_prep_minutes, image_asset_id, notes, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,$6,'DRAFT'::product_plan_status,$7,$8,$9,$10)",
    )
    .bind(plan_id).bind(tenant_id).bind(req.category_id).bind(req.output_unit_id)
    .bind(&code).bind(&name).bind(prep).bind(req.image_asset_id).bind(&notes).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    sqlx::query("INSERT INTO product_plan_scenarios (id, tenant_id, plan_id, name, is_default) VALUES ($1,$2,$3,$4,TRUE)")
        .bind(scen_id).bind(tenant_id).bind(plan_id).bind(scen_name)
        .execute(&mut **tx).await.map_err(map_db_err)?;
    let init_has_lines = req.initial_scenario.as_ref().is_some_and(|s| s.lines.is_some());
    if !init_has_lines {
        if let Some(ref lines) = req.lines {
            sync_scenario_lines(tx, tenant_id, scen_id, lines).await?;
        }
    }
    if let Some(init_scen) = req.initial_scenario {
        return upsert_scenario_in_tx(tx, tenant_id, plan_id, Some(scen_id), init_scen).await;
    }
    get_plan_detail_in_tx(tx, tenant_id, plan_id).await?.ok_or_else(|| AppError::Internal("Gagal memuat rencana".to_owned()))
}

pub async fn update_plan_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    plan_id: Uuid,
    req: UpdateProductPlanRequest,
) -> AppResult<Option<ProductPlanDetailDto>> {
    if let Some(cid) = req.category_id { ensure_category_owned(tx, tenant_id, cid).await?; }
    if let Some(uid) = req.output_unit_id { ensure_unit_owned(tx, tenant_id, uid, "output_unit_id").await?; }
    let clear_img = req.clear_image.unwrap_or(false);
    if !clear_img && req.image_asset_id.is_some() {
        ensure_media_asset_owned(tx, tenant_id, req.image_asset_id).await?;
    }
    let next_status = match req.status.as_deref() {
        Some(s) => {
            let up = s.trim().to_ascii_uppercase();
            if !VALID_STATUSES.contains(&up.as_str()) { return Err(AppError::validation("status", "Status rencana tidak valid")); }
            if up == "LAUNCHED" { return Err(AppError::Conflict("Gunakan endpoint /promote untuk meluncurkan rencana".to_owned())); }
            Some(up)
        }
        None => None,
    };
    if req.estimated_prep_minutes.is_some_and(|m| !(0..=10080).contains(&m)) {
        return Err(AppError::validation("estimated_prep_minutes", "Durasi produksi harus 0-10080 menit"));
    }
    let notes = validate_opt_text_len("notes", req.notes, 2000)?;
    let code = validate_opt_text_len("code", req.code, 60)?;
    let name = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let res = sqlx::query(
        "UPDATE product_plans SET \
           code = COALESCE($3, code), name = COALESCE($4, name), \
           category_id = COALESCE($5, category_id), output_unit_id = COALESCE($6, output_unit_id), \
           status = COALESCE($7::product_plan_status, status), \
           estimated_prep_minutes = COALESCE($8, estimated_prep_minutes), \
           notes = CASE WHEN $9 THEN NULL ELSE COALESCE($10, notes) END, \
           image_asset_id = CASE WHEN $11 THEN NULL ELSE COALESCE($12, image_asset_id) END, \
           updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(plan_id).bind(tenant_id).bind(&code).bind(&name).bind(req.category_id).bind(req.output_unit_id)
    .bind(&next_status).bind(req.estimated_prep_minutes).bind(req.clear_notes.unwrap_or(false)).bind(&notes)
    .bind(clear_img).bind(req.image_asset_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    if res.rows_affected() == 0 { return Ok(None); }
    get_plan_detail_in_tx(tx, tenant_id, plan_id).await
}

pub async fn delete_plan_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, plan_id: Uuid) -> AppResult<bool> {
    let status: Option<(String,)> = sqlx::query_as(
        "SELECT status::text FROM product_plans WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(plan_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((st,)) = status else { return Ok(false); };
    if st == "LAUNCHED" {
        return Err(AppError::Conflict("Rencana yang sudah diluncurkan bersifat historis; ubah status ke ARCHIVED".to_owned()));
    }
    sqlx::query("UPDATE product_plans SET deleted_at = NOW(), updated_at = NOW() WHERE id = $1 AND tenant_id = $2")
        .bind(plan_id).bind(tenant_id).execute(&mut **tx).await.map_err(map_db_err)?;
    Ok(true)
}

/// Clones an active finished-good recipe into a new `DRAFT` Product Studio plan (`422` for `SUB_RECIPE`).
pub async fn create_plan_from_recipe_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    recipe_id: Uuid,
) -> AppResult<ProductPlanDetailDto> {
    #[derive(sqlx::FromRow)]
    struct Rec {
        name: String, output_inventory_item_id: Uuid, item_type: String, category_id: Uuid,
        base_unit_id: Uuid, estimated_prep_minutes: i32, base_recipe_multiplier: Decimal,
        expected_yield_qty: Decimal, bake_loss_pct: Decimal, labor_low_pct: Decimal, labor_high_pct: Decimal,
        ops_low_pct: Decimal, ops_high_pct: Decimal, risk_pct: Decimal, profit_low_pct: Decimal, profit_high_pct: Decimal,
    }
    let rec: Option<Rec> = sqlx::query_as(
        "SELECT r.name, r.output_inventory_item_id, ii.item_type::text AS item_type, ii.category_id, \
                ii.base_unit_id, r.estimated_prep_minutes, r.base_recipe_multiplier, r.expected_yield_qty, \
                r.bake_loss_pct, r.labor_low_pct, r.labor_high_pct, r.ops_low_pct, r.ops_high_pct, \
                r.risk_pct, r.profit_low_pct, r.profit_high_pct \
         FROM recipes r \
         JOIN inventory_items ii ON ii.id = r.output_inventory_item_id AND ii.tenant_id = r.tenant_id \
         WHERE r.id = $1 AND r.tenant_id = $2 AND r.deleted_at IS NULL",
    )
    .bind(recipe_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some(r) = rec else { return Err(AppError::NotFound("Resep tidak ditemukan".to_owned())); };
    if r.item_type == "SUB_RECIPE" {
        return Err(AppError::validation(
            "recipe_id",
            "Resep SUB_RECIPE adalah bahan setengah jadi dan tidak dapat dibuka sebagai rencana produk jual",
        ));
    }
    let _ = parse_pos_dec("expected_yield_qty", &r.expected_yield_qty.to_string())?;
    let variant: Option<(Decimal, i32, String)> = sqlx::query_as(
        "SELECT selling_price, po_quota_weight, product_fulfillment_mode::text \
         FROM product_variants WHERE tenant_id = $1 AND linked_inventory_item_id = $2 AND deleted_at IS NULL \
         ORDER BY created_at ASC LIMIT 1",
    )
    .bind(tenant_id).bind(r.output_inventory_item_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let (sell, weight, mode) = variant.unwrap_or((Decimal::ZERO, 1, "HYBRID".to_owned()));
    let plan_id = Uuid::now_v7();
    let scen_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO product_plans (id, tenant_id, category_id, output_unit_id, name, status, estimated_prep_minutes, notes, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,'DRAFT'::product_plan_status,$6,$7,$8)",
    )
    .bind(plan_id).bind(tenant_id).bind(r.category_id).bind(r.base_unit_id)
    .bind(format!("{} (R&D)", r.name)).bind(r.estimated_prep_minutes)
    .bind(format!("Dikloning dari resep aktif '{}'", r.name)).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    sqlx::query(
        "INSERT INTO product_plan_scenarios \
         (id, tenant_id, plan_id, name, is_default, recipe_multiplier, expected_yield_qty, bake_loss_pct, \
          labor_low_pct, labor_high_pct, ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
          selling_price_low, selling_price_high, po_quota_weight, fulfillment_mode) \
         VALUES ($1,$2,$3,'Baseline Resep',TRUE,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$14,$15,$16::product_fulfillment_mode)",
    )
    .bind(scen_id).bind(tenant_id).bind(plan_id).bind(r.base_recipe_multiplier).bind(r.expected_yield_qty)
    .bind(r.bake_loss_pct).bind(r.labor_low_pct).bind(r.labor_high_pct).bind(r.ops_low_pct).bind(r.ops_high_pct)
    .bind(r.risk_pct).bind(r.profit_low_pct).bind(r.profit_high_pct).bind(sell).bind(weight.max(1)).bind(&mode)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    sqlx::query(
        "INSERT INTO product_plan_lines \
         (id, tenant_id, scenario_id, inventory_item_id, qty_per_base_recipe, scales_with_yield, is_packaging, substitution_group_id, sort_order) \
         SELECT gen_random_uuid(), ri.tenant_id, $1, ri.inventory_item_id, ri.qty_per_base_recipe, ri.scales_with_yield, \
                ri.is_packaging, ri.substitution_group_id, ROW_NUMBER() OVER (ORDER BY ri.created_at ASC)::int \
         FROM recipe_ingredients ri WHERE ri.tenant_id = $2 AND ri.recipe_id = $3 AND ri.deleted_at IS NULL",
    )
    .bind(scen_id).bind(tenant_id).bind(recipe_id).execute(&mut **tx).await.map_err(map_db_err)?;
    get_plan_detail_in_tx(tx, tenant_id, plan_id).await?.ok_or_else(|| AppError::Internal("Gagal memuat rencana dari resep".to_owned()))
}
