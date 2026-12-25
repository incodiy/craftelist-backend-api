use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use redis::AsyncCommands;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::services::inventory_fefo_service::expand_recipe_demand_in_tx;
use crate::services::recipe_hpp_service::simulate_recipe_hpp_in_tx;
use crate::services::recipe_hpp_types::{map_db_err, HppSimulateInput};
use crate::AppState;

const ALERTS_TTL_SECONDS: u64 = 45;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InventoryAlertItemDto {
    pub category: String,
    pub severity: String,
    pub title: String,
    pub message: String,
    pub entity_id: Uuid,
    pub sku_code: Option<String>,
    pub item_name: Option<String>,
    pub item_type: Option<String>,
    pub base_unit_code: Option<String>,
    pub image_url: Option<String>,
    pub lot_code: Option<String>,
    pub outlet_name: Option<String>,
    pub current_qty: Option<String>,
    pub threshold_qty: Option<String>,
    pub expiry_date: Option<NaiveDate>,
    pub recommended_action: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InventoryAlertsDto {
    pub generated_at: DateTime<Utc>,
    pub alerts: Vec<InventoryAlertItemDto>,
}

type LotAlertRow = (
    Uuid,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<NaiveDate>,
    Decimal,
);
type LowStockRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Option<String>,
    Decimal,
    Decimal,
);
type VariantCheckRow = (Uuid, String, String, Uuid, Decimal, Option<String>);
type PoDemandRow = (Uuid, Decimal);

fn fmt_clean_dec(v: Decimal) -> String {
    v.normalize().to_string()
}

/// Aggregates 6 Wave-1 alert categories with 45s Redis cache (`ADR-017`).
pub async fn get_inventory_alerts_cached(
    st: &AppState,
    tenant_id: Uuid,
    user_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<InventoryAlertsDto> {
    let scope = outlet_id
        .map(|u| u.to_string())
        .unwrap_or_else(|| "all".to_owned());
    let cache_key = format!("craftelist:alerts:v2:{tenant_id}:{scope}");
    let mut conn = st.redis.clone();
    if let Ok(Some(raw)) = conn.get::<_, Option<String>>(&cache_key).await {
        if let Ok(parsed) = serde_json::from_str::<InventoryAlertsDto>(&raw) {
            return Ok(parsed);
        }
    }

    let dto: InventoryAlertsDto =
        with_tenant_tx(&st.pg, tenant_id, user_id, move |mut tx| async move {
            let mut alerts = Vec::new();

            // 1. LOW_STOCK
            let low_rows: Vec<LowStockRow> = sqlx::query_as(
                "SELECT ii.id, ii.sku_code, ii.name, ii.item_type::text, u.code, \
                        COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                        ii.min_stock_alert, \
                        COALESCE(SUM(l.qty_remaining) FILTER ( \
                            WHERE l.deleted_at IS NULL AND l.qty_remaining > 0 \
                              AND (l.expiry_date IS NULL OR l.expiry_date >= CURRENT_DATE) \
                              AND ($2::uuid IS NULL OR l.outlet_id = $2) \
                        ), 0) \
                 FROM inventory_items ii \
                 JOIN units u ON u.id = ii.base_unit_id \
                 LEFT JOIN inventory_lots l ON l.inventory_item_id = ii.id AND l.tenant_id = ii.tenant_id \
                 LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
                 LEFT JOIN LATERAL ( \
                     SELECT p.image_asset_id FROM product_variants pv \
                     JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
                     WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
                     ORDER BY pv.created_at ASC LIMIT 1 \
                 ) lp ON TRUE \
                 LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
                 WHERE ii.tenant_id=$1 AND ii.deleted_at IS NULL AND ii.min_stock_alert > 0 \
                 GROUP BY ii.id, ii.sku_code, ii.name, ii.item_type, u.code, pma_item.public_url, pma_prod.public_url, ii.min_stock_alert \
                 HAVING COALESCE(SUM(l.qty_remaining) FILTER ( \
                            WHERE l.deleted_at IS NULL AND l.qty_remaining > 0 \
                              AND (l.expiry_date IS NULL OR l.expiry_date >= CURRENT_DATE) \
                              AND ($2::uuid IS NULL OR l.outlet_id = $2) \
                        ), 0) < ii.min_stock_alert \
                 LIMIT 50",
            )
            .bind(tenant_id)
            .bind(outlet_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for (id, sku, name, itype, unit_code, img, min_q, avail) in low_rows {
                alerts.push(InventoryAlertItemDto {
                    category: "LOW_STOCK".to_owned(),
                    severity: "WARN".to_owned(),
                    title: name.clone(),
                    message: format!(
                        "Tersisa {} {unit_code} dari batas minimum {} {unit_code}",
                        fmt_clean_dec(avail),
                        fmt_clean_dec(min_q)
                    ),
                    entity_id: id,
                    sku_code: Some(sku),
                    item_name: Some(name),
                    item_type: Some(itype),
                    base_unit_code: Some(unit_code),
                    image_url: img,
                    lot_code: None,
                    outlet_name: None,
                    current_qty: Some(avail.to_string()),
                    threshold_qty: Some(min_q.to_string()),
                    expiry_date: None,
                    recommended_action: Some("Buat pembelian baru agar produksi dan penjualan tidak terhambat.".to_owned()),
                });
            }

            // 2. EXPIRING_SOON (<= 7 days)
            let exp_soon: Vec<LotAlertRow> = sqlx::query_as(
                "SELECT l.id, l.lot_code, ii.sku_code, ii.name, ii.item_type::text, u.code, \
                        COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                        o.name, l.expiry_date, l.qty_remaining \
                 FROM inventory_lots l \
                 JOIN inventory_items ii ON ii.id = l.inventory_item_id \
                 JOIN units u ON u.id = ii.base_unit_id \
                 JOIN outlets o ON o.id = l.outlet_id \
                 LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
                 LEFT JOIN LATERAL ( \
                     SELECT p.image_asset_id FROM product_variants pv \
                     JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
                     WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
                     ORDER BY pv.created_at ASC LIMIT 1 \
                 ) lp ON TRUE \
                 LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
                 WHERE l.tenant_id=$1 AND l.deleted_at IS NULL AND l.qty_remaining > 0 \
                   AND ($2::uuid IS NULL OR l.outlet_id = $2) \
                   AND l.expiry_date BETWEEN CURRENT_DATE AND (CURRENT_DATE + 7) \
                 ORDER BY l.expiry_date ASC LIMIT 50",
            )
            .bind(tenant_id)
            .bind(outlet_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for (id, lot, sku, name, itype, unit_code, img, outlet, exp, qty) in exp_soon {
                alerts.push(InventoryAlertItemDto {
                    category: "EXPIRING_SOON".to_owned(),
                    severity: "WARN".to_owned(),
                    title: name.clone(),
                    message: format!(
                        "Lot {lot} ({} {unit_code}) kedaluwarsa {}",
                        fmt_clean_dec(qty),
                        exp.map(|d| d.to_string()).unwrap_or_default()
                    ),
                    entity_id: id,
                    sku_code: Some(sku),
                    item_name: Some(name),
                    item_type: Some(itype),
                    base_unit_code: Some(unit_code),
                    image_url: img,
                    lot_code: Some(lot),
                    outlet_name: Some(outlet),
                    current_qty: Some(qty.to_string()),
                    threshold_qty: None,
                    expiry_date: exp,
                    recommended_action: Some("Prioritaskan pemakaian lot ini lebih dulu (FEFO) sebelum tanggal kedaluwarsa.".to_owned()),
                });
            }

            // 3. EXPIRED_PENDING_WRITEOFF
            let expired: Vec<LotAlertRow> = sqlx::query_as(
                "SELECT l.id, l.lot_code, ii.sku_code, ii.name, ii.item_type::text, u.code, \
                        COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                        o.name, l.expiry_date, l.qty_remaining \
                 FROM inventory_lots l \
                 JOIN inventory_items ii ON ii.id = l.inventory_item_id \
                 JOIN units u ON u.id = ii.base_unit_id \
                 JOIN outlets o ON o.id = l.outlet_id \
                 LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
                 LEFT JOIN LATERAL ( \
                     SELECT p.image_asset_id FROM product_variants pv \
                     JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
                     WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
                     ORDER BY pv.created_at ASC LIMIT 1 \
                 ) lp ON TRUE \
                 LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
                 WHERE l.tenant_id=$1 AND l.deleted_at IS NULL AND l.qty_remaining > 0 \
                   AND ($2::uuid IS NULL OR l.outlet_id = $2) \
                   AND l.expiry_date < CURRENT_DATE \
                 ORDER BY l.expiry_date ASC LIMIT 50",
            )
            .bind(tenant_id)
            .bind(outlet_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for (id, lot, sku, name, itype, unit_code, img, outlet, exp, qty) in expired {
                alerts.push(InventoryAlertItemDto {
                    category: "EXPIRED_PENDING_WRITEOFF".to_owned(),
                    severity: "CRITICAL".to_owned(),
                    title: name.clone(),
                    message: format!(
                        "Lot {lot} ({} {unit_code}) sudah lewat tanggal kedaluwarsa {}",
                        fmt_clean_dec(qty),
                        exp.map(|d| d.to_string()).unwrap_or_default()
                    ),
                    entity_id: id,
                    sku_code: Some(sku),
                    item_name: Some(name),
                    item_type: Some(itype),
                    base_unit_code: Some(unit_code),
                    image_url: img,
                    lot_code: Some(lot),
                    outlet_name: Some(outlet),
                    current_qty: Some(qty.to_string()),
                    threshold_qty: None,
                    expiry_date: exp,
                    recommended_action: Some("Segera lakukan Write-Off agar bahan kedaluwarsa tidak terpakai produksi.".to_owned()),
                });
            }

            // 4. OFFLINE_STOCK_CONFLICT
            let conflicts: Vec<LotAlertRow> = sqlx::query_as(
                "SELECT l.id, l.lot_code, ii.sku_code, ii.name, ii.item_type::text, u.code, \
                        COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                        o.name, l.expiry_date, l.qty_remaining \
                 FROM inventory_lots l \
                 JOIN inventory_items ii ON ii.id = l.inventory_item_id \
                 JOIN units u ON u.id = ii.base_unit_id \
                 JOIN outlets o ON o.id = l.outlet_id \
                 LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
                 LEFT JOIN LATERAL ( \
                     SELECT p.image_asset_id FROM product_variants pv \
                     JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
                     WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
                     ORDER BY pv.created_at ASC LIMIT 1 \
                 ) lp ON TRUE \
                 LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
                 WHERE l.tenant_id=$1 AND l.deleted_at IS NULL \
                   AND ($2::uuid IS NULL OR l.outlet_id = $2) \
                   AND (l.has_negative_conflict = true OR l.qty_remaining < 0) \
                 LIMIT 50",
            )
            .bind(tenant_id)
            .bind(outlet_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for (id, lot, sku, name, itype, unit_code, img, outlet, exp, qty) in conflicts {
                alerts.push(InventoryAlertItemDto {
                    category: "OFFLINE_STOCK_CONFLICT".to_owned(),
                    severity: "CRITICAL".to_owned(),
                    title: name.clone(),
                    message: format!("Lot {lot} memiliki selisih stok ({} {unit_code}) dari sinkronisasi offline", fmt_clean_dec(qty)),
                    entity_id: id,
                    sku_code: Some(sku),
                    item_name: Some(name),
                    item_type: Some(itype),
                    base_unit_code: Some(unit_code),
                    image_url: img,
                    lot_code: Some(lot),
                    outlet_name: Some(outlet),
                    current_qty: Some(qty.to_string()),
                    threshold_qty: None,
                    expiry_date: exp,
                    recommended_action: Some("Lakukan Stock Opname untuk mencocokkan stok fisik gudang.".to_owned()),
                });
            }

            // 5. PO_MATERIAL_SHORTAGE (next 7 days CONFIRMED pre-orders)
            let po_rows: Vec<PoDemandRow> = sqlx::query_as(
                "SELECT r.id, SUM(oi.qty * (r.base_recipe_multiplier / r.expected_yield_qty)) \
                 FROM orders o \
                 JOIN order_items oi ON oi.order_id = o.id \
                 JOIN product_variants pv ON pv.id = oi.product_variant_id \
                 JOIN recipes r ON r.output_inventory_item_id = pv.linked_inventory_item_id \
                    AND r.is_active = true AND r.deleted_at IS NULL \
                 WHERE o.tenant_id=$1 AND o.order_type='PRE_ORDER' AND o.status='CONFIRMED' \
                   AND ($2::uuid IS NULL OR o.outlet_id = $2) \
                   AND o.pickup_date BETWEEN CURRENT_DATE AND (CURRENT_DATE + 7) \
                 GROUP BY r.id",
            )
            .bind(tenant_id)
            .bind(outlet_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let empty_sub = HashMap::new();
            let mut po_demand: HashMap<Uuid, (String, Decimal)> = HashMap::new();
            for (rid, mult) in po_rows {
                match expand_recipe_demand_in_tx(&mut tx, tenant_id, rid, mult, &empty_sub).await {
                    Ok(dem) => {
                        for (iid, (name, qty)) in dem {
                            po_demand.entry(iid).and_modify(|e| e.1 += qty).or_insert((name, qty));
                        }
                    }
                    Err(err) => tracing::warn!(%tenant_id, recipe_id=%rid, error=%err, "PO shortage expansion failed"),
                }
            }
            for (iid, (name, req)) in po_demand {
                let avail: (Decimal,) = sqlx::query_as(
                    "SELECT COALESCE(SUM(qty_remaining), 0) FROM inventory_lots \
                     WHERE tenant_id=$1 AND inventory_item_id=$2 AND deleted_at IS NULL \
                       AND qty_remaining > 0 AND ($3::uuid IS NULL OR outlet_id=$3) \
                       AND (expiry_date IS NULL OR expiry_date >= CURRENT_DATE)",
                )
                .bind(tenant_id)
                .bind(iid)
                .bind(outlet_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;
                if req > avail.0 {
                    alerts.push(InventoryAlertItemDto {
                        category: "PO_MATERIAL_SHORTAGE".to_owned(),
                        severity: "WARN".to_owned(),
                        title: name.clone(),
                        message: format!("Kebutuhan PO {}, stok layak pakai {}", fmt_clean_dec(req), fmt_clean_dec(avail.0)),
                        entity_id: iid,
                        sku_code: None,
                        item_name: Some(name),
                        item_type: None,
                        base_unit_code: None,
                        image_url: None,
                        lot_code: None,
                        outlet_name: None,
                        current_qty: Some(avail.0.to_string()),
                        threshold_qty: Some(req.to_string()),
                        expiry_date: None,
                        recommended_action: Some("Segera pesan tambahan bahan untuk memenuhi Pre-Order 7 hari ke depan.".to_owned()),
                    });
                }
            }

            // 6. MARGIN_EROSION
            let variants: Vec<VariantCheckRow> = sqlx::query_as(
                "SELECT pv.id, pv.sku_code, pv.name, r.id, pv.selling_price, pma.public_url \
                 FROM product_variants pv \
                 JOIN products p ON p.id = pv.product_id \
                 LEFT JOIN public_media_assets pma ON pma.id = p.image_asset_id \
                 JOIN recipes r ON r.output_inventory_item_id = pv.linked_inventory_item_id \
                    AND r.is_active = true AND r.deleted_at IS NULL \
                 WHERE pv.tenant_id=$1 AND pv.deleted_at IS NULL AND pv.is_active = true \
                 LIMIT 50",
            )
            .bind(tenant_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for (vid, sku, vname, rid, price, img) in variants {
                let sim_in = HppSimulateInput {
                    custom_selling_price: Some(price.to_string()),
                    ..Default::default()
                };
                match simulate_recipe_hpp_in_tx(&mut tx, tenant_id, rid, &sim_in).await {
                    Ok(sim) if sim.negative_margin_warning => {
                        alerts.push(InventoryAlertItemDto {
                            category: "MARGIN_EROSION".to_owned(),
                            severity: "CRITICAL".to_owned(),
                            title: format!("{vname} ({sku})"),
                            message: format!(
                                "Harga jual Rp {} di bawah HPP murni Rp {}",
                                fmt_clean_dec(price),
                                sim.hpp_murni_unit_low_rounded
                            ),
                            entity_id: vid,
                            sku_code: Some(sku),
                            item_name: Some(vname),
                            item_type: Some("FINISHED_GOOD".to_owned()),
                            base_unit_code: None,
                            image_url: img,
                            lot_code: None,
                            outlet_name: None,
                            current_qty: None,
                            threshold_qty: None,
                            expiry_date: None,
                            recommended_action: Some("Evaluasi harga jual atau cek ulang biaya bahan terbaru di Kalkulator HPP.".to_owned()),
                        });
                    }
                    Ok(_) => {}
                    Err(err) => tracing::warn!(%tenant_id, variant_id=%vid, error=%err, "Margin erosion alert check failed"),
                }
            }

            Ok((
                InventoryAlertsDto {
                    generated_at: Utc::now(),
                    alerts,
                },
                tx,
            ))
        })
        .await?;

    if let Ok(serialized) = serde_json::to_string(&dto) {
        let _: Result<(), _> = conn
            .set_ex(&cache_key, serialized, ALERTS_TTL_SECONDS)
            .await;
    }
    Ok(dto)
}
