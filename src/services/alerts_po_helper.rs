//! Helper for `PO_MATERIAL_SHORTAGE` alerts enriched with SKU, unit, and thumbnail (`Enh-24`).

use std::collections::HashMap;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::alerts_service::InventoryAlertItemDto;
use crate::services::inventory_fefo_service::expand_recipe_demand_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

fn fmt_clean_dec(v: Decimal) -> String {
    v.normalize().to_string()
}

pub async fn collect_po_shortage_alerts_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    local_today: NaiveDate,
) -> AppResult<Vec<InventoryAlertItemDto>> {
    let po_rows: Vec<(Uuid, Decimal)> = sqlx::query_as(
        "SELECT r.id, SUM(oi.qty * (r.base_recipe_multiplier / r.expected_yield_qty)) \
         FROM orders o \
         JOIN order_items oi ON oi.order_id = o.id AND oi.tenant_id = o.tenant_id \
         JOIN product_variants pv ON pv.id = oi.product_variant_id AND pv.tenant_id = o.tenant_id \
         JOIN recipes r ON r.output_inventory_item_id = pv.linked_inventory_item_id \
            AND r.tenant_id = o.tenant_id AND r.is_active = true AND r.deleted_at IS NULL \
            AND r.expected_yield_qty > 0 \
         WHERE o.tenant_id=$1 AND o.order_type='PRE_ORDER' AND o.status='CONFIRMED' \
           AND ($2::uuid IS NULL OR o.outlet_id = $2) \
           AND o.pickup_date BETWEEN $3 AND ($3::date + 7) \
         GROUP BY r.id",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(local_today)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let empty_sub = HashMap::new();
    let mut po_demand: HashMap<Uuid, (String, Decimal)> = HashMap::new();
    for (rid, mult) in po_rows {
        match expand_recipe_demand_in_tx(tx, tenant_id, rid, mult, &empty_sub).await {
            Ok(dem) => {
                for (iid, (name, qty)) in dem {
                    po_demand
                        .entry(iid)
                        .and_modify(|e| e.1 += qty)
                        .or_insert((name, qty));
                }
            }
            Err(err) => {
                tracing::warn!(%tenant_id, recipe_id=%rid, error=%err, "PO shortage expansion failed")
            }
        }
    }

    let mut out = Vec::new();
    for (iid, (name, req)) in po_demand {
        let avail: (Decimal,) = sqlx::query_as(
            "SELECT COALESCE(SUM(qty_remaining), 0) FROM inventory_lots \
             WHERE tenant_id=$1 AND inventory_item_id=$2 AND deleted_at IS NULL \
               AND qty_remaining > 0 AND ($3::uuid IS NULL OR outlet_id=$3) \
               AND (expiry_date IS NULL OR expiry_date >= $4)",
        )
        .bind(tenant_id)
        .bind(iid)
        .bind(outlet_id)
        .bind(local_today)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if req <= avail.0 {
            continue;
        }
        let meta: Option<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT ii.sku_code, ii.item_type::text, u.code, \
                    COALESCE(pma_item.public_url, pma_prod.public_url) \
             FROM inventory_items ii \
             JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
             LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id AND pma_item.tenant_id = ii.tenant_id \
             LEFT JOIN LATERAL ( \
                 SELECT p.image_asset_id FROM product_variants pv \
                 JOIN products p ON p.id = pv.product_id AND p.tenant_id = pv.tenant_id AND p.deleted_at IS NULL \
                 WHERE pv.tenant_id = ii.tenant_id AND pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
                 ORDER BY pv.created_at ASC LIMIT 1 \
             ) lp ON TRUE \
             LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id AND pma_prod.tenant_id = ii.tenant_id \
             WHERE ii.tenant_id=$1 AND ii.id=$2",
        )
        .bind(tenant_id)
        .bind(iid)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let (sku, itype, ucode, img) = match meta {
            Some((s, t, u, i)) => (Some(s), Some(t), Some(u), i),
            None => (None, None, None, None),
        };
        let ul = ucode.as_deref().unwrap_or("");
        out.push(InventoryAlertItemDto {
            category: "PO_MATERIAL_SHORTAGE".to_owned(),
            severity: "WARN".to_owned(),
            title: name.clone(),
            message: format!(
                "Kebutuhan PO {} {ul}, stok layak pakai {} {ul}",
                fmt_clean_dec(req),
                fmt_clean_dec(avail.0)
            )
            .trim()
            .to_owned(),
            entity_id: iid,
            sku_code: sku,
            item_name: Some(name),
            item_type: itype,
            base_unit_code: ucode,
            image_url: img,
            lot_code: None,
            outlet_name: None,
            current_qty: Some(avail.0.to_string()),
            threshold_qty: Some(req.to_string()),
            expiry_date: None,
            recommended_action: Some(
                "Segera pesan tambahan bahan untuk memenuhi Pre-Order 7 hari ke depan.".to_owned(),
            ),
        });
    }
    Ok(out)
}
