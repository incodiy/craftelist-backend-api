use std::collections::{BTreeMap, HashMap};

use axum::extract::{Query, State};
use axum::Json;
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::ApiEnvelope;
use crate::services::inventory_fefo_service::expand_recipe_demand_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

type PoStatusRecipeRow = (Uuid, String, Decimal);

#[derive(Debug, Deserialize)]
pub struct MaterialShortageQuery {
    pub outlet_id: Uuid,
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MaterialShortageItemDto {
    pub inventory_item_id: Uuid,
    pub item_name: String,
    pub confirmed_demand_qty: String,
    pub potential_demand_qty: String,
    pub eligible_stock_qty: String,
    pub shortage_qty: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MaterialShortageDto {
    pub source_warehouse_id: Uuid,
    pub items: Vec<MaterialShortageItemDto>,
}

/// Projects BOM material shortages for Pre-Orders between `date_from` and `date_to` (`ADR-017`).
pub async fn get_material_shortages(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MaterialShortageQuery>,
) -> AppResult<Json<ApiEnvelope<MaterialShortageDto>>> {
    if q.date_to < q.date_from {
        return Err(AppError::validation(
            "date_to",
            "Tanggal akhir tidak boleh lebih awal dari tanggal awal",
        ));
    }

    let dto: MaterialShortageDto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let outlet_wh: Option<(Option<Uuid>,)> = sqlx::query_as(
                "SELECT production_source_warehouse_id FROM outlets \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(q.outlet_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let Some((opt_wh,)) = outlet_wh else {
                return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
            };

            let source_wh_id = match opt_wh {
                Some(id) => id,
                None => {
                    let fallback: Option<(Uuid,)> = sqlx::query_as(
                        "SELECT id FROM warehouses \
                         WHERE tenant_id=$1 AND deleted_at IS NULL \
                         ORDER BY (outlet_id = $2) DESC NULLS LAST, is_central_kitchen DESC, created_at ASC \
                         LIMIT 1",
                    )
                    .bind(ctx.tenant_id)
                    .bind(q.outlet_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(map_db_err)?;
                    fallback
                        .map(|r| r.0)
                        .ok_or_else(|| AppError::validation("outlet_id", "Gudang sumber produksi belum tersedia"))?
                }
            };

            let po_rows: Vec<PoStatusRecipeRow> = sqlx::query_as(
                "SELECT r.id, o.status::text, \
                        SUM(oi.qty * (r.base_recipe_multiplier / r.expected_yield_qty)) \
                 FROM orders o \
                 JOIN order_items oi ON oi.order_id = o.id \
                 JOIN product_variants pv ON pv.id = oi.product_variant_id \
                 JOIN recipes r ON r.output_inventory_item_id = pv.linked_inventory_item_id \
                    AND r.is_active = true AND r.deleted_at IS NULL \
                 WHERE o.tenant_id=$1 AND o.outlet_id=$2 \
                   AND o.order_type='PRE_ORDER' \
                   AND o.pickup_date BETWEEN $3 AND $4 \
                   AND o.status IN ('CONFIRMED', 'PENDING_PAYMENT', 'AWAITING_VERIFICATION') \
                 GROUP BY r.id, o.status",
            )
            .bind(ctx.tenant_id)
            .bind(q.outlet_id)
            .bind(q.date_from)
            .bind(q.date_to)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let empty_subs = HashMap::new();
            let mut demand_map: BTreeMap<Uuid, (String, Decimal, Decimal)> = BTreeMap::new();
            for (rid, status, mult) in po_rows {
                let dem = expand_recipe_demand_in_tx(&mut tx, ctx.tenant_id, rid, mult, &empty_subs)
                    .await?;
                for (iid, (name, qty)) in dem {
                    let entry = demand_map
                        .entry(iid)
                        .or_insert((name, Decimal::ZERO, Decimal::ZERO));
                    if status == "CONFIRMED" {
                        entry.1 += qty;
                    } else {
                        entry.2 += qty;
                    }
                }
            }

            let mut items = Vec::with_capacity(demand_map.len());
            for (iid, (name, confirmed, potential)) in demand_map {
                let avail: (Decimal,) = sqlx::query_as(
                    "SELECT COALESCE(SUM(l.qty_remaining), 0) \
                     FROM inventory_lots l \
                     LEFT JOIN storage_locations sl ON sl.id = l.storage_location_id \
                     WHERE l.tenant_id=$1 AND l.inventory_item_id=$2 \
                       AND l.deleted_at IS NULL AND l.qty_remaining > 0 \
                       AND (sl.warehouse_id = $3 OR l.outlet_id = $4) \
                       AND (l.expiry_date IS NULL OR l.expiry_date >= $5)",
                )
                .bind(ctx.tenant_id)
                .bind(iid)
                .bind(source_wh_id)
                .bind(q.outlet_id)
                .bind(q.date_to)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;

                let shortage = if confirmed > avail.0 {
                    confirmed - avail.0
                } else {
                    Decimal::ZERO
                };
                items.push(MaterialShortageItemDto {
                    inventory_item_id: iid,
                    item_name: name,
                    confirmed_demand_qty: confirmed.to_string(),
                    potential_demand_qty: potential.to_string(),
                    eligible_stock_qty: avail.0.to_string(),
                    shortage_qty: shortage.to_string(),
                    status: if shortage > Decimal::ZERO {
                        "BELI".to_owned()
                    } else {
                        "CUKUP".to_owned()
                    },
                });
            }

            Ok((
                MaterialShortageDto {
                    source_warehouse_id: source_wh_id,
                    items,
                },
                tx,
            ))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        dto,
        "Proyeksi kekurangan bahan baku PO",
    )))
}
