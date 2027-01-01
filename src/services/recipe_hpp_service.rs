use std::collections::HashMap;

use craftelist_core::{
    apply_substitution_ratio, resolve_weight_grams_per_unit, round_scale4, simulate_hpp,
    ComponentKind, CoreError, HppSimulationRequest, OverheadPercentages, RecipeLineInput,
    SubRecipeSpec, SubstitutionRule,
};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::{
    map_db_err, parse_opt_dec, parse_pct, validate_overhead_bounds, ExpandedLineDto,
    HppSimulateInput, HppSimulationDto, IngredientJoinedRow,
};

type RecipeHeaderRow = (
    Uuid,
    String,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    String,
    Decimal,
);

fn kind_from_row(item_type: &str, is_packaging: bool) -> ComponentKind {
    if item_type == "SUB_RECIPE" {
        ComponentKind::SubRecipe
    } else if is_packaging || item_type == "PACKAGING" {
        ComponentKind::Packaging
    } else {
        ComponentKind::RawMaterial
    }
}

fn kind_label(kind: ComponentKind) -> &'static str {
    match kind {
        ComponentKind::RawMaterial => "RAW_MATERIAL",
        ComponentKind::Packaging => "PACKAGING",
        ComponentKind::SubRecipe => "SUB_RECIPE",
    }
}

async fn load_recipe_ingredients(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
) -> AppResult<Vec<IngredientJoinedRow>> {
    sqlx::query_as(
        "SELECT ri.inventory_item_id, ri.qty_per_base_recipe, ri.scales_with_yield, \
                ri.is_packaging, COALESCE(sg.code, ri.substitution_group), ii.sku_code, ii.name, \
                ii.item_type::text, ii.reference_unit_cost, ii.substitution_group, u.code, ii.grams_per_base_unit \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.tenant_id = ri.tenant_id AND ii.deleted_at IS NULL \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
         LEFT JOIN substitution_groups sg ON sg.id = COALESCE(ri.substitution_group_id, ii.substitution_group_id) AND sg.tenant_id = ri.tenant_id AND sg.deleted_at IS NULL \
         WHERE ri.tenant_id = $1 AND ri.recipe_id = $2 AND ri.deleted_at IS NULL \
         ORDER BY ri.created_at ASC, ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)
}

async fn maybe_add_substitution(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    row: &IngredientJoinedRow,
    sub_map: &HashMap<String, Uuid>,
    subs_out: &mut Vec<SubstitutionRule>,
) -> AppResult<()> {
    let group_key = row.4.as_deref().or(row.9.as_deref());
    let target_id = group_key
        .and_then(|g| sub_map.get(g))
        .or_else(|| sub_map.get(&row.5))
        .copied();
    let Some(replacement_id) = target_id else {
        return Ok(());
    };
    let repl: Option<(String, Decimal)> = sqlx::query_as(
        "SELECT sku_code, reference_unit_cost FROM inventory_items \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(replacement_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((repl_code, raw_repl_cost)) = repl else {
        return Err(AppError::validation(
            "substitutions",
            "Bahan pengganti tidak ditemukan pada tenant ini",
        ));
    };
    // Apply M:N substitution_ratio when both source and replacement belong to the same group pivot.
    let eff_repl_cost = if let Some(grp_code) = group_key {
        let ratios: Option<(Decimal, Decimal)> = sqlx::query_as(
            "SELECT src_p.substitution_ratio, rep_p.substitution_ratio \
             FROM substitution_groups sg \
             JOIN inventory_item_substitution_groups src_p \
               ON src_p.tenant_id = sg.tenant_id AND src_p.substitution_group_id = sg.id AND src_p.inventory_item_id = $3 \
             JOIN inventory_item_substitution_groups rep_p \
               ON rep_p.tenant_id = sg.tenant_id AND rep_p.substitution_group_id = sg.id AND rep_p.inventory_item_id = $4 \
             WHERE sg.tenant_id = $1 AND sg.code = $2 AND sg.deleted_at IS NULL LIMIT 1",
        )
        .bind(tenant_id)
        .bind(grp_code)
        .bind(row.0)
        .bind(replacement_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if let Some((src_ratio, rep_ratio)) = ratios {
            apply_substitution_ratio(raw_repl_cost, rep_ratio, src_ratio)
                .map_err(|e| AppError::validation("substitutions", e.to_string()))?
        } else {
            raw_repl_cost
        }
    } else {
        raw_repl_cost
    };
    if !subs_out.iter().any(|s| s.source_item_code == row.5) {
        subs_out.push(SubstitutionRule {
            source_item_code: row.5.clone(),
            replacement_item_code: repl_code,
            replacement_unit_cost: Some(eff_repl_cost),
            replacement_package_price: None,
            replacement_package_size: None,
        });
    }
    Ok(())
}

async fn build_line_and_subs(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    row: &IngredientJoinedRow,
    depth: u8,
    sub_map: &HashMap<String, Uuid>,
    subs_out: &mut Vec<SubstitutionRule>,
) -> AppResult<RecipeLineInput> {
    let kind = kind_from_row(&row.7, row.3);
    if kind == ComponentKind::SubRecipe {
        if depth >= 1 {
            return Err(AppError::validation(
                "ingredients",
                "Sub-recipe maksimal 1 level (rekursi 2-level dilarang)",
            ));
        }
        let child_hdr: Option<(Uuid, Decimal, Decimal, Decimal)> = sqlx::query_as(
            "SELECT id, base_recipe_multiplier, expected_yield_qty, bake_loss_pct FROM recipes \
             WHERE tenant_id = $1 AND output_inventory_item_id = $2 \
               AND is_active = true AND deleted_at IS NULL \
             ORDER BY version DESC LIMIT 1",
        )
        .bind(tenant_id)
        .bind(row.0)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((child_id, child_mult, child_yield, child_loss)) = child_hdr else {
            return Err(AppError::validation(
                "ingredients",
                format!("Sub-recipe '{}' belum memiliki resep aktif", row.5),
            ));
        };
        let eff_child_yield = if child_loss > Decimal::ZERO {
            child_yield * (Decimal::ONE - child_loss / Decimal::from(100))
        } else {
            child_yield
        };
        let child_rows = load_recipe_ingredients(tx, tenant_id, child_id).await?;
        let mut child_lines = Vec::with_capacity(child_rows.len());
        for crow in &child_rows {
            let ckind = kind_from_row(&crow.7, crow.3);
            if ckind == ComponentKind::SubRecipe {
                return Err(AppError::validation(
                    "ingredients",
                    "Sub-recipe maksimal 1 level (rekursi 2-level dilarang)",
                ));
            }
            maybe_add_substitution(tx, tenant_id, crow, sub_map, subs_out).await?;
            let qty = if crow.2 { crow.1 * child_mult } else { crow.1 };
            child_lines.push(RecipeLineInput {
                item_code: crow.5.clone(),
                item_name: crow.6.clone(),
                kind: ckind,
                qty_per_recipe: qty,
                unit_cost: Some(crow.8),
                package_price: None,
                package_size: None,
                weight_grams_per_unit: resolve_weight_grams_per_unit(
                    crow.11,
                    &crow.10,
                    ckind == ComponentKind::Packaging,
                )
                .0,
                scale_with_multiplier: true,
                sub_recipe: None,
            });
        }
        return Ok(RecipeLineInput {
            item_code: row.5.clone(),
            item_name: row.6.clone(),
            kind,
            qty_per_recipe: row.1,
            unit_cost: None,
            package_price: None,
            package_size: None,
            weight_grams_per_unit: Decimal::ZERO,
            scale_with_multiplier: row.2,
            sub_recipe: Some(SubRecipeSpec {
                code: row.5.clone(),
                yield_qty: eff_child_yield,
                lines: child_lines,
            }),
        });
    }

    maybe_add_substitution(tx, tenant_id, row, sub_map, subs_out).await?;
    Ok(RecipeLineInput {
        item_code: row.5.clone(),
        item_name: row.6.clone(),
        kind,
        qty_per_recipe: row.1,
        unit_cost: Some(row.8),
        package_price: None,
        package_size: None,
        weight_grams_per_unit: resolve_weight_grams_per_unit(
            row.11,
            &row.10,
            kind == ComponentKind::Packaging,
        )
        .0,
        scale_with_multiplier: row.2,
        sub_recipe: None,
    })
}

/// 100% DRY HPP simulation delegating strictly to `craftelist_core::hpp::simulate_hpp`.
pub async fn simulate_recipe_hpp_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    sim: &HppSimulateInput,
) -> AppResult<HppSimulationDto> {
    let hdr: Option<RecipeHeaderRow> = sqlx::query_as(
        "SELECT r.output_inventory_item_id, ii.sku_code, r.base_recipe_multiplier, \
                r.expected_yield_qty, r.labor_low_pct, r.labor_high_pct, \
                r.ops_low_pct, r.ops_high_pct, r.risk_pct, r.profit_low_pct, \
                r.profit_high_pct, ii.name, r.bake_loss_pct \
         FROM recipes r \
         JOIN inventory_items ii ON ii.id = r.output_inventory_item_id AND ii.tenant_id = r.tenant_id \
         WHERE r.id = $1 AND r.tenant_id = $2 AND r.deleted_at IS NULL",
    )
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let Some(h) = hdr else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };

    let default_sell: Option<(Decimal,)> = sqlx::query_as(
        "SELECT selling_price FROM product_variants \
         WHERE tenant_id = $1 AND linked_inventory_item_id = $2 AND deleted_at IS NULL \
         ORDER BY created_at ASC LIMIT 1",
    )
    .bind(tenant_id)
    .bind(h.0)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let sell_price = default_sell.map(|r| r.0).unwrap_or(Decimal::ZERO);

    let ing_rows = load_recipe_ingredients(tx, tenant_id, recipe_id).await?;
    let mut lines = Vec::with_capacity(ing_rows.len());
    let mut subs = Vec::new();
    for row in &ing_rows {
        lines.push(build_line_and_subs(tx, tenant_id, row, 0, &sim.substitutions, &mut subs).await?);
    }

    let tenant_bm: (Decimal,) = sqlx::query_as(
        "SELECT default_benchmark_margin_pct FROM tenants WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let hundred = Decimal::from(100);
    let l_lo = parse_pct("labor_low_pct", sim.labor_low_pct.as_deref(), h.4)?;
    let l_hi = parse_pct("labor_high_pct", sim.labor_high_pct.as_deref(), h.5)?;
    let o_lo = parse_pct("ops_low_pct", sim.ops_low_pct.as_deref(), h.6)?;
    let o_hi = parse_pct("ops_high_pct", sim.ops_high_pct.as_deref(), h.7)?;
    let risk = parse_pct("risk_pct", sim.risk_pct.as_deref(), h.8)?;
    let p_lo = parse_pct("profit_low_pct", sim.profit_low_pct.as_deref(), h.9)?;
    let p_hi = parse_pct("profit_high_pct", sim.profit_high_pct.as_deref(), h.10)?;
    validate_overhead_bounds(l_lo, l_hi, o_lo, o_hi, risk, p_lo, p_hi)?;

    let core_req = HppSimulationRequest {
        sku_code: h.1,
        default_recipe_multiplier: h.2,
        default_yield_qty: h.3,
        recipe_multiplier_override: parse_opt_dec("recipe_multiplier", sim.recipe_multiplier.as_deref())?,
        selling_price_low: sell_price,
        selling_price_high: sell_price,
        selling_price_override: parse_opt_dec("custom_selling_price", sim.custom_selling_price.as_deref())?,
        overheads: OverheadPercentages {
            labor_low: l_lo / hundred,
            labor_high: l_hi / hundred,
            ops_low: o_lo / hundred,
            ops_high: o_hi / hundred,
            risk: risk / hundred,
            profit_low: p_lo / hundred,
            profit_high: p_hi / hundred,
            benchmark_margin: tenant_bm.0 / hundred,
        },
        lines,
        substitutions: subs,
    };
    let res = simulate_hpp(&core_req).map_err(|e| match e {
        CoreError::NestedSubRecipeForbidden { .. } => AppError::validation("ingredients", e.to_string()),
        other => AppError::validation("simulation", other.to_string()),
    })?;

    // Apply parent recipe bake_loss_pct to net edible weight (matching Product Studio parity).
    let loss_factor = Decimal::ONE - (h.12 / hundred);
    let baked_weight_per_unit = if h.12 > Decimal::ZERO && loss_factor > Decimal::ZERO {
        round_scale4(res.net_weight_grams_per_unit * loss_factor)
    } else {
        res.net_weight_grams_per_unit
    };

    Ok(HppSimulationDto {
        sku_code: res.sku_code,
        active_recipe_multiplier: res.active_recipe_multiplier.to_string(),
        effective_yield_qty: res.effective_yield_qty.to_string(),
        direct_cogs_batch: res.total_material_and_packaging.to_string(),
        ingredients_subtotal: res.ingredients_subtotal.to_string(),
        packaging_subtotal: res.packaging_subtotal.to_string(),
        labor_low: res.labor_low.to_string(),
        labor_high: res.labor_high.to_string(),
        ops_low: res.ops_low.to_string(),
        ops_high: res.ops_high.to_string(),
        risk_cost: res.risk_cost.to_string(),
        hpp_murni_batch_low: res.hpp_murni_batch_low.to_string(),
        hpp_murni_batch_high: res.hpp_murni_batch_high.to_string(),
        hpp_murni_low_unit: res.hpp_murni_unit_low.to_string(),
        hpp_murni_high_unit: res.hpp_murni_unit_high.to_string(),
        hpp_murni_unit_low_rounded: res.hpp_murni_unit_low_rounded.to_string(),
        hpp_murni_unit_high_rounded: res.hpp_murni_unit_high_rounded.to_string(),
        recommended_price_low: res.recommended_price_unit_low.to_string(),
        recommended_price_high: res.recommended_price_unit_high.to_string(),
        benchmark_price_unit: res.benchmark_price_unit.to_string(),
        benchmark_margin_pct: tenant_bm.0.normalize().to_string(),
        active_selling_price_low: res.active_selling_price_low.to_string(),
        total_revenue_low: res.total_revenue_low.to_string(),
        net_profit_batch_low: res.net_profit_batch_low.to_string(),
        net_profit_unit_low: res.net_profit_unit_low.to_string(),
        net_profit_unit_high: (res.active_selling_price_low - res.hpp_murni_unit_low).to_string(),
        net_profit_unit_low_rounded: res.net_profit_unit_low_rounded.to_string(),
        net_margin_pct_low: res.net_margin_pct_low.to_string(),
        take_home_pay_batch_low: res.take_home_batch_low.to_string(),
        take_home_unit_low_rounded: res.take_home_unit_low_rounded.to_string(),
        net_weight_grams_per_unit: baked_weight_per_unit.to_string(),
        negative_margin_warning: res.is_margin_erosion,
        expanded_lines: res
            .expanded_lines
            .into_iter()
            .map(|l| ExpandedLineDto {
                item_code: l.item_code,
                item_name: l.item_name,
                kind: kind_label(l.kind).to_owned(),
                total_qty: l.total_qty.to_string(),
                effective_unit_cost: l.effective_unit_cost.to_string(),
                batch_cost: l.batch_cost.to_string(),
                weight_grams: l.weight_grams.to_string(),
                substituted_from: l.substituted_from,
            })
            .collect(),
    })
}
