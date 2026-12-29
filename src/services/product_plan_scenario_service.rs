//! Scenario CRUD, cloning, and ingredient line sync for Product Studio (`PRD-F-05`).

use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::master_validation::validate_opt_text_len;
use crate::services::product_plan_bep_service::validate_bep_config;
use crate::services::product_plan_service::get_plan_detail_in_tx;
use crate::services::product_plan_types::{
    PlanLineInputDto, ProductPlanDetailDto, ProductPlanLineDto, UpsertScenarioRequest,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec, parse_opt_dec};
use crate::services::substitution_group_service::resolve_dual_sub_group;

const VALID_MODES: &[&str] = &["MADE_TO_STOCK", "MADE_TO_ORDER_PO", "HYBRID"];

fn validate_pct_1000(f: &'static str, v: Decimal) -> AppResult<Decimal> {
    if v < Decimal::ZERO || v > Decimal::from(1000) {
        return Err(AppError::validation(f, "Persentase harus antara 0 dan 1000"));
    }
    Ok(v)
}

fn validate_pct_lt100(f: &'static str, v: Decimal) -> AppResult<Decimal> {
    if v < Decimal::ZERO || v >= Decimal::from(100) {
        return Err(AppError::validation(f, "Persentase harus >= 0 dan < 100"));
    }
    Ok(v)
}

fn validate_mode(raw: &str) -> AppResult<String> {
    let up = raw.trim().to_ascii_uppercase();
    if VALID_MODES.contains(&up.as_str()) {
        Ok(up)
    } else {
        Err(AppError::validation("fulfillment_mode", "Mode pemenuhan tidak valid"))
    }
}

pub async fn sync_scenario_lines(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scenario_id: Uuid,
    lines: &[PlanLineInputDto],
) -> AppResult<()> {
    if lines.len() > 100 {
        return Err(AppError::validation("lines", "Maksimal 100 baris bahan per skenario"));
    }
    sqlx::query(
        "UPDATE product_plan_lines SET deleted_at = NOW(), updated_at = NOW() \
         WHERE tenant_id = $1 AND scenario_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id).bind(scenario_id).execute(&mut **tx).await.map_err(map_db_err)?;

    for (idx, ln) in lines.iter().enumerate() {
        let item_type: Option<(String,)> = sqlx::query_as(
            "SELECT item_type::text FROM inventory_items WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(ln.inventory_item_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        let Some((it,)) = item_type else {
            return Err(AppError::validation("inventory_item_id", "Bahan tidak ditemukan pada tenant ini"));
        };
        if it == "FINISHED_GOOD" {
            return Err(AppError::validation("inventory_item_id", "Produk jadi tidak boleh menjadi bahan rencana resep"));
        }
        if it == "SUB_RECIPE" && ln.selected_supplier_price_id.is_some() {
            return Err(AppError::validation("selected_supplier_price_id", "Baris SUB_RECIPE diekspansi otomatis dan tidak boleh memilih harga supplier"));
        }
        let disable_sub = ln.disable_substitution.unwrap_or(false);
        if disable_sub && ln.substitution_group_id.is_some() {
            return Err(AppError::validation(
                "disable_substitution",
                "Tidak dapat mengunci 'Tanpa Substitusi' sekaligus memilih grup substitusi",
            ));
        }
        if let Some(sg_id) = ln.substitution_group_id {
            let _ = resolve_dual_sub_group(tx, tenant_id, Some(sg_id), None).await?;
        }
        let qty = parse_non_neg_dec("qty_per_base_recipe", &ln.qty_per_base_recipe)?;
        let ov_cost = parse_opt_dec("override_unit_cost", ln.override_unit_cost.as_deref())?;
        if ov_cost.is_some_and(|c| c < Decimal::ZERO) {
            return Err(AppError::validation("override_unit_cost", "Harga override tidak boleh negatif"));
        }
        let notes = validate_opt_text_len("notes", ln.notes.clone(), 400)?;
        let is_pkg = ln.is_packaging.unwrap_or(it == "PACKAGING");
        sqlx::query(
            "INSERT INTO product_plan_lines \
             (id, tenant_id, scenario_id, inventory_item_id, qty_per_base_recipe, scales_with_yield, \
              is_packaging, substitution_group_id, disable_substitution, selected_supplier_price_id, \
              override_unit_cost, sort_order, notes) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(scenario_id).bind(ln.inventory_item_id)
        .bind(qty).bind(ln.scales_with_yield.unwrap_or(true)).bind(is_pkg)
        .bind(ln.substitution_group_id).bind(disable_sub).bind(ln.selected_supplier_price_id).bind(ov_cost)
        .bind(ln.sort_order.unwrap_or(idx as i32)).bind(&notes)
        .execute(&mut **tx).await.map_err(map_db_err)?;
    }
    Ok(())
}

pub async fn fetch_scenario_lines(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scenario_id: Uuid,
) -> AppResult<Vec<ProductPlanLineDto>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid, inventory_item_id: Uuid, sku_code: String, item_name: String, item_type: String,
        base_unit_code: String, reference_unit_cost: Decimal, grams_per_base_unit: Option<Decimal>,
        qty_per_base_recipe: Decimal, scales_with_yield: bool, is_packaging: bool,
        substitution_group_id: Option<Uuid>, substitution_group_code: Option<String>,
        substitution_group_name: Option<String>, disable_substitution: bool,
        selected_supplier_price_id: Option<Uuid>, override_unit_cost: Option<Decimal>,
        sort_order: i32, notes: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT ppl.id, ppl.inventory_item_id, ii.sku_code, ii.name AS item_name, \
                ii.item_type::text AS item_type, bu.code AS base_unit_code, ii.reference_unit_cost, \
                ii.grams_per_base_unit, ppl.qty_per_base_recipe, ppl.scales_with_yield, \
                ppl.is_packaging, ppl.substitution_group_id, sg.code AS substitution_group_code, \
                sg.name AS substitution_group_name, ppl.disable_substitution, \
                ppl.selected_supplier_price_id, ppl.override_unit_cost, ppl.sort_order, ppl.notes \
         FROM product_plan_lines ppl \
         JOIN inventory_items ii ON ii.id = ppl.inventory_item_id AND ii.tenant_id = ppl.tenant_id \
         JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
         LEFT JOIN substitution_groups sg ON sg.id = ppl.substitution_group_id AND sg.tenant_id = ppl.tenant_id AND sg.deleted_at IS NULL \
         WHERE ppl.tenant_id = $1 AND ppl.scenario_id = $2 AND ppl.deleted_at IS NULL \
         ORDER BY ppl.sort_order ASC, ii.sku_code ASC",
    )
    .bind(tenant_id).bind(scenario_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok(rows.into_iter().map(|r| ProductPlanLineDto {
        id: r.id, inventory_item_id: r.inventory_item_id, sku_code: r.sku_code, item_name: r.item_name,
        item_type: r.item_type, base_unit_code: r.base_unit_code,
        reference_unit_cost: r.reference_unit_cost.normalize().to_string(),
        grams_per_base_unit: r.grams_per_base_unit.map(|v| v.normalize().to_string()),
        qty_per_base_recipe: r.qty_per_base_recipe.normalize().to_string(),
        scales_with_yield: r.scales_with_yield, is_packaging: r.is_packaging,
        substitution_group_id: r.substitution_group_id, substitution_group_code: r.substitution_group_code,
        substitution_group_name: r.substitution_group_name, disable_substitution: r.disable_substitution,
        selected_supplier_price_id: r.selected_supplier_price_id,
        override_unit_cost: r.override_unit_cost.map(|v| v.normalize().to_string()),
        sort_order: r.sort_order, notes: r.notes,
    }).collect())
}

pub async fn upsert_scenario_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    plan_id: Uuid,
    scenario_id: Option<Uuid>,
    req: UpsertScenarioRequest,
) -> AppResult<ProductPlanDetailDto> {
    let sid = scenario_id.unwrap_or_else(Uuid::now_v7);
    if scenario_id.is_none() {
        let name = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Skenario Baru");
        if req.is_default.unwrap_or(false) {
            sqlx::query("UPDATE product_plan_scenarios SET is_default = FALSE WHERE tenant_id = $1 AND plan_id = $2 AND deleted_at IS NULL")
                .bind(tenant_id).bind(plan_id).execute(&mut **tx).await.map_err(map_db_err)?;
        }
        sqlx::query("INSERT INTO product_plan_scenarios (id, tenant_id, plan_id, name, is_default) VALUES ($1,$2,$3,$4,$5)")
            .bind(sid).bind(tenant_id).bind(plan_id).bind(name).bind(req.is_default.unwrap_or(false))
            .execute(&mut **tx).await.map_err(map_db_err)?;
    }
    type ScenNums = (
        Decimal, Decimal, Decimal, Decimal, Decimal, Decimal,
        Decimal, Decimal, Decimal, Decimal, Decimal, Decimal,
    );
    let cur: Option<ScenNums> =
        sqlx::query_as(
            "SELECT recipe_multiplier, expected_yield_qty, bake_loss_pct, labor_low_pct, labor_high_pct, \
                    ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, selling_price_low, selling_price_high \
             FROM product_plan_scenarios WHERE id = $1 AND plan_id = $2 AND tenant_id = $3 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(sid).bind(plan_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some(c) = cur else { return Err(AppError::NotFound("Skenario tidak ditemukan".to_owned())); };
    let mult = parse_opt_dec("recipe_multiplier", req.recipe_multiplier.as_deref())?.unwrap_or(c.0);
    if mult <= Decimal::ZERO { return Err(AppError::validation("recipe_multiplier", "Multiplier harus > 0")); }
    let yld = parse_opt_dec("expected_yield_qty", req.expected_yield_qty.as_deref())?.unwrap_or(c.1);
    if yld <= Decimal::ZERO { return Err(AppError::validation("expected_yield_qty", "Yield harus > 0")); }
    let loss = validate_pct_lt100("bake_loss_pct", parse_opt_dec("bake_loss_pct", req.bake_loss_pct.as_deref())?.unwrap_or(c.2))?;
    let l_lo = validate_pct_1000("labor_low_pct", parse_opt_dec("labor_low_pct", req.labor_low_pct.as_deref())?.unwrap_or(c.3))?;
    let l_hi = validate_pct_1000("labor_high_pct", parse_opt_dec("labor_high_pct", req.labor_high_pct.as_deref())?.unwrap_or(c.4))?;
    let o_lo = validate_pct_1000("ops_low_pct", parse_opt_dec("ops_low_pct", req.ops_low_pct.as_deref())?.unwrap_or(c.5))?;
    let o_hi = validate_pct_1000("ops_high_pct", parse_opt_dec("ops_high_pct", req.ops_high_pct.as_deref())?.unwrap_or(c.6))?;
    let risk = validate_pct_1000("risk_pct", parse_opt_dec("risk_pct", req.risk_pct.as_deref())?.unwrap_or(c.7))?;
    let p_lo = validate_pct_1000("profit_low_pct", parse_opt_dec("profit_low_pct", req.profit_low_pct.as_deref())?.unwrap_or(c.8))?;
    let p_hi = validate_pct_1000("profit_high_pct", parse_opt_dec("profit_high_pct", req.profit_high_pct.as_deref())?.unwrap_or(c.9))?;
    let s_lo = parse_opt_dec("selling_price_low", req.selling_price_low.as_deref())?.unwrap_or(c.10);
    let s_hi = parse_opt_dec("selling_price_high", req.selling_price_high.as_deref())?.unwrap_or(c.11);
    if l_hi < l_lo || o_hi < o_lo || p_hi < p_lo || s_hi < s_lo || s_lo < Decimal::ZERO {
        return Err(AppError::validation("range", "Batas atas tidak boleh lebih kecil dari batas bawah atau bernilai negatif"));
    }
    let bm = match parse_opt_dec("benchmark_margin_pct", req.benchmark_margin_pct.as_deref())? {
        Some(v) => Some(validate_pct_lt100("benchmark_margin_pct", v)?),
        None => None,
    };
    let mode = match req.fulfillment_mode.as_deref() { Some(m) => Some(validate_mode(m)?), None => None };
    if req.is_default == Some(true) {
        sqlx::query("UPDATE product_plan_scenarios SET is_default = FALSE WHERE tenant_id = $1 AND plan_id = $2 AND id <> $3 AND deleted_at IS NULL")
            .bind(tenant_id).bind(plan_id).bind(sid).execute(&mut **tx).await.map_err(map_db_err)?;
    }
    let bep_json = match req.bep_config_json.as_ref() {
        Some(cfg) => Some(validate_bep_config(cfg)?),
        None => None,
    };
    let name = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let notes = validate_opt_text_len("notes", req.notes, 1000)?;
    sqlx::query(
        "UPDATE product_plan_scenarios SET \
           name = COALESCE($4, name), is_default = COALESCE($5, is_default), \
           recipe_multiplier = $6, expected_yield_qty = $7, bake_loss_pct = $8, \
           labor_low_pct = $9, labor_high_pct = $10, ops_low_pct = $11, ops_high_pct = $12, \
           risk_pct = $13, profit_low_pct = $14, profit_high_pct = $15, \
           benchmark_margin_pct = CASE WHEN $16 THEN NULL ELSE COALESCE($17, benchmark_margin_pct) END, \
           selling_price_low = $18, selling_price_high = $19, \
           po_quota_weight = COALESCE($20, po_quota_weight), \
           fulfillment_mode = COALESCE($21::product_fulfillment_mode, fulfillment_mode), \
           avg_order_qty = COALESCE($22, avg_order_qty), \
           bep_config_json = CASE WHEN $23 THEN NULL ELSE COALESCE($24, bep_config_json) END, \
           notes = COALESCE($25, notes), updated_at = NOW() \
         WHERE id = $1 AND plan_id = $2 AND tenant_id = $3 AND deleted_at IS NULL",
    )
    .bind(sid).bind(plan_id).bind(tenant_id).bind(&name).bind(req.is_default)
    .bind(mult).bind(yld).bind(loss).bind(l_lo).bind(l_hi).bind(o_lo).bind(o_hi)
    .bind(risk).bind(p_lo).bind(p_hi).bind(req.clear_benchmark_margin.unwrap_or(false)).bind(bm)
    .bind(s_lo).bind(s_hi).bind(req.po_quota_weight.map(|v| v.max(1)))
    .bind(&mode).bind(req.avg_order_qty.map(|v| v.max(1)))
    .bind(req.clear_bep_config.unwrap_or(false)).bind(&bep_json).bind(&notes)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    if let Some(ref lines) = req.lines {
        sync_scenario_lines(tx, tenant_id, sid, lines).await?;
    }
    get_plan_detail_in_tx(tx, tenant_id, plan_id).await?.ok_or_else(|| AppError::NotFound("Rencana tidak ditemukan".to_owned()))
}

pub async fn delete_scenario_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    plan_id: Uuid,
    scenario_id: Uuid,
) -> AppResult<ProductPlanDetailDto> {
    let cnt: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_plan_scenarios WHERE tenant_id = $1 AND plan_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id).bind(plan_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    if cnt.0 <= 1 {
        return Err(AppError::Conflict("Minimal satu skenario harus tersisa pada rencana produk".to_owned()));
    }
    let was_def: Option<(bool,)> = sqlx::query_as(
        "SELECT is_default FROM product_plan_scenarios WHERE id = $1 AND plan_id = $2 AND tenant_id = $3 AND deleted_at IS NULL",
    )
    .bind(scenario_id).bind(plan_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if was_def.is_none() { return Err(AppError::NotFound("Skenario tidak ditemukan".to_owned())); }
    sqlx::query("UPDATE product_plan_scenarios SET deleted_at = NOW(), is_default = FALSE WHERE id = $1 AND tenant_id = $2")
        .bind(scenario_id).bind(tenant_id).execute(&mut **tx).await.map_err(map_db_err)?;
    if was_def.is_some_and(|w| w.0) {
        sqlx::query(
            "UPDATE product_plan_scenarios SET is_default = TRUE WHERE id = (\
               SELECT id FROM product_plan_scenarios WHERE tenant_id = $1 AND plan_id = $2 AND deleted_at IS NULL \
               ORDER BY created_at ASC LIMIT 1)",
        )
        .bind(tenant_id).bind(plan_id).execute(&mut **tx).await.map_err(map_db_err)?;
    }
    get_plan_detail_in_tx(tx, tenant_id, plan_id).await?.ok_or_else(|| AppError::NotFound("Rencana tidak ditemukan".to_owned()))
}

pub async fn clone_scenario_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    plan_id: Uuid,
    scenario_id: Uuid,
    new_name: &str,
) -> AppResult<ProductPlanDetailDto> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 {
        return Err(AppError::validation("new_name", "Nama skenario baru wajib 1-80 karakter"));
    }
    let new_id = Uuid::now_v7();
    let ins = sqlx::query(
        "INSERT INTO product_plan_scenarios \
         (id, tenant_id, plan_id, name, is_default, recipe_multiplier, expected_yield_qty, bake_loss_pct, \
          labor_low_pct, labor_high_pct, ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
          benchmark_margin_pct, selling_price_low, selling_price_high, po_quota_weight, fulfillment_mode, avg_order_qty, bep_config_json, notes) \
         SELECT $1, tenant_id, plan_id, $2, FALSE, recipe_multiplier, expected_yield_qty, bake_loss_pct, \
                labor_low_pct, labor_high_pct, ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
                benchmark_margin_pct, selling_price_low, selling_price_high, po_quota_weight, fulfillment_mode, avg_order_qty, bep_config_json, notes \
         FROM product_plan_scenarios WHERE id = $3 AND plan_id = $4 AND tenant_id = $5 AND deleted_at IS NULL",
    )
    .bind(new_id).bind(trimmed).bind(scenario_id).bind(plan_id).bind(tenant_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    if ins.rows_affected() == 0 { return Err(AppError::NotFound("Skenario sumber tidak ditemukan".to_owned())); }
    sqlx::query(
        "INSERT INTO product_plan_lines \
         (id, tenant_id, scenario_id, inventory_item_id, qty_per_base_recipe, scales_with_yield, \
          is_packaging, substitution_group_id, disable_substitution, selected_supplier_price_id, \
          override_unit_cost, sort_order, notes) \
         SELECT gen_random_uuid(), tenant_id, $1, inventory_item_id, qty_per_base_recipe, scales_with_yield, \
                is_packaging, substitution_group_id, disable_substitution, selected_supplier_price_id, \
                override_unit_cost, sort_order, notes \
         FROM product_plan_lines WHERE tenant_id = $2 AND scenario_id = $3 AND deleted_at IS NULL",
    )
    .bind(new_id).bind(tenant_id).bind(scenario_id).execute(&mut **tx).await.map_err(map_db_err)?;
    get_plan_detail_in_tx(tx, tenant_id, plan_id).await?.ok_or_else(|| AppError::NotFound("Rencana tidak ditemukan".to_owned()))
}
