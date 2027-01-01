//! DRY analytics bridge for HPP Simulator delegating directly to `craftelist_core::simulate_product_plan`
//! and reusing `load_active_channels`, `item_substitution_service`, and `unit_conversions`.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use craftelist_core::{
    apply_substitution_ratio, resolve_weight_grams_per_unit, simulate_product_plan,
    ComponentKind, CostSourceKind, OverheadPercentages, PlanCandidatePrice, PlanLineInput,
    PlanSimulationInput, PlanSimulationOutput, SubRecipeSpec,
};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::item_substitution_service::{
    fetch_group_siblings_with_ratio, list_memberships_for_items,
};
use crate::services::product_plan_sim_service::load_active_channels;
use crate::services::recipe_hpp_types::{
    map_db_err, HppChannelPreviewDto, HppCostDriverDto, IngredientJoinedRow,
};
use crate::services::supplier_price_service::{convert_unit_cost, load_unit_conversions_map};

pub struct HppAnalyticsOutput {
    pub raw_weight_batch_grams: String,
    pub baked_weight_batch_grams: String,
    pub cost_per_100g_active: String,
    pub best_case_hpp_unit_low: String,
    pub worst_case_hpp_unit_high: String,
    pub best_case_reasons: Vec<String>,
    pub worst_case_reasons: Vec<String>,
    pub cost_drivers: Vec<HppCostDriverDto>,
    pub active_channel_count: usize,
    pub channel_preview_status: String,
    pub channel_preview_basis_price: String,
    pub channel_previews: Vec<HppChannelPreviewDto>,
    pub missing_cost_warnings: Vec<String>,
    pub skipped_candidate_warnings: Vec<String>,
}

pub struct HppAnalyticsInput<'a> {
    pub sku_code: String,
    pub default_mult: Decimal,
    pub active_mult: Decimal,
    pub default_yield: Decimal,
    pub active_loss_pct: Decimal,
    pub active_sell: Decimal,
    pub overheads: OverheadPercentages,
    pub avg_order_qty: i32,
    pub lookback_days: i32,
    pub ing_rows: &'a [IngredientJoinedRow],
    pub effective_costs: &'a HashMap<Uuid, (Decimal, String, Option<String>)>,
    pub sub_specs: &'a HashMap<Uuid, (SubRecipeSpec, Decimal)>,
}

fn kind_of(item_type: &str, is_packaging: bool) -> ComponentKind {
    if item_type == "SUB_RECIPE" {
        ComponentKind::SubRecipe
    } else if is_packaging || item_type == "PACKAGING" {
        ComponentKind::Packaging
    } else {
        ComponentKind::RawMaterial
    }
}

fn src_kind_of(raw: &str) -> CostSourceKind {
    match raw {
        "SELECTED_QUOTE" => CostSourceKind::SelectedQuote,
        "PREFERRED_SUPPLIER_QUOTE" => CostSourceKind::PreferredSupplierQuote,
        "SUB_RECIPE_EXPANDED" => CostSourceKind::SubRecipeExpanded,
        "SUBSTITUTION" => CostSourceKind::Override,
        _ => CostSourceKind::Reference,
    }
}

fn channel_status_str(s: craftelist_core::ChannelPreviewStatus) -> &'static str {
    match s {
        craftelist_core::ChannelPreviewStatus::Ready => "READY",
        craftelist_core::ChannelPreviewStatus::UsingBenchmark => "USING_BENCHMARK",
        craftelist_core::ChannelPreviewStatus::PriceNotSet => "PRICE_NOT_SET",
        craftelist_core::ChannelPreviewStatus::NoActiveChannels => "NO_ACTIVE_CHANNELS",
    }
}

fn map_plan_output(out: PlanSimulationOutput) -> HppAnalyticsOutput {
    HppAnalyticsOutput {
        raw_weight_batch_grams: out.raw_weight_batch_grams.normalize().to_string(),
        baked_weight_batch_grams: out.baked_weight_batch_grams.normalize().to_string(),
        cost_per_100g_active: out.cost_per_100g_active.normalize().to_string(),
        best_case_hpp_unit_low: out.best_case_hpp_unit_low.normalize().to_string(),
        worst_case_hpp_unit_high: out.worst_case_hpp_unit_high.normalize().to_string(),
        best_case_reasons: out.best_case_reasons,
        worst_case_reasons: out.worst_case_reasons,
        cost_drivers: out
            .cost_drivers
            .into_iter()
            .map(|d| HppCostDriverDto {
                item_code: d.item_code,
                item_name: d.item_name,
                batch_cost: d.batch_cost.normalize().to_string(),
                share_pct: d.share_pct.normalize().to_string(),
                cheapest_unit_cost: d.cheapest_unit_cost.normalize().to_string(),
                potential_saving_batch: d.potential_saving_batch.normalize().to_string(),
                cheapest_label: d.cheapest_label,
                cheapest_moq_pack_qty: d.cheapest_moq_pack_qty.map(|v| v.normalize().to_string()),
                cheapest_is_substitution: d.cheapest_is_substitution,
                cheapest_moq_exceeds_batch: d.cheapest_moq_exceeds_batch,
            })
            .collect(),
        active_channel_count: out.active_channel_count,
        channel_preview_status: channel_status_str(out.channel_preview_status).to_owned(),
        channel_preview_basis_price: out.channel_preview_basis_price.normalize().to_string(),
        channel_previews: out
            .channel_previews
            .into_iter()
            .map(|c| HppChannelPreviewDto {
                provider: c.provider,
                channel_code: c.channel_code,
                label: c.label,
                bearer: match c.bearer {
                    craftelist_core::FeeBearer::Customer => "CUSTOMER",
                    craftelist_core::FeeBearer::Merchant => "MERCHANT",
                    craftelist_core::FeeBearer::Split => "SPLIT",
                }
                .to_owned(),
                avg_order_qty: c.avg_order_qty,
                fee_per_order: c.fee_per_order.normalize().to_string(),
                fee_per_unit_merchant: c.fee_per_unit_merchant.normalize().to_string(),
                net_profit_unit_low_after_fee: c.net_profit_unit_low_after_fee.normalize().to_string(),
                net_profit_unit_high_after_fee: c.net_profit_unit_high_after_fee.normalize().to_string(),
                net_margin_pct_low_after_fee: c.net_margin_pct_low_after_fee.normalize().to_string(),
            })
            .collect(),
        missing_cost_warnings: out.missing_cost_warnings,
        skipped_candidate_warnings: out.skipped_candidate_warnings,
    }
}

pub async fn compute_hpp_analytics_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    inp: HppAnalyticsInput<'_>,
) -> AppResult<HppAnalyticsOutput> {
    if inp.ing_rows.is_empty() {
        return Ok(HppAnalyticsOutput {
            raw_weight_batch_grams: "0".to_owned(),
            baked_weight_batch_grams: "0".to_owned(),
            cost_per_100g_active: "0".to_owned(),
            best_case_hpp_unit_low: "0".to_owned(),
            worst_case_hpp_unit_high: "0".to_owned(),
            best_case_reasons: Vec::new(),
            worst_case_reasons: Vec::new(),
            cost_drivers: Vec::new(),
            active_channel_count: 0,
            channel_preview_status: "NO_ACTIVE_CHANNELS".to_owned(),
            channel_preview_basis_price: "0".to_owned(),
            channel_previews: Vec::new(),
            missing_cost_warnings: Vec::new(),
            skipped_candidate_warnings: Vec::new(),
        });
    }
    let today = Utc::now().date_naive();
    let cutoff = today - chrono::Duration::days(i64::from(inp.lookback_days.clamp(7, 365)));
    let item_ids: Vec<Uuid> = inp.ing_rows.iter().map(|r| r.0).collect();
    let memberships = list_memberships_for_items(tx, tenant_id, &item_ids).await?;
    let conv_map = load_unit_conversions_map(tx, tenant_id).await?;
    let mut skipped = Vec::new();
    let mut plan_lines = Vec::with_capacity(inp.ing_rows.len());

    // Preload quotes & siblings across all M:N groups.
    let mut all_cand_ids: HashSet<Uuid> = item_ids.iter().copied().collect();
    let mut sibs_map = HashMap::new();
    for r in inp.ing_rows {
        let kind = kind_of(&r.8, r.3);
        if kind == ComponentKind::SubRecipe {
            continue;
        }
        let mut gids = Vec::new();
        if let Some(ms) = memberships.get(&r.0) {
            for m in ms {
                if !gids.contains(&m.substitution_group_id) {
                    gids.push(m.substitution_group_id);
                }
            }
        }
        for opt in [r.5, r.11].into_iter().flatten() {
            if !gids.contains(&opt) {
                gids.push(opt);
            }
        }
        for sg_id in gids {
            let sibs = fetch_group_siblings_with_ratio(tx, tenant_id, r.0, sg_id).await?;
            for s in &sibs {
                all_cand_ids.insert(s.inventory_item_id);
            }
            sibs_map.entry(r.0).or_insert_with(Vec::new).extend(sibs);
        }
    }

    let id_vec: Vec<Uuid> = all_cand_ids.into_iter().collect();
    type QuoteCand = (String, Decimal, Option<Decimal>, Decimal);
    let mut quotes_map: HashMap<Uuid, Vec<QuoteCand>> = HashMap::new();
    if !id_vec.is_empty() {
        let qrows: Vec<(Uuid, String, Decimal, Option<Decimal>, Decimal)> = sqlx::query_as(
            "SELECT sip.inventory_item_id, sup.name, sip.unit_price_base, sip.moq_pack_qty, sip.pack_size_base_qty \
             FROM supplier_item_prices sip \
             JOIN suppliers sup ON sup.id = sip.supplier_id AND sup.tenant_id = sip.tenant_id \
             WHERE sip.tenant_id = $1 AND sip.inventory_item_id = ANY($2) AND sip.deleted_at IS NULL \
               AND sip.is_active = TRUE AND (sip.expires_at IS NULL OR sip.expires_at >= $3)",
        )
        .bind(tenant_id).bind(&id_vec).bind(today).fetch_all(&mut **tx).await.map_err(map_db_err)?;
        for (iid, sname, up, moq, psize) in qrows {
            quotes_map.entry(iid).or_default().push((sname, up, moq, psize));
        }
    }

    let mut po_map: HashMap<Uuid, (Option<Decimal>, Option<Decimal>)> = HashMap::new();
    let po_rows: Vec<(Uuid, Option<Decimal>, Option<Decimal>)> = sqlx::query_as(
        "SELECT poi.inventory_item_id, \
                MIN(poi.actual_total_cost / poi.qty_base_received), \
                MAX(poi.actual_total_cost / poi.qty_base_received) \
         FROM purchase_order_items poi JOIN purchase_orders po ON po.id = poi.purchase_order_id AND po.tenant_id = poi.tenant_id \
         WHERE poi.tenant_id = $1 AND poi.inventory_item_id = ANY($2) AND poi.deleted_at IS NULL \
           AND po.deleted_at IS NULL AND po.purchase_date >= $3 AND poi.qty_base_received > 0 \
         GROUP BY poi.inventory_item_id",
    )
    .bind(tenant_id).bind(&item_ids).bind(cutoff).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    for (iid, mn, mx) in po_rows {
        po_map.insert(iid, (mn, mx));
    }

    for r in inp.ing_rows {
        let kind = kind_of(&r.8, r.3);
        let (eff_cost, eff_src, _) = inp
            .effective_costs
            .get(&r.0)
            .cloned()
            .unwrap_or((r.9, "REFERENCE".to_owned(), None));
        let (w, w_est) = resolve_weight_grams_per_unit(r.13, &r.12, kind == ComponentKind::Packaging);
        let mut cands = Vec::new();
        if kind != ComponentKind::SubRecipe {
            if let Some(qs) = quotes_map.get(&r.0) {
                for (sn, up, mq, ps) in qs {
                    cands.push(PlanCandidatePrice {
                        source_label: format!("Quote {sn}"), supplier_name: Some(sn.clone()),
                        item_code: r.6.clone(), item_name: r.7.clone(), unit_cost: *up,
                        moq_pack_qty: *mq, pack_size_base_qty: Some(*ps),
                        quality_tier: None, is_substitution: false,
                    });
                }
            }
            if let Some((mn, mx)) = po_map.get(&r.0) {
                if let Some(v) = mn {
                    cands.push(PlanCandidatePrice { source_label: "PO Min".to_owned(), supplier_name: None, item_code: r.6.clone(), item_name: r.7.clone(), unit_cost: *v, moq_pack_qty: None, pack_size_base_qty: None, quality_tier: None, is_substitution: false });
                }
                if let Some(v) = mx {
                    cands.push(PlanCandidatePrice { source_label: "PO Max".to_owned(), supplier_name: None, item_code: r.6.clone(), item_name: r.7.clone(), unit_cost: *v, moq_pack_qty: None, pack_size_base_qty: None, quality_tier: None, is_substitution: false });
                }
            }
            let mut seen_sibs = HashSet::new();
            if let Some(sibs) = sibs_map.get(&r.0) {
                for sib in sibs {
                    if !seen_sibs.insert(sib.inventory_item_id) {
                        continue;
                    }
                    let Some((factor, unit_norm_ref)) = convert_unit_cost(sib.reference_unit_cost, sib.base_unit_id, r.14, &conv_map) else {
                        skipped.push(format!("{} -> {}: tanpa konversi {} -> {}", r.6, sib.sku_code, sib.base_unit_code, r.12));
                        continue;
                    };
                    let norm_ref = apply_substitution_ratio(unit_norm_ref, sib.sibling_ratio, sib.target_ratio).unwrap_or(unit_norm_ref);
                    cands.push(PlanCandidatePrice {
                        source_label: format!("Sub {}", sib.name), supplier_name: None,
                        item_code: sib.sku_code.clone(), item_name: sib.name.clone(), unit_cost: norm_ref,
                        moq_pack_qty: None, pack_size_base_qty: None, quality_tier: Some(sib.quality_tier.clone()), is_substitution: true,
                    });
                    if let Some(sqs) = quotes_map.get(&sib.inventory_item_id) {
                        for (sn, up, mq, ps) in sqs {
                            let eff_q = apply_substitution_ratio(*up / factor, sib.sibling_ratio, sib.target_ratio).unwrap_or(*up / factor);
                            cands.push(PlanCandidatePrice {
                                source_label: format!("Sub {} ({sn})", sib.name), supplier_name: Some(sn.clone()),
                                item_code: sib.sku_code.clone(), item_name: sib.name.clone(), unit_cost: eff_q,
                                moq_pack_qty: *mq, pack_size_base_qty: Some(*ps), quality_tier: Some(sib.quality_tier.clone()), is_substitution: true,
                            });
                        }
                    }
                }
            }
        }
        let (sub_spec, sub_loss) = inp
            .sub_specs
            .get(&r.0)
            .map(|(s, l)| (Some(s.clone()), Some(*l)))
            .unwrap_or((None, None));
        plan_lines.push(PlanLineInput {
            item_code: r.6.clone(),
            item_name: r.7.clone(),
            kind,
            qty_per_recipe: r.1,
            weight_grams_per_unit: w,
            weight_is_estimated: w_est,
            scale_with_multiplier: r.2,
            sub_recipe: sub_spec,
            sub_recipe_bake_loss_pct: sub_loss,
            active_unit_cost: eff_cost,
            active_source: src_kind_of(&eff_src),
            candidates: cands,
            missing_cost_reason: None,
            inactive_selected_quote: false,
        });
    }

    let channels = load_active_channels(tx, tenant_id).await?;
    let eff_yield = inp.default_yield * (inp.active_mult / inp.default_mult);
    let plan_in = PlanSimulationInput {
        sku_code: inp.sku_code,
        default_recipe_multiplier: inp.active_mult,
        default_yield_qty: eff_yield,
        bake_loss_pct: inp.active_loss_pct,
        selling_price_low: inp.active_sell,
        selling_price_high: inp.active_sell,
        overheads: inp.overheads,
        avg_order_qty: inp.avg_order_qty.max(1),
        lines: plan_lines,
        skipped_candidate_warnings: skipped,
        channels,
    };
    let out = simulate_product_plan(&plan_in)
        .map_err(|e| crate::error::AppError::validation("simulation", e.to_string()))?;
    Ok(map_plan_output(out))
}
