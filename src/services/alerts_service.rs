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
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InventoryAlertsDto {
    pub generated_at: DateTime<Utc>,
    pub alerts: Vec<InventoryAlertItemDto>,
}

type LotAlertRow = (Uuid, String, String, Option<NaiveDate>, Decimal);
type LowStockRow = (Uuid, String, String, Decimal, Decimal);
type VariantCheckRow = (Uuid, String, Uuid, Decimal);
type PoDemandRow = (Uuid, Decimal);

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
    let cache_key = format!("craftelist:alerts:{tenant_id}:{scope}");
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
                "SELECT ii.id, ii.sku_code, ii.name, ii.min_stock_alert, \
                        COALESCE(SUM(l.qty_remaining) FILTER ( \
                            WHERE l.deleted_at IS NULL AND l.qty_remaining > 0 \
                              AND (l.expiry_date IS NULL OR l.expiry_date >= CURRENT_DATE) \
                              AND ($2::uuid IS NULL OR l.outlet_id = $2) \
                        ), 0) \
                 FROM inventory_items ii \
                 LEFT JOIN inventory_lots l ON l.inventory_item_id = ii.id AND l.tenant_id = ii.tenant_id \
                 WHERE ii.tenant_id=$1 AND ii.deleted_at IS NULL AND ii.min_stock_alert > 0 \
                 GROUP BY ii.id, ii.sku_code, ii.name, ii.min_stock_alert \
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
            for (id, sku, name, min_q, avail) in low_rows {
                alerts.push(InventoryAlertItemDto {
                    category: "LOW_STOCK".to_owned(),
                    severity: "WARN".to_owned(),
                    title: format!("Stok Menipis: {name}"),
                    message: format!("{sku} tersisa {avail} (batas minimum {min_q})"),
                    entity_id: id,
                });
            }

            // 2. EXPIRING_SOON (<= 7 days)
            let exp_soon: Vec<LotAlertRow> = sqlx::query_as(
                "SELECT l.id, l.lot_code, ii.name, l.expiry_date, l.qty_remaining \
                 FROM inventory_lots l \
                 JOIN inventory_items ii ON ii.id = l.inventory_item_id \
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
            for (id, lot, name, exp, qty) in exp_soon {
                alerts.push(InventoryAlertItemDto {
                    category: "EXPIRING_SOON".to_owned(),
                    severity: "WARN".to_owned(),
                    title: format!("Mendekati Kedaluwarsa: {name}"),
                    message: format!("Lot {lot} ({qty}) kedaluwarsa pada {}", exp.map(|d| d.to_string()).unwrap_or_default()),
                    entity_id: id,
                });
            }

            // 3. EXPIRED_PENDING_WRITEOFF
            let expired: Vec<LotAlertRow> = sqlx::query_as(
                "SELECT l.id, l.lot_code, ii.name, l.expiry_date, l.qty_remaining \
                 FROM inventory_lots l \
                 JOIN inventory_items ii ON ii.id = l.inventory_item_id \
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
            for (id, lot, name, exp, qty) in expired {
                alerts.push(InventoryAlertItemDto {
                    category: "EXPIRED_PENDING_WRITEOFF".to_owned(),
                    severity: "CRITICAL".to_owned(),
                    title: format!("Lot Kedaluwarsa: {name}"),
                    message: format!("Lot {lot} ({qty}) lewat {} dan perlu write-off", exp.map(|d| d.to_string()).unwrap_or_default()),
                    entity_id: id,
                });
            }

            // 4. OFFLINE_STOCK_CONFLICT
            let conflicts: Vec<LotAlertRow> = sqlx::query_as(
                "SELECT l.id, l.lot_code, ii.name, l.expiry_date, l.qty_remaining \
                 FROM inventory_lots l \
                 JOIN inventory_items ii ON ii.id = l.inventory_item_id \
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
            for (id, lot, name, _exp, qty) in conflicts {
                alerts.push(InventoryAlertItemDto {
                    category: "OFFLINE_STOCK_CONFLICT".to_owned(),
                    severity: "CRITICAL".to_owned(),
                    title: format!("Konflik Stok Offline: {name}"),
                    message: format!("Lot {lot} memiliki selisih stok ({qty}) dari sinkronisasi offline"),
                    entity_id: id,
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
                            po_demand
                                .entry(iid)
                                .and_modify(|e| e.1 += qty)
                                .or_insert((name, qty));
                        }
                    }
                    Err(err) => {
                        tracing::warn!(%tenant_id, recipe_id=%rid, error=%err, "PO shortage expansion failed");
                    }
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
                        title: format!("Kekurangan Bahan PO: {name}"),
                        message: format!("Butuh {req}, stok layak pakai {}", avail.0),
                        entity_id: iid,
                    });
                }
            }

            // 6. MARGIN_EROSION
            let variants: Vec<VariantCheckRow> = sqlx::query_as(
                "SELECT pv.id, pv.sku_code, r.id, pv.selling_price \
                 FROM product_variants pv \
                 JOIN recipes r ON r.output_inventory_item_id = pv.linked_inventory_item_id \
                    AND r.is_active = true AND r.deleted_at IS NULL \
                 WHERE pv.tenant_id=$1 AND pv.deleted_at IS NULL AND pv.is_active = true \
                 LIMIT 50",
            )
            .bind(tenant_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            for (vid, sku, rid, price) in variants {
                let sim_in = HppSimulateInput {
                    custom_selling_price: Some(price.to_string()),
                    ..Default::default()
                };
                match simulate_recipe_hpp_in_tx(&mut tx, tenant_id, rid, &sim_in).await {
                    Ok(sim) if sim.negative_margin_warning => {
                        alerts.push(InventoryAlertItemDto {
                            category: "MARGIN_EROSION".to_owned(),
                            severity: "CRITICAL".to_owned(),
                            title: format!("Margin Erosi: {sku}"),
                            message: format!(
                                "Harga jual Rp {} di bawah HPP murni Rp {}",
                                price, sim.hpp_murni_unit_low_rounded
                            ),
                            entity_id: vid,
                        });
                    }
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(%tenant_id, variant_id=%vid, recipe_id=%rid, error=%err, "Margin erosion alert check failed");
                    }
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
