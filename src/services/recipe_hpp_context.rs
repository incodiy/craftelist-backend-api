//! Read-only HPP Simulator context loader (`GET /api/v1/recipes/{id}/hpp-context`).
//! Surfaces active variants, ALL M:N pivot substitution groups (per ingredient),
//! active supplier quotes, and 180d PO min/max costs with zero N+1 queries.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use craftelist_core::apply_substitution_ratio;
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::item_substitution_service::{
    fetch_group_siblings_with_ratio, list_memberships_for_items,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::supplier_price_service::{convert_unit_cost, load_unit_conversions_map};

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RecipeHppVariantOptionDto {
    pub id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub selling_price: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RecipeHppQuoteOptionDto {
    pub id: Uuid,
    pub supplier_id: Uuid,
    pub supplier_name: String,
    pub pack_size_base_qty: String,
    pub pack_price: String,
    pub unit_price_base: String,
    pub is_preferred: bool,
    pub lead_time_days: Option<i32>,
    pub moq_pack_qty: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RecipeHppSubCandidateDto {
    pub substitution_group_id: Uuid,
    pub substitution_group_code: String,
    pub substitution_group_name: String,
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub base_unit_code: String,
    pub quality_tier: String,
    pub substitution_ratio: String,
    pub reference_unit_cost: String,
    pub effective_unit_cost: String,
    pub best_quote_unit_cost: Option<String>,
    pub best_supplier_name: Option<String>,
    pub compatibility_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RecipeHppIngredientContextDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub unit_code: String,
    pub reference_unit_cost: String,
    pub qty_per_base_recipe: String,
    pub scales_with_yield: bool,
    pub is_packaging: bool,
    pub substitution_candidates: Vec<RecipeHppSubCandidateDto>,
    pub supplier_quotes: Vec<RecipeHppQuoteOptionDto>,
    pub po_min_unit_cost: Option<String>,
    pub po_max_unit_cost: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RecipeHppContextDto {
    pub recipe_id: Uuid,
    pub recipe_name: String,
    pub version: i32,
    pub is_active: bool,
    pub output_inventory_item_id: Uuid,
    pub output_item_sku: String,
    pub output_item_name: String,
    pub output_item_type: String,
    pub output_unit_code: String,
    pub base_recipe_multiplier: String,
    pub expected_yield_qty: String,
    pub bake_loss_pct: String,
    pub estimated_prep_minutes: i32,
    pub labor_low_pct: String,
    pub labor_high_pct: String,
    pub ops_low_pct: String,
    pub ops_high_pct: String,
    pub risk_pct: String,
    pub profit_low_pct: String,
    pub profit_high_pct: String,
    pub benchmark_margin_pct: String,
    pub can_read_bep_defaults: bool,
    pub variants: Vec<RecipeHppVariantOptionDto>,
    pub ingredients: Vec<RecipeHppIngredientContextDto>,
}

#[derive(sqlx::FromRow)]
struct RecipeHdr {
    id: Uuid,
    name: String,
    version: i32,
    is_active: bool,
    output_inventory_item_id: Uuid,
    output_item_sku: String,
    output_item_name: String,
    output_item_type: String,
    output_unit_code: String,
    base_recipe_multiplier: Decimal,
    expected_yield_qty: Decimal,
    bake_loss_pct: Decimal,
    estimated_prep_minutes: i32,
    labor_low_pct: Decimal,
    labor_high_pct: Decimal,
    ops_low_pct: Decimal,
    ops_high_pct: Decimal,
    risk_pct: Decimal,
    profit_low_pct: Decimal,
    profit_high_pct: Decimal,
}

#[derive(sqlx::FromRow)]
struct IngRow {
    inventory_item_id: Uuid,
    sku_code: String,
    item_name: String,
    item_type: String,
    base_unit_id: Uuid,
    unit_code: String,
    reference_unit_cost: Decimal,
    preferred_supplier_id: Option<Uuid>,
    qty_per_base_recipe: Decimal,
    scales_with_yield: bool,
    is_packaging: bool,
    ri_sg_id: Option<Uuid>,
    ii_sg_id: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct QuoteDbRow {
    id: Uuid,
    inventory_item_id: Uuid,
    supplier_id: Uuid,
    supplier_name: String,
    pack_size_base_qty: Decimal,
    pack_price: Decimal,
    unit_price_base: Decimal,
    lead_time_days: Option<i32>,
    moq_pack_qty: Option<Decimal>,
}

fn norm(v: Decimal) -> String {
    v.normalize().to_string()
}

pub async fn get_recipe_hpp_context_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    can_read_bep_defaults: bool,
    lookback_days: i32,
) -> AppResult<RecipeHppContextDto> {
    let hdr: Option<RecipeHdr> = sqlx::query_as(
        "SELECT r.id, r.name, r.version, r.is_active, r.output_inventory_item_id, \
                ii.sku_code AS output_item_sku, ii.name AS output_item_name, \
                ii.item_type::text AS output_item_type, u.code AS output_unit_code, \
                r.base_recipe_multiplier, r.expected_yield_qty, r.bake_loss_pct, \
                r.estimated_prep_minutes, r.labor_low_pct, r.labor_high_pct, \
                r.ops_low_pct, r.ops_high_pct, r.risk_pct, r.profit_low_pct, r.profit_high_pct \
         FROM recipes r \
         JOIN inventory_items ii ON ii.id = r.output_inventory_item_id AND ii.tenant_id = r.tenant_id \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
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

    let (bm_pct,): (Decimal,) = sqlx::query_as(
        "SELECT default_benchmark_margin_pct FROM tenants WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let var_rows: Vec<(Uuid, String, String, Decimal)> = sqlx::query_as(
        "SELECT id, sku_code, name, selling_price FROM product_variants \
         WHERE tenant_id = $1 AND linked_inventory_item_id = $2 \
           AND is_active = TRUE AND deleted_at IS NULL \
         ORDER BY created_at ASC",
    )
    .bind(tenant_id)
    .bind(h.output_inventory_item_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let variants = var_rows
        .into_iter()
        .map(|(id, sku_code, name, selling_price)| RecipeHppVariantOptionDto {
            id,
            sku_code,
            name,
            selling_price: norm(selling_price),
        })
        .collect();

    let ings: Vec<IngRow> = sqlx::query_as(
        "SELECT ri.inventory_item_id, ii.sku_code, ii.name AS item_name, \
                ii.item_type::text AS item_type, ii.base_unit_id, bu.code AS unit_code, \
                ii.reference_unit_cost, ii.preferred_supplier_id, ri.qty_per_base_recipe, \
                ri.scales_with_yield, ri.is_packaging, ri.substitution_group_id AS ri_sg_id, \
                ii.substitution_group_id AS ii_sg_id \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.tenant_id = ri.tenant_id AND ii.deleted_at IS NULL \
         JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
         WHERE ri.tenant_id = $1 AND ri.recipe_id = $2 AND ri.deleted_at IS NULL \
         ORDER BY ri.created_at ASC, ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let item_ids: Vec<Uuid> = ings.iter().map(|i| i.inventory_item_id).collect();
    let memberships = list_memberships_for_items(tx, tenant_id, &item_ids).await?;
    let conv_map = load_unit_conversions_map(tx, tenant_id).await?;
    let today = Utc::now().date_naive();
    let cutoff = today - chrono::Duration::days(i64::from(lookback_days.clamp(7, 365)));

    let mut extra_item_ids: HashSet<Uuid> = item_ids.iter().copied().collect();
    let mut sg_cache: HashMap<Uuid, (String, String)> = HashMap::new();
    let mut ing_groups: Vec<Vec<Uuid>> = Vec::with_capacity(ings.len());

    for ing in &ings {
        let mut gids = Vec::new();
        if let Some(ms) = memberships.get(&ing.inventory_item_id) {
            for m in ms {
                sg_cache.entry(m.substitution_group_id).or_insert((m.code.clone(), m.name.clone()));
                if !gids.contains(&m.substitution_group_id) {
                    gids.push(m.substitution_group_id);
                }
            }
        }
        for opt in [ing.ri_sg_id, ing.ii_sg_id].into_iter().flatten() {
            if !gids.contains(&opt) {
                gids.push(opt);
            }
        }
        ing_groups.push(gids);
    }

    let missing_sgs: Vec<Uuid> = ing_groups
        .iter()
        .flatten()
        .copied()
        .filter(|id| !sg_cache.contains_key(id))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !missing_sgs.is_empty() {
        let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT id, code, name FROM substitution_groups \
             WHERE tenant_id = $1 AND id = ANY($2) AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(&missing_sgs)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;
        for (id, code, name) in rows {
            sg_cache.insert(id, (code, name));
        }
    }

    // Gather all substitution siblings across ALL M:N groups per ingredient.
    let mut sibs_by_item_group = HashMap::new();
    for (ing, gids) in ings.iter().zip(ing_groups.iter()) {
        for &sg_id in gids {
            if !sg_cache.contains_key(&sg_id) {
                continue;
            }
            let sibs = fetch_group_siblings_with_ratio(tx, tenant_id, ing.inventory_item_id, sg_id).await?;
            for s in &sibs {
                extra_item_ids.insert(s.inventory_item_id);
            }
            sibs_by_item_group.insert((ing.inventory_item_id, sg_id), sibs);
        }
    }

    let all_ids: Vec<Uuid> = extra_item_ids.into_iter().collect();
    let mut quotes_by_item: HashMap<Uuid, Vec<QuoteDbRow>> = HashMap::new();
    if !all_ids.is_empty() {
        let qrows: Vec<QuoteDbRow> = sqlx::query_as(
            "SELECT sip.id, sip.inventory_item_id, sip.supplier_id, sup.name AS supplier_name, \
                    sip.pack_size_base_qty, sip.pack_price, sip.unit_price_base, \
                    sip.lead_time_days, sip.moq_pack_qty \
             FROM supplier_item_prices sip \
             JOIN suppliers sup ON sup.id = sip.supplier_id AND sup.tenant_id = sip.tenant_id \
             WHERE sip.tenant_id = $1 AND sip.inventory_item_id = ANY($2) \
               AND sip.deleted_at IS NULL AND sip.is_active = TRUE \
               AND (sip.expires_at IS NULL OR sip.expires_at >= $3) \
             ORDER BY sip.unit_price_base ASC, sip.quoted_at DESC",
        )
        .bind(tenant_id)
        .bind(&all_ids)
        .bind(today)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;
        for qr in qrows {
            quotes_by_item.entry(qr.inventory_item_id).or_default().push(qr);
        }
    }

    let mut po_mm_by_item: HashMap<Uuid, (Option<Decimal>, Option<Decimal>)> = HashMap::new();
    if !item_ids.is_empty() {
        let rows: Vec<(Uuid, Option<Decimal>, Option<Decimal>)> = sqlx::query_as(
            "SELECT poi.inventory_item_id, \
                    MIN(poi.actual_total_cost / poi.qty_base_received), \
                    MAX(poi.actual_total_cost / poi.qty_base_received) \
             FROM purchase_order_items poi \
             JOIN purchase_orders po ON po.id = poi.purchase_order_id AND po.tenant_id = poi.tenant_id \
             WHERE poi.tenant_id = $1 AND poi.inventory_item_id = ANY($2) \
               AND poi.deleted_at IS NULL AND po.deleted_at IS NULL \
               AND po.purchase_date >= $3 AND poi.qty_base_received > 0 \
             GROUP BY poi.inventory_item_id",
        )
        .bind(tenant_id)
        .bind(&item_ids)
        .bind(cutoff)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;
        for (iid, mn, mx) in rows {
            po_mm_by_item.insert(iid, (mn, mx));
        }
    }

    let mut out_ings = Vec::with_capacity(ings.len());
    for (ing, gids) in ings.into_iter().zip(ing_groups.into_iter()) {
        let mut sub_candidates = Vec::new();
        for sg_id in gids {
            let Some((sg_code, sg_name)) = sg_cache.get(&sg_id) else {
                continue;
            };
            let Some(sibs) = sibs_by_item_group.get(&(ing.inventory_item_id, sg_id)) else {
                continue;
            };
            for sib in sibs {
                let Some((factor, unit_norm_ref)) = convert_unit_cost(
                    sib.reference_unit_cost, sib.base_unit_id, ing.base_unit_id, &conv_map,
                ) else {
                    continue;
                };
                let eff_ref = apply_substitution_ratio(unit_norm_ref, sib.sibling_ratio, sib.target_ratio)
                    .unwrap_or(unit_norm_ref);
                let best_q = quotes_by_item
                    .get(&sib.inventory_item_id)
                    .and_then(|qs| qs.first())
                    .map(|q| {
                        let eff = apply_substitution_ratio(q.unit_price_base / factor, sib.sibling_ratio, sib.target_ratio)
                            .unwrap_or(q.unit_price_base / factor);
                        (norm(eff), q.supplier_name.clone())
                    });
                let eff_ratio = if sib.target_ratio.is_zero() {
                    sib.sibling_ratio
                } else {
                    (sib.sibling_ratio / sib.target_ratio).round_dp(4)
                };
                sub_candidates.push(RecipeHppSubCandidateDto {
                    substitution_group_id: sg_id,
                    substitution_group_code: sg_code.clone(),
                    substitution_group_name: sg_name.clone(),
                    inventory_item_id: sib.inventory_item_id,
                    sku_code: sib.sku_code.clone(),
                    name: sib.name.clone(),
                    base_unit_code: sib.base_unit_code.clone(),
                    quality_tier: sib.quality_tier.clone(),
                    substitution_ratio: norm(eff_ratio),
                    reference_unit_cost: norm(unit_norm_ref),
                    effective_unit_cost: norm(eff_ref),
                    best_quote_unit_cost: best_q.as_ref().map(|x| x.0.clone()),
                    best_supplier_name: best_q.map(|x| x.1),
                    compatibility_note: sib.compatibility_note.clone(),
                });
            }
        }
        let supplier_quotes = quotes_by_item
            .remove(&ing.inventory_item_id)
            .unwrap_or_default()
            .into_iter()
            .map(|q| RecipeHppQuoteOptionDto {
                id: q.id,
                supplier_id: q.supplier_id,
                supplier_name: q.supplier_name,
                pack_size_base_qty: norm(q.pack_size_base_qty),
                pack_price: norm(q.pack_price),
                unit_price_base: norm(q.unit_price_base),
                is_preferred: ing.preferred_supplier_id == Some(q.supplier_id),
                lead_time_days: q.lead_time_days,
                moq_pack_qty: q.moq_pack_qty.map(norm),
            })
            .collect();
        let (po_min, po_max) = po_mm_by_item.get(&ing.inventory_item_id).copied().unwrap_or((None, None));
        out_ings.push(RecipeHppIngredientContextDto {
            inventory_item_id: ing.inventory_item_id,
            sku_code: ing.sku_code,
            item_name: ing.item_name,
            item_type: ing.item_type,
            unit_code: ing.unit_code,
            reference_unit_cost: norm(ing.reference_unit_cost),
            qty_per_base_recipe: norm(ing.qty_per_base_recipe),
            scales_with_yield: ing.scales_with_yield,
            is_packaging: ing.is_packaging,
            substitution_candidates: sub_candidates,
            supplier_quotes,
            po_min_unit_cost: po_min.map(norm),
            po_max_unit_cost: po_max.map(norm),
        });
    }

    Ok(RecipeHppContextDto {
        recipe_id: h.id,
        recipe_name: h.name,
        version: h.version,
        is_active: h.is_active,
        output_inventory_item_id: h.output_inventory_item_id,
        output_item_sku: h.output_item_sku,
        output_item_name: h.output_item_name,
        output_item_type: h.output_item_type,
        output_unit_code: h.output_unit_code,
        base_recipe_multiplier: norm(h.base_recipe_multiplier),
        expected_yield_qty: norm(h.expected_yield_qty),
        bake_loss_pct: norm(h.bake_loss_pct),
        estimated_prep_minutes: h.estimated_prep_minutes,
        labor_low_pct: norm(h.labor_low_pct),
        labor_high_pct: norm(h.labor_high_pct),
        ops_low_pct: norm(h.ops_low_pct),
        ops_high_pct: norm(h.ops_high_pct),
        risk_pct: norm(h.risk_pct),
        profit_low_pct: norm(h.profit_low_pct),
        profit_high_pct: norm(h.profit_high_pct),
        benchmark_margin_pct: norm(bm_pct),
        can_read_bep_defaults,
        variants,
        ingredients: out_ings,
    })
}
