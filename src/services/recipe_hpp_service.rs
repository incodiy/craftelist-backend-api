//! Full-costing HPP simulator orchestration delegating strictly to `craftelist_core`
//! (`simulate_hpp` + `simulate_product_plan`).

use std::collections::HashMap;

use craftelist_core::{
    round_scale4, simulate_hpp, CoreError, HppSimulationRequest, OverheadPercentages,
};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_analytics::{compute_hpp_analytics_in_tx, HppAnalyticsInput};
use crate::services::recipe_hpp_resolve::{
    build_line_and_subs, kind_label, load_recipe_ingredients, LineMetaMap,
};
use crate::services::recipe_hpp_types::{
    map_db_err, parse_opt_dec, parse_pct, validate_overhead_bounds, ExpandedLineDto,
    HppSimulateInput, HppSimulationDto,
};
use crate::services::supplier_price_service::load_unit_conversions_map;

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

fn has_any_override(sim: &HppSimulateInput) -> bool {
    sim.recipe_multiplier
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || sim
            .bake_loss_pct
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || sim
            .labor_low_pct
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || sim
            .labor_high_pct
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || sim
            .ops_low_pct
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || sim
            .ops_high_pct
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || sim.risk_pct.as_deref().is_some_and(|s| !s.trim().is_empty())
        || sim
            .profit_low_pct
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || sim
            .profit_high_pct
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || !sim.substitutions.is_empty()
        || !sim.line_substitutions.is_empty()
        || !sim.supplier_price_overrides.is_empty()
}

fn pct_of(num: Decimal, denom: Decimal) -> Decimal {
    if denom > Decimal::ZERO {
        round_scale4((num / denom) * Decimal::from(100))
    } else {
        Decimal::ZERO
    }
}

async fn resolve_active_variant(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    output_item_id: Uuid,
    variant_id: Option<Uuid>,
) -> AppResult<(Option<Uuid>, Option<String>, Decimal)> {
    let row: Option<(Uuid, String, Decimal)> = if let Some(vid) = variant_id {
        let found = sqlx::query_as(
            "SELECT id, name, selling_price FROM product_variants \
             WHERE id = $1 AND tenant_id = $2 AND linked_inventory_item_id = $3 \
               AND is_active = TRUE AND deleted_at IS NULL",
        )
        .bind(vid)
        .bind(tenant_id)
        .bind(output_item_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if found.is_none() {
            return Err(AppError::validation(
                "variant_id",
                "Varian aktif tidak ditemukan untuk resep ini",
            ));
        }
        found
    } else {
        sqlx::query_as(
            "SELECT id, name, selling_price FROM product_variants \
             WHERE tenant_id = $1 AND linked_inventory_item_id = $2 \
               AND is_active = TRUE AND deleted_at IS NULL \
             ORDER BY created_at ASC LIMIT 1",
        )
        .bind(tenant_id)
        .bind(output_item_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?
    };
    Ok(match row {
        Some((id, nm, pr)) => (Some(id), Some(nm), pr),
        None => (None, None, Decimal::ZERO),
    })
}

/// 100% DRY HPP simulation delegating strictly to `craftelist_core::hpp::simulate_hpp`
/// & `simulate_product_plan` for sensitivity, cost drivers, and channel fees.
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

    let (sel_vid, sel_vname, var_sell) =
        resolve_active_variant(tx, tenant_id, h.0, sim.variant_id).await?;
    let ing_rows = load_recipe_ingredients(tx, tenant_id, recipe_id).await?;
    let conv_map = load_unit_conversions_map(tx, tenant_id).await?;
    let mut lines = Vec::with_capacity(ing_rows.len());
    let mut subs = Vec::new();
    let mut line_meta: LineMetaMap = HashMap::new();
    let mut eff_costs = HashMap::new();
    let mut sub_specs = HashMap::new();
    for row in &ing_rows {
        lines.push(
            build_line_and_subs(
                tx,
                tenant_id,
                row,
                0,
                sim,
                &conv_map,
                &mut subs,
                &mut line_meta,
                &mut eff_costs,
                &mut sub_specs,
            )
            .await?,
        );
    }

    let (bm_pct,): (Decimal,) = sqlx::query_as(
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
    let active_loss =
        parse_opt_dec("bake_loss_pct", sim.bake_loss_pct.as_deref())?.unwrap_or(h.12);
    if active_loss < Decimal::ZERO || active_loss >= hundred {
        return Err(AppError::validation(
            "bake_loss_pct",
            "Susut panggang (%) harus ≥ 0 dan kurang dari 100",
        ));
    }

    let overheads = OverheadPercentages {
        labor_low: l_lo / hundred,
        labor_high: l_hi / hundred,
        ops_low: o_lo / hundred,
        ops_high: o_hi / hundred,
        risk: risk / hundred,
        profit_low: p_lo / hundred,
        profit_high: p_hi / hundred,
        benchmark_margin: bm_pct / hundred,
    };
    let core_req = HppSimulationRequest {
        sku_code: h.1.clone(),
        default_recipe_multiplier: h.2,
        default_yield_qty: h.3,
        recipe_multiplier_override: parse_opt_dec(
            "recipe_multiplier",
            sim.recipe_multiplier.as_deref(),
        )?,
        selling_price_low: var_sell,
        selling_price_high: var_sell,
        selling_price_override: parse_opt_dec(
            "custom_selling_price",
            sim.custom_selling_price.as_deref(),
        )?,
        overheads: overheads.clone(),
        lines: lines.clone(),
        substitutions: subs,
    };
    let res = simulate_hpp(&core_req).map_err(|e| match e {
        CoreError::NestedSubRecipeForbidden { .. } => {
            AppError::validation("ingredients", e.to_string())
        }
        other => AppError::validation("simulation", other.to_string()),
    })?;

    let loss_factor = Decimal::ONE - (active_loss / hundred);
    let baked_weight_per_unit = if active_loss > Decimal::ZERO && loss_factor > Decimal::ZERO {
        round_scale4(res.net_weight_grams_per_unit * loss_factor)
    } else {
        res.net_weight_grams_per_unit
    };

    let active_sell = res.active_selling_price_low;
    let price_not_set = active_sell.is_zero();
    let prof_cons_lo = if price_not_set {
        Decimal::ZERO
    } else {
        round_scale4(active_sell - res.hpp_murni_unit_high)
    };
    let prof_opt_hi = if price_not_set {
        Decimal::ZERO
    } else {
        round_scale4(active_sell - res.hpp_murni_unit_low)
    };
    let mar_cons_lo = if price_not_set {
        Decimal::ZERO
    } else {
        pct_of(prof_cons_lo, active_sell)
    };
    let mar_opt_hi = if price_not_set {
        Decimal::ZERO
    } else {
        pct_of(prof_opt_hi, active_sell)
    };
    let neg_warn = !price_not_set && res.is_margin_erosion;

    let (base_hpp_lo, base_hpp_hi) = if has_any_override(sim) {
        let mut base_lines = Vec::with_capacity(ing_rows.len());
        let empty_sim = HppSimulateInput::default();
        let mut tmp_subs = Vec::new();
        let mut tmp_meta = HashMap::new();
        let mut tmp_eff = HashMap::new();
        let mut tmp_sub = HashMap::new();
        for row in &ing_rows {
            base_lines.push(
                build_line_and_subs(
                    tx,
                    tenant_id,
                    row,
                    0,
                    &empty_sim,
                    &conv_map,
                    &mut tmp_subs,
                    &mut tmp_meta,
                    &mut tmp_eff,
                    &mut tmp_sub,
                )
                .await?,
            );
        }
        let base_req = HppSimulationRequest {
            sku_code: h.1.clone(),
            default_recipe_multiplier: h.2,
            default_yield_qty: h.3,
            recipe_multiplier_override: None,
            selling_price_low: var_sell,
            selling_price_high: var_sell,
            selling_price_override: None,
            overheads: OverheadPercentages {
                labor_low: h.4 / hundred,
                labor_high: h.5 / hundred,
                ops_low: h.6 / hundred,
                ops_high: h.7 / hundred,
                risk: h.8 / hundred,
                profit_low: h.9 / hundred,
                profit_high: h.10 / hundred,
                benchmark_margin: bm_pct / hundred,
            },
            lines: base_lines,
            substitutions: Vec::new(),
        };
        match simulate_hpp(&base_req) {
            Ok(b) => (b.hpp_murni_unit_low, b.hpp_murni_unit_high),
            Err(_) => (res.hpp_murni_unit_low, res.hpp_murni_unit_high),
        }
    } else {
        (res.hpp_murni_unit_low, res.hpp_murni_unit_high)
    };
    let base_sell = if var_sell.is_zero() {
        active_sell
    } else {
        var_sell
    };
    let base_prof_cons = if base_sell.is_zero() {
        Decimal::ZERO
    } else {
        round_scale4(base_sell - base_hpp_hi)
    };
    let base_mar_cons = if base_sell.is_zero() {
        Decimal::ZERO
    } else {
        pct_of(base_prof_cons, base_sell)
    };

    let analytics = compute_hpp_analytics_in_tx(
        tx,
        tenant_id,
        HppAnalyticsInput {
            sku_code: h.1,
            default_mult: h.2,
            active_mult: res.active_recipe_multiplier,
            default_yield: h.3,
            active_loss_pct: active_loss,
            active_sell,
            overheads,
            avg_order_qty: sim.avg_order_qty.unwrap_or(1),
            lookback_days: sim.lookback_days.unwrap_or(180),
            ing_rows: &ing_rows,
            effective_costs: &eff_costs,
            sub_specs: &sub_specs,
        },
    )
    .await?;

    let mat_total = res.total_material_and_packaging;
    let expanded_lines = res
        .expanded_lines
        .into_iter()
        .map(|l| {
            let meta_key = l.substituted_from.as_deref().unwrap_or(&l.item_code);
            let (_, src, sup) = line_meta
                .get(meta_key)
                .cloned()
                .unwrap_or((l.effective_unit_cost, "REFERENCE".to_owned(), None));
            ExpandedLineDto {
                item_code: l.item_code,
                item_name: l.item_name,
                kind: kind_label(l.kind).to_owned(),
                total_qty: l.total_qty.to_string(),
                effective_unit_cost: l.effective_unit_cost.to_string(),
                batch_cost: l.batch_cost.to_string(),
                weight_grams: l.weight_grams.to_string(),
                share_pct: pct_of(l.batch_cost, mat_total).normalize().to_string(),
                cost_source: src,
                supplier_label: sup,
                substituted_from: l.substituted_from,
            }
        })
        .collect();

    Ok(HppSimulationDto {
        sku_code: res.sku_code,
        active_recipe_multiplier: res.active_recipe_multiplier.to_string(),
        effective_yield_qty: res.effective_yield_qty.to_string(),
        bake_loss_pct_used: active_loss.normalize().to_string(),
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
        benchmark_margin_pct: bm_pct.normalize().to_string(),
        active_selling_price_low: res.active_selling_price_low.to_string(),
        price_not_set,
        selected_variant_id: sel_vid,
        selected_variant_name: sel_vname,
        total_revenue_low: res.total_revenue_low.to_string(),
        net_profit_batch_low: res.net_profit_batch_low.to_string(),
        net_profit_unit_low: res.net_profit_unit_low.to_string(),
        net_profit_unit_high: prof_opt_hi.to_string(),
        net_profit_unit_low_rounded: res.net_profit_unit_low_rounded.to_string(),
        net_margin_pct_low: res.net_margin_pct_low.to_string(),
        profit_unit_conservative_low: prof_cons_lo.to_string(),
        profit_unit_optimistic_high: prof_opt_hi.to_string(),
        margin_pct_conservative_low: mar_cons_lo.to_string(),
        margin_pct_optimistic_high: mar_opt_hi.to_string(),
        take_home_pay_batch_low: res.take_home_batch_low.to_string(),
        take_home_unit_low_rounded: res.take_home_unit_low_rounded.to_string(),
        raw_weight_batch_grams: analytics.raw_weight_batch_grams,
        baked_weight_batch_grams: analytics.baked_weight_batch_grams,
        net_weight_grams_per_unit: baked_weight_per_unit.to_string(),
        cost_per_100g_active: analytics.cost_per_100g_active,
        negative_margin_warning: neg_warn,
        baseline_hpp_unit_low: base_hpp_lo.to_string(),
        baseline_hpp_unit_high: base_hpp_hi.to_string(),
        baseline_profit_unit_conservative: base_prof_cons.to_string(),
        baseline_margin_pct_conservative: base_mar_cons.to_string(),
        best_case_hpp_unit_low: analytics.best_case_hpp_unit_low,
        worst_case_hpp_unit_high: analytics.worst_case_hpp_unit_high,
        best_case_reasons: analytics.best_case_reasons,
        worst_case_reasons: analytics.worst_case_reasons,
        cost_drivers: analytics.cost_drivers,
        active_channel_count: analytics.active_channel_count,
        channel_preview_status: analytics.channel_preview_status,
        channel_preview_basis_price: analytics.channel_preview_basis_price,
        channel_previews: analytics.channel_previews,
        missing_cost_warnings: analytics.missing_cost_warnings,
        skipped_candidate_warnings: analytics.skipped_candidate_warnings,
        expanded_lines,
    })
}
