//! Stateless server-authoritative Product Studio simulation service (`with_tenant_readonly_tx`).
//! Loads live prices, 180d PO history, `unit_conversions`, 1-level `SUB_RECIPE` expansion,
//! tenant benchmark margin, and active gateway channel rules, then delegates to `craftelist_core`.

use chrono::Utc;
use craftelist_core::{
    apply_substitution_ratio, resolve_plan_line_unit_cost, resolve_weight_grams_per_unit,
    simulate_product_plan, ComponentKind, FeeBearer, FeeCalcMode, OverheadPercentages,
    PlanCandidatePrice, PlanChannelRuleInput, PlanLineInput, PlanSimulationInput,
    PlanSimulationOutput, RecipeLineInput, SubRecipeSpec,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::item_substitution_service::{
    fetch_group_siblings_with_ratio, resolve_effective_substitution_group,
};
use crate::services::product_plan_types::PlanLineInputDto;
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec, parse_opt_dec, parse_pos_dec};
use crate::services::supplier_price_service::{convert_unit_cost, load_unit_conversions_map};

#[derive(Debug, Deserialize, ToSchema)]
pub struct SimulatePlanRequest {
    pub sku_code: Option<String>,
    pub recipe_multiplier: Option<String>,
    pub expected_yield_qty: Option<String>,
    pub bake_loss_pct: Option<String>,
    pub labor_low_pct: Option<String>,
    pub labor_high_pct: Option<String>,
    pub ops_low_pct: Option<String>,
    pub ops_high_pct: Option<String>,
    pub risk_pct: Option<String>,
    pub profit_low_pct: Option<String>,
    pub profit_high_pct: Option<String>,
    pub benchmark_margin_pct: Option<String>,
    pub selling_price_low: Option<String>,
    pub selling_price_high: Option<String>,
    pub avg_order_qty: Option<i32>,
    pub lookback_days: Option<i32>,
    pub lines: Vec<PlanLineInputDto>,
}

fn map_kind(item_type: &str, is_packaging: bool) -> ComponentKind {
    if item_type == "SUB_RECIPE" {
        ComponentKind::SubRecipe
    } else if is_packaging || item_type == "PACKAGING" {
        ComponentKind::Packaging
    } else {
        ComponentKind::RawMaterial
    }
}

async fn load_sub_recipe(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    sub_item_id: Uuid,
    sub_sku: &str,
) -> AppResult<(SubRecipeSpec, Decimal)> {
    let hdr: Option<(Uuid, Decimal, Decimal, Decimal)> = sqlx::query_as(
        "SELECT id, base_recipe_multiplier, expected_yield_qty, bake_loss_pct FROM recipes \
         WHERE tenant_id = $1 AND output_inventory_item_id = $2 AND is_active = TRUE AND deleted_at IS NULL \
         ORDER BY version DESC LIMIT 1",
    )
    .bind(tenant_id).bind(sub_item_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((child_id, child_mult, child_yield, child_loss)) = hdr else {
        return Err(AppError::validation(
            "lines",
            format!("Sub-resep '{sub_sku}' belum memiliki resep aktif"),
        ));
    };
    #[derive(sqlx::FromRow)]
    struct ChildRow {
        sku_code: String, name: String, item_type: String, is_packaging: bool,
        qty_per_base_recipe: Decimal, scales_with_yield: bool, reference_unit_cost: Decimal,
        grams_per_base_unit: Option<Decimal>, unit_code: String,
    }
    let rows: Vec<ChildRow> = sqlx::query_as(
        "SELECT ii.sku_code, ii.name, ii.item_type::text AS item_type, ri.is_packaging, \
                ri.qty_per_base_recipe, ri.scales_with_yield, ii.reference_unit_cost, \
                ii.grams_per_base_unit, u.code AS unit_code \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.tenant_id = ri.tenant_id AND ii.deleted_at IS NULL \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
         WHERE ri.tenant_id = $1 AND ri.recipe_id = $2 AND ri.deleted_at IS NULL",
    )
    .bind(tenant_id).bind(child_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    let mut lines = Vec::with_capacity(rows.len());
    for cr in rows {
        let kind = map_kind(&cr.item_type, cr.is_packaging);
        if kind == ComponentKind::SubRecipe {
            return Err(AppError::validation("lines", "Sub-resep maksimal 1 level (rekursi dilarang)"));
        }
        let qty = if cr.scales_with_yield { cr.qty_per_base_recipe * child_mult } else { cr.qty_per_base_recipe };
        let (w, _) = resolve_weight_grams_per_unit(cr.grams_per_base_unit, &cr.unit_code, kind == ComponentKind::Packaging);
        lines.push(RecipeLineInput {
            item_code: cr.sku_code, item_name: cr.name, kind, qty_per_recipe: qty,
            unit_cost: Some(cr.reference_unit_cost), package_price: None, package_size: None,
            weight_grams_per_unit: w, scale_with_multiplier: true, sub_recipe: None,
        });
    }
    Ok((SubRecipeSpec { code: sub_sku.to_owned(), yield_qty: child_yield, lines }, child_loss))
}

pub(crate) async fn load_active_channels(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<PlanChannelRuleInput>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        provider: String, channel_code: String, label: String, fee_mode: String,
        flat_fee_amount: Decimal, percent_fee_rate: Decimal, include_ppn: bool,
        fee_tax_rate_percent: Decimal, fee_bearer: String, fee_split_merchant_pct: Decimal,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT g.provider::text AS provider, c.channel_code, c.label, c.fee_mode::text AS fee_mode, \
                c.flat_fee_amount, c.percent_fee_rate, c.include_ppn, g.fee_tax_rate_percent, \
                g.fee_bearer::text AS fee_bearer, g.fee_split_merchant_pct \
         FROM tenant_gateway_channel_configs c \
         JOIN tenant_payment_gateway_configs g ON g.id = c.gateway_config_id AND g.tenant_id = c.tenant_id \
         WHERE c.tenant_id = $1 AND c.is_enabled = TRUE AND g.is_active_primary = TRUE AND g.deleted_at IS NULL \
         ORDER BY c.sort_order ASC LIMIT 12",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok(rows.into_iter().map(|r| {
        let fee_mode = match r.fee_mode.as_str() {
            "PERCENT" => FeeCalcMode::Percent,
            "MIXED" => FeeCalcMode::Mixed,
            _ => FeeCalcMode::Flat,
        };
        let bearer = match r.fee_bearer.as_str() {
            "MERCHANT" => FeeBearer::Merchant,
            "SPLIT" => FeeBearer::Split,
            _ => FeeBearer::Customer,
        };
        PlanChannelRuleInput {
            provider: r.provider, channel_code: r.channel_code, label: r.label,
            fee_mode, flat_fee_amount: r.flat_fee_amount, percent_fee_rate: r.percent_fee_rate,
            include_ppn: r.include_ppn, tax_rate_percent: r.fee_tax_rate_percent,
            bearer, split_merchant_pct: r.fee_split_merchant_pct,
        }
    }).collect())
}

pub async fn simulate_plan_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: SimulatePlanRequest,
) -> AppResult<PlanSimulationOutput> {
    if req.lines.is_empty() {
        return Err(AppError::validation("lines", "Minimal 1 baris bahan wajib ditambahkan untuk simulasi"));
    }
    if req.lines.len() > 100 {
        return Err(AppError::validation("lines", "Maksimal 100 baris bahan per simulasi"));
    }
    let today = Utc::now().date_naive();
    let lb = req.lookback_days.unwrap_or(180).clamp(7, 365);
    let cutoff = today - chrono::Duration::days(i64::from(lb));
    let tenant_bm: (Decimal,) = sqlx::query_as(
        "SELECT default_benchmark_margin_pct FROM tenants WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let conv_map = load_unit_conversions_map(tx, tenant_id).await?;
    let hundred = Decimal::from(100);
    let mut plan_lines = Vec::with_capacity(req.lines.len());
    let mut skipped = Vec::new();

    for ln in &req.lines {
        let qty = parse_non_neg_dec("qty_per_base_recipe", &ln.qty_per_base_recipe)?;
        type SimItemRow = (
            String, String, String, Uuid, String, Decimal,
            Option<Decimal>, Option<Uuid>, Option<Uuid>,
        );
        let item: Option<SimItemRow> =
            sqlx::query_as(
                "SELECT ii.sku_code, ii.name, ii.item_type::text, ii.base_unit_id, bu.code, \
                        ii.reference_unit_cost, ii.grams_per_base_unit, ii.preferred_supplier_id, ii.substitution_group_id \
                 FROM inventory_items ii \
                 JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
                 WHERE ii.id = $1 AND ii.tenant_id = $2 AND ii.deleted_at IS NULL",
            )
            .bind(ln.inventory_item_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        let Some((sku, name, itype, base_uid, base_ucode, ref_cost, g_opt, pref_sup, item_sg)) = item else {
            return Err(AppError::validation("inventory_item_id", "Bahan tidak ditemukan pada tenant ini"));
        };
        if itype == "FINISHED_GOOD" {
            return Err(AppError::validation("inventory_item_id", "Produk jadi tidak boleh menjadi bahan resep"));
        }
        let kind = map_kind(&itype, ln.is_packaging.unwrap_or(false));
        let (sub_spec, sub_loss) = if kind == ComponentKind::SubRecipe {
            let (s, l) = load_sub_recipe(tx, tenant_id, ln.inventory_item_id, &sku).await?;
            (Some(s), Some(l))
        } else {
            (None, None)
        };
        let (w, w_est) = resolve_weight_grams_per_unit(g_opt, &base_ucode, kind == ComponentKind::Packaging);
        let ov_cost = parse_opt_dec("override_unit_cost", ln.override_unit_cost.as_deref())?;
        let mut selected_active: Option<Decimal> = None;
        let mut inactive_quote = false;
        if let Some(qid) = ln.selected_supplier_price_id {
            let qrow: Option<(Decimal, bool, Option<chrono::NaiveDate>, Option<chrono::NaiveDate>)> = sqlx::query_as(
                "SELECT unit_price_base, is_active, expires_at, deleted_at::date FROM supplier_item_prices \
                 WHERE id = $1 AND tenant_id = $2 AND inventory_item_id = $3",
            )
            .bind(qid).bind(tenant_id).bind(ln.inventory_item_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
            match qrow {
                Some((price, active, exp, del)) if active && del.is_none() && exp.is_none_or(|d| d >= today) => {
                    selected_active = Some(price);
                }
                _ => inactive_quote = true,
            }
        }
        let pref_quote: Option<(Decimal,)> = if let Some(ps) = pref_sup {
            sqlx::query_as(
                "SELECT unit_price_base FROM supplier_item_prices \
                 WHERE tenant_id = $1 AND inventory_item_id = $2 AND supplier_id = $3 \
                   AND deleted_at IS NULL AND is_active = TRUE AND (expires_at IS NULL OR expires_at >= $4) \
                 ORDER BY quoted_at DESC, created_at DESC LIMIT 1",
            )
            .bind(tenant_id).bind(ln.inventory_item_id).bind(ps).bind(today)
            .fetch_optional(&mut **tx).await.map_err(map_db_err)?
        } else { None };
        let (active_cost, active_src) = resolve_plan_line_unit_cost(ov_cost, selected_active, pref_quote.map(|p| p.0), ref_cost);

        let mut cands = Vec::new();
        if kind != ComponentKind::SubRecipe {
            let sq_rows: Vec<(String, Decimal, Option<Decimal>, Decimal)> = sqlx::query_as(
                "SELECT sup.name, sip.unit_price_base, sip.moq_pack_qty, sip.pack_size_base_qty \
                 FROM supplier_item_prices sip \
                 JOIN suppliers sup ON sup.id = sip.supplier_id AND sup.tenant_id = sip.tenant_id \
                 WHERE sip.tenant_id = $1 AND sip.inventory_item_id = $2 AND sip.deleted_at IS NULL \
                   AND sip.is_active = TRUE AND (sip.expires_at IS NULL OR sip.expires_at >= $3)",
            )
            .bind(tenant_id).bind(ln.inventory_item_id).bind(today).fetch_all(&mut **tx).await.map_err(map_db_err)?;
            for (sname, uprice, moq, psize) in sq_rows {
                cands.push(PlanCandidatePrice {
                    source_label: format!("Quote {sname}"), supplier_name: Some(sname),
                    item_code: sku.clone(), item_name: name.clone(), unit_cost: uprice, moq_pack_qty: moq,
                    pack_size_base_qty: Some(psize), quality_tier: None, is_substitution: false,
                });
            }
            let po_mm: (Option<Decimal>, Option<Decimal>) = sqlx::query_as(
                "SELECT MIN(poi.actual_total_cost / poi.qty_base_received), MAX(poi.actual_total_cost / poi.qty_base_received) \
                 FROM purchase_order_items poi JOIN purchase_orders po ON po.id = poi.purchase_order_id AND po.tenant_id = poi.tenant_id \
                 WHERE poi.tenant_id = $1 AND poi.inventory_item_id = $2 AND poi.deleted_at IS NULL \
                   AND po.deleted_at IS NULL AND po.purchase_date >= $3 AND poi.qty_base_received > 0",
            )
            .bind(tenant_id).bind(ln.inventory_item_id).bind(cutoff).fetch_one(&mut **tx).await.map_err(map_db_err)?;
            if let Some(mn) = po_mm.0 {
                cands.push(PlanCandidatePrice { source_label: "PO Min".to_owned(), supplier_name: None, item_code: sku.clone(), item_name: name.clone(), unit_cost: mn, moq_pack_qty: None, pack_size_base_qty: None, quality_tier: None, is_substitution: false });
            }
            if let Some(mx) = po_mm.1 {
                cands.push(PlanCandidatePrice { source_label: "PO Max".to_owned(), supplier_name: None, item_code: sku.clone(), item_name: name.clone(), unit_cost: mx, moq_pack_qty: None, pack_size_base_qty: None, quality_tier: None, is_substitution: false });
            }
            let disable_sub = ln.disable_substitution.unwrap_or(false);
            if disable_sub && ln.substitution_group_id.is_some() {
                return Err(AppError::validation(
                    "disable_substitution",
                    "Tidak dapat mengunci 'Tanpa Substitusi' sekaligus memilih grup substitusi",
                ));
            }
            if let Some(sg_id) = resolve_effective_substitution_group(item_sg, ln.substitution_group_id, disable_sub) {
                let sibs = fetch_group_siblings_with_ratio(tx, tenant_id, ln.inventory_item_id, sg_id).await?;
                for sib in sibs {
                    let Some((factor, unit_norm_ref)) = convert_unit_cost(sib.reference_unit_cost, sib.base_unit_id, base_uid, &conv_map) else {
                        skipped.push(format!("{sku} -> {}: tanpa konversi {} -> {}", sib.sku_code, sib.base_unit_code, base_ucode));
                        continue;
                    };
                    let norm_ref = apply_substitution_ratio(unit_norm_ref, sib.sibling_ratio, sib.target_ratio)
                        .unwrap_or(unit_norm_ref);
                    cands.push(PlanCandidatePrice {
                        source_label: format!("Sub {}", sib.name), supplier_name: None, item_code: sib.sku_code.clone(), item_name: sib.name.clone(),
                        unit_cost: norm_ref, moq_pack_qty: None, pack_size_base_qty: None,
                        quality_tier: Some(sib.quality_tier.clone()), is_substitution: true,
                    });
                    let sib_q: Vec<(String, Decimal, Option<Decimal>, Decimal)> = sqlx::query_as(
                        "SELECT sup.name, sip.unit_price_base, sip.moq_pack_qty, sip.pack_size_base_qty \
                         FROM supplier_item_prices sip \
                         JOIN suppliers sup ON sup.id = sip.supplier_id AND sup.tenant_id = sip.tenant_id \
                         WHERE sip.tenant_id = $1 AND sip.inventory_item_id = $2 AND sip.deleted_at IS NULL \
                           AND sip.is_active = TRUE AND (sip.expires_at IS NULL OR sip.expires_at >= $3)",
                    )
                    .bind(tenant_id).bind(sib.inventory_item_id).bind(today).fetch_all(&mut **tx).await.map_err(map_db_err)?;
                    for (sn, up, mq, ps) in sib_q {
                        let eff_q = apply_substitution_ratio(up / factor, sib.sibling_ratio, sib.target_ratio)
                            .unwrap_or(up / factor);
                        cands.push(PlanCandidatePrice {
                            source_label: format!("Sub {} ({sn})", sib.name), supplier_name: Some(sn), item_code: sib.sku_code.clone(),
                            item_name: sib.name.clone(), unit_cost: eff_q, moq_pack_qty: mq,
                            pack_size_base_qty: Some(ps), quality_tier: Some(sib.quality_tier.clone()), is_substitution: true,
                        });
                    }
                }
            }
        }
        plan_lines.push(PlanLineInput {
            item_code: sku, item_name: name, kind, qty_per_recipe: qty, weight_grams_per_unit: w,
            weight_is_estimated: w_est, scale_with_multiplier: ln.scales_with_yield.unwrap_or(true),
            sub_recipe: sub_spec, sub_recipe_bake_loss_pct: sub_loss, active_unit_cost: active_cost,
            active_source: active_src, candidates: cands, missing_cost_reason: None, inactive_selected_quote: inactive_quote,
        });
    }

    let bm_pct = parse_opt_dec("benchmark_margin_pct", req.benchmark_margin_pct.as_deref())?.unwrap_or(tenant_bm.0);
    let channels = load_active_channels(tx, tenant_id).await?;
    let sim_in = PlanSimulationInput {
        sku_code: req.sku_code.unwrap_or_else(|| "PLAN-DRAFT".to_owned()),
        default_recipe_multiplier: parse_pos_dec("recipe_multiplier", req.recipe_multiplier.as_deref().unwrap_or("1"))?,
        default_yield_qty: parse_pos_dec("expected_yield_qty", req.expected_yield_qty.as_deref().unwrap_or("1"))?,
        bake_loss_pct: parse_non_neg_dec("bake_loss_pct", req.bake_loss_pct.as_deref().unwrap_or("0"))?,
        selling_price_low: parse_non_neg_dec("selling_price_low", req.selling_price_low.as_deref().unwrap_or("0"))?,
        selling_price_high: parse_non_neg_dec("selling_price_high", req.selling_price_high.as_deref().unwrap_or("0"))?,
        overheads: OverheadPercentages {
            labor_low: parse_non_neg_dec("labor_low_pct", req.labor_low_pct.as_deref().unwrap_or("20"))? / hundred,
            labor_high: parse_non_neg_dec("labor_high_pct", req.labor_high_pct.as_deref().unwrap_or("30"))? / hundred,
            ops_low: parse_non_neg_dec("ops_low_pct", req.ops_low_pct.as_deref().unwrap_or("10"))? / hundred,
            ops_high: parse_non_neg_dec("ops_high_pct", req.ops_high_pct.as_deref().unwrap_or("20"))? / hundred,
            risk: parse_non_neg_dec("risk_pct", req.risk_pct.as_deref().unwrap_or("5"))? / hundred,
            profit_low: parse_non_neg_dec("profit_low_pct", req.profit_low_pct.as_deref().unwrap_or("30"))? / hundred,
            profit_high: parse_non_neg_dec("profit_high_pct", req.profit_high_pct.as_deref().unwrap_or("50"))? / hundred,
            benchmark_margin: bm_pct / hundred,
        },
        avg_order_qty: req.avg_order_qty.unwrap_or(1).max(1),
        lines: plan_lines,
        skipped_candidate_warnings: skipped,
        channels,
    };
    simulate_product_plan(&sim_in).map_err(|e| AppError::validation("simulation", e.to_string()))
}
