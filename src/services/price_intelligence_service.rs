//! 3-layer price intelligence aggregation (`OWNER`-only):
//! (1) reference_unit_cost, (2) PO history within lookback_days, (3) active supplier quotes
//! plus substitution-group siblings normalized via `unit_conversions`.

use chrono::{NaiveDate, Utc};
use craftelist_core::{apply_substitution_ratio, round_scale4};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::item_substitution_service::{
    count_group_members, fetch_group_siblings_with_ratio, resolve_effective_substitution_group,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::supplier_price_service::{
    convert_unit_cost, list_in_tx, load_unit_conversions_map,
};
use crate::services::supplier_price_types::{
    ItemPriceIntelligenceDto, PoPriceStatsDto, SubstitutionAlternativeDto,
};

type ItemIntelRow = (
    Uuid,
    String,
    String,
    Uuid,
    String,
    Decimal,
    Option<Uuid>,
    Option<String>,
    Option<Uuid>,
    Option<String>,
    Option<String>,
);

pub struct PriceIntelParams {
    pub lookback_days: i32,
    pub substitution_group_id: Option<Uuid>,
    pub disable_substitution: bool,
    pub batch_qty: Option<Decimal>,
}

pub async fn get_item_price_intelligence_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
    params: PriceIntelParams,
) -> AppResult<ItemPriceIntelligenceDto> {
    let lb = params.lookback_days.clamp(7, 365);
    let today = Utc::now().date_naive();
    let cutoff = today - chrono::Duration::days(i64::from(lb));
    let item: Option<ItemIntelRow> =
        sqlx::query_as(
            "SELECT ii.id, ii.sku_code, ii.name, ii.base_unit_id, bu.code, ii.reference_unit_cost, \
                    ii.preferred_supplier_id, ps.name, ii.substitution_group_id, sg.code, sg.name \
             FROM inventory_items ii \
             JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
             LEFT JOIN suppliers ps ON ps.id = ii.preferred_supplier_id AND ps.tenant_id = ii.tenant_id AND ps.deleted_at IS NULL \
             LEFT JOIN substitution_groups sg ON sg.id = ii.substitution_group_id AND sg.tenant_id = ii.tenant_id AND sg.deleted_at IS NULL \
             WHERE ii.id = $1 AND ii.tenant_id = $2 AND ii.deleted_at IS NULL",
        )
        .bind(item_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some(it) = item else {
        return Err(AppError::NotFound("Item persediaan tidak ditemukan".to_owned()));
    };

    let po_agg: (i64, Option<Decimal>, Option<Decimal>, Option<Decimal>) = sqlx::query_as(
        "SELECT COUNT(*), MIN(poi.actual_total_cost / poi.qty_base_received), \
                MAX(poi.actual_total_cost / poi.qty_base_received), \
                AVG(poi.actual_total_cost / poi.qty_base_received) \
         FROM purchase_order_items poi \
         JOIN purchase_orders po ON po.id = poi.purchase_order_id AND po.tenant_id = poi.tenant_id \
         WHERE poi.tenant_id = $1 AND poi.inventory_item_id = $2 AND poi.deleted_at IS NULL \
           AND po.deleted_at IS NULL AND po.purchase_date >= $3 AND poi.qty_base_received > 0",
    )
    .bind(tenant_id).bind(item_id).bind(cutoff).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let latest_po: Option<(Decimal, NaiveDate, String)> = sqlx::query_as(
        "SELECT (poi.actual_total_cost / poi.qty_base_received), po.purchase_date, s.name \
         FROM purchase_order_items poi \
         JOIN purchase_orders po ON po.id = poi.purchase_order_id AND po.tenant_id = poi.tenant_id \
         JOIN suppliers s ON s.id = po.supplier_id AND s.tenant_id = po.tenant_id \
         WHERE poi.tenant_id = $1 AND poi.inventory_item_id = $2 AND poi.deleted_at IS NULL \
           AND po.deleted_at IS NULL AND po.purchase_date >= $3 AND poi.qty_base_received > 0 \
         ORDER BY po.purchase_date DESC, po.created_at DESC LIMIT 1",
    )
    .bind(tenant_id).bind(item_id).bind(cutoff).fetch_optional(&mut **tx).await.map_err(map_db_err)?;

    let (quotes, _) = list_in_tx(tx, tenant_id, None, Some(item_id), false, 1, 100).await?;
    let conv_map = load_unit_conversions_map(tx, tenant_id).await?;
    let mut alts = Vec::new();
    let mut skipped = Vec::new();

    let eff_sg_id = resolve_effective_substitution_group(
        it.8,
        params.substitution_group_id,
        params.disable_substitution,
    );
    let mut eff_sg_code: Option<String> = None;
    let mut eff_sg_name: Option<String> = None;
    let mut member_count: i64 = 0;

    if let Some(sg_id) = eff_sg_id {
        let sg_meta: Option<(String, String)> = sqlx::query_as(
            "SELECT code, name FROM substitution_groups WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(sg_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if let Some((code, name)) = sg_meta {
            eff_sg_code = Some(code);
            eff_sg_name = Some(name);
            member_count = count_group_members(tx, tenant_id, sg_id).await?;
            let sibs = fetch_group_siblings_with_ratio(tx, tenant_id, item_id, sg_id).await?;
            for s in sibs {
                let Some((factor, unit_norm_ref)) = convert_unit_cost(s.reference_unit_cost, s.base_unit_id, it.3, &conv_map) else {
                    skipped.push(format!("{} ({}): tidak ada konversi satuan {} -> {}", s.sku_code, s.name, s.base_unit_code, it.4));
                    continue;
                };
                let norm_ref = apply_substitution_ratio(unit_norm_ref, s.sibling_ratio, s.target_ratio)
                    .unwrap_or(unit_norm_ref);
                let best_q: Option<(Uuid, Decimal, String, Option<Decimal>, Decimal)> = sqlx::query_as(
                    "SELECT sip.id, sip.unit_price_base, sup.name, sip.moq_pack_qty, sip.pack_size_base_qty \
                     FROM supplier_item_prices sip \
                     JOIN suppliers sup ON sup.id = sip.supplier_id AND sup.tenant_id = sip.tenant_id \
                     WHERE sip.tenant_id = $1 AND sip.inventory_item_id = $2 AND sip.deleted_at IS NULL \
                       AND sip.is_active = TRUE AND (sip.expires_at IS NULL OR sip.expires_at >= $3) \
                     ORDER BY sip.unit_price_base ASC LIMIT 1",
                )
                .bind(tenant_id).bind(s.inventory_item_id).bind(today).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
                let best_moq_exceeds = match (best_q.as_ref(), params.batch_qty) {
                    (Some(q), Some(bq)) if bq > Decimal::ZERO => q
                        .3
                        .is_some_and(|mq| mq * q.4 > bq),
                    _ => false,
                };
                let best_quote_cost = best_q.as_ref().map(|q| {
                    let per_target_u = q.1 / factor;
                    let eff = apply_substitution_ratio(per_target_u, s.sibling_ratio, s.target_ratio)
                        .unwrap_or(per_target_u);
                    round_scale4(eff).normalize().to_string()
                });
                alts.push(SubstitutionAlternativeDto {
                    inventory_item_id: s.inventory_item_id,
                    sku_code: s.sku_code,
                    name: s.name,
                    base_unit_id: s.base_unit_id,
                    base_unit_code: s.base_unit_code,
                    conversion_factor_to_target: factor.normalize().to_string(),
                    substitution_ratio: s.sibling_ratio.normalize().to_string(),
                    quality_tier: s.quality_tier,
                    compatibility_note: s.compatibility_note,
                    normalized_reference_cost: norm_ref.normalize().to_string(),
                    best_supplier_quote_cost: best_quote_cost,
                    best_supplier_name: best_q.as_ref().map(|q| q.2.clone()),
                    best_quote_id: best_q.as_ref().map(|q| q.0),
                    best_moq_pack_qty: best_q.and_then(|q| q.3.map(|m| m.normalize().to_string())),
                    best_moq_exceeds_batch: best_moq_exceeds,
                });
            }
        }
    }

    Ok(ItemPriceIntelligenceDto {
        inventory_item_id: it.0,
        sku_code: it.1,
        name: it.2,
        base_unit_id: it.3,
        base_unit_code: it.4,
        reference_unit_cost: it.5.normalize().to_string(),
        preferred_supplier_id: it.6,
        preferred_supplier_name: it.7,
        substitution_group_id: it.8,
        substitution_group_code: it.9,
        substitution_group_name: it.10,
        effective_substitution_group_id: eff_sg_id,
        effective_substitution_group_code: eff_sg_code,
        effective_substitution_group_name: eff_sg_name,
        disable_substitution: params.disable_substitution,
        group_member_count: member_count,
        po_history: PoPriceStatsDto {
            lookback_days: lb,
            po_sample_count: po_agg.0,
            latest_po_unit_cost: latest_po.as_ref().map(|x| round_scale4(x.0).normalize().to_string()),
            latest_po_date: latest_po.as_ref().map(|x| x.1),
            latest_supplier_name: latest_po.as_ref().map(|x| x.2.clone()),
            min_po_unit_cost: po_agg.1.map(|v| round_scale4(v).normalize().to_string()),
            max_po_unit_cost: po_agg.2.map(|v| round_scale4(v).normalize().to_string()),
            avg_po_unit_cost: po_agg.3.map(|v| round_scale4(v).normalize().to_string()),
        },
        supplier_quotes: quotes,
        substitution_alternatives: alts,
        skipped_candidate_warnings: skipped,
    })
}
