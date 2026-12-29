//! 3-layer price intelligence aggregation (`OWNER`-only):
//! (1) reference_unit_cost, (2) PO history within lookback_days, (3) active supplier quotes
//! plus substitution-group siblings normalized via `unit_conversions`.

use chrono::{NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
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
);

pub async fn get_item_price_intelligence_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
    lookback_days: i32,
) -> AppResult<ItemPriceIntelligenceDto> {
    let lb = lookback_days.clamp(7, 365);
    let today = Utc::now().date_naive();
    let cutoff = today - chrono::Duration::days(i64::from(lb));
    let item: Option<ItemIntelRow> =
        sqlx::query_as(
            "SELECT ii.id, ii.sku_code, ii.name, ii.base_unit_id, bu.code, ii.reference_unit_cost, \
                    ii.preferred_supplier_id, ps.name, ii.substitution_group_id, sg.code \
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

    if let Some(sg_id) = it.8 {
        let sibs: Vec<(Uuid, String, String, Uuid, String, Decimal)> = sqlx::query_as(
            "SELECT ii.id, ii.sku_code, ii.name, ii.base_unit_id, bu.code, ii.reference_unit_cost \
             FROM inventory_items ii \
             JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
             WHERE ii.tenant_id = $1 AND ii.substitution_group_id = $2 AND ii.id <> $3 AND ii.deleted_at IS NULL \
             ORDER BY ii.sku_code ASC",
        )
        .bind(tenant_id).bind(sg_id).bind(item_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
        for s in sibs {
            let Some((factor, norm_ref)) = convert_unit_cost(s.5, s.3, it.3, &conv_map) else {
                skipped.push(format!("{} ({}): tidak ada konversi satuan {} -> {}", s.1, s.2, s.4, it.4));
                continue;
            };
            let best_q: Option<(Uuid, Decimal, String, Option<Decimal>)> = sqlx::query_as(
                "SELECT sip.id, sip.unit_price_base, sup.name, sip.moq_pack_qty \
                 FROM supplier_item_prices sip \
                 JOIN suppliers sup ON sup.id = sip.supplier_id AND sup.tenant_id = sip.tenant_id \
                 WHERE sip.tenant_id = $1 AND sip.inventory_item_id = $2 AND sip.deleted_at IS NULL \
                   AND sip.is_active = TRUE AND (sip.expires_at IS NULL OR sip.expires_at >= $3) \
                 ORDER BY sip.unit_price_base ASC LIMIT 1",
            )
            .bind(tenant_id).bind(s.0).bind(today).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
            alts.push(SubstitutionAlternativeDto {
                inventory_item_id: s.0,
                sku_code: s.1,
                name: s.2,
                base_unit_id: s.3,
                base_unit_code: s.4,
                conversion_factor_to_target: factor.normalize().to_string(),
                normalized_reference_cost: norm_ref.normalize().to_string(),
                best_supplier_quote_cost: best_q.as_ref().map(|q| round_scale4(q.1 / factor).normalize().to_string()),
                best_supplier_name: best_q.as_ref().map(|q| q.2.clone()),
                best_quote_id: best_q.as_ref().map(|q| q.0),
                best_moq_pack_qty: best_q.and_then(|q| q.3.map(|m| m.normalize().to_string())),
            });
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
