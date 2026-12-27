use std::collections::{BTreeMap, HashMap};

use axum::extract::{Query, State};
use axum::Json;
use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::inventory_fefo_service::expand_recipe_demand_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

type PoStatusRecipeRow = (Uuid, String, Decimal, i64);

#[derive(Debug, Deserialize)]
pub struct MaterialShortageQuery {
    pub outlet_id: Option<Uuid>,
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MaterialShortageItemDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub base_unit_code: String,
    pub image_url: Option<String>,
    pub confirmed_demand_qty: String,
    pub potential_demand_qty: String,
    pub eligible_stock_qty: String,
    pub expired_excluded_qty: String,
    pub has_expired_stock_excluded: bool,
    pub shortage_qty: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MaterialShortageDto {
    pub source_warehouse_id: Option<Uuid>,
    pub source_warehouse_name: String,
    pub is_all_outlets: bool,
    pub outlet_count: i64,
    pub expiry_cutoff_date: NaiveDate,
    pub in_production_order_count: i64,
    pub items: Vec<MaterialShortageItemDto>,
}

/// Projects BOM material shortages for Pre-Orders between `date_from` and `date_to` (`ADR-017`).
pub async fn get_material_shortages(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MaterialShortageQuery>,
) -> AppResult<Json<ApiEnvelope<MaterialShortageDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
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
            let is_all_outlets = q.outlet_id.is_none();
            let (source_wh_id, source_wh_name, outlet_count): (Option<Uuid>, String, i64) =
                match q.outlet_id {
                    Some(oid) => {
                        let outlet_wh: Option<(Option<Uuid>,)> = sqlx::query_as(
                            "SELECT production_source_warehouse_id FROM outlets
                             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
                        )
                        .bind(oid)
                        .bind(ctx.tenant_id)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(map_db_err)?;

                        let Some((opt_wh,)) = outlet_wh else {
                            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
                        };

                        let (wh_id, wh_name): (Uuid, String) = match opt_wh {
                            Some(id) => sqlx::query_as(
                                "SELECT id, name FROM warehouses WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
                            )
                            .bind(id)
                            .bind(ctx.tenant_id)
                            .fetch_optional(&mut *tx)
                            .await
                            .map_err(map_db_err)?
                            .ok_or_else(|| {
                                AppError::validation("outlet_id", "Gudang sumber produksi tidak ditemukan")
                            })?,
                            None => sqlx::query_as(
                                "SELECT id, name FROM warehouses
                                 WHERE tenant_id = $1 AND deleted_at IS NULL
                                 ORDER BY (outlet_id = $2) DESC NULLS LAST, is_central_kitchen DESC, created_at ASC
                                 LIMIT 1",
                            )
                            .bind(ctx.tenant_id)
                            .bind(oid)
                            .fetch_optional(&mut *tx)
                            .await
                            .map_err(map_db_err)?
                            .ok_or_else(|| {
                                AppError::validation("outlet_id", "Gudang sumber produksi belum tersedia")
                            })?,
                        };
                        (Some(wh_id), wh_name, 1)
                    }
                    None => {
                        let (cnt,): (i64,) = sqlx::query_as(
                            "SELECT COUNT(*) FROM outlets WHERE tenant_id = $1 AND deleted_at IS NULL",
                        )
                        .bind(ctx.tenant_id)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(map_db_err)?;
                        (None, "Semua Gudang & Outlet".to_owned(), cnt)
                    }
                };

            let po_rows: Vec<PoStatusRecipeRow> = sqlx::query_as(
                "SELECT r.id, o.status::text,
                        SUM(oi.qty * (r.base_recipe_multiplier / r.expected_yield_qty)),
                        COUNT(DISTINCT o.id)
                 FROM orders o
                 JOIN order_items oi ON oi.order_id = o.id
                 JOIN product_variants pv ON pv.id = oi.product_variant_id
                 JOIN recipes r ON r.output_inventory_item_id = pv.linked_inventory_item_id
                    AND r.is_active = true AND r.deleted_at IS NULL AND r.expected_yield_qty > 0
                 WHERE o.tenant_id = $1 AND ($2::uuid IS NULL OR o.outlet_id = $2)
                   AND o.order_type = 'PRE_ORDER'
                   AND o.pickup_date BETWEEN $3 AND $4
                   AND (
                       o.status IN ('CONFIRMED', 'PENDING_PAYMENT', 'AWAITING_VERIFICATION')
                       OR (
                           o.status = 'IN_PRODUCTION'
                           AND NOT EXISTS (
                               SELECT 1 FROM production_batch_orders pbo
                               JOIN production_batches pb ON pb.id = pbo.production_batch_id
                               WHERE pbo.tenant_id = o.tenant_id
                                 AND pbo.order_item_id = oi.id
                                 AND pb.status = 'COMPLETED'
                           )
                       )
                   )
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
            let mut in_prod_order_count = 0i64;
            for (rid, status, mult, order_cnt) in po_rows {
                if status == "IN_PRODUCTION" {
                    in_prod_order_count += order_cnt;
                }
                let dem =
                    expand_recipe_demand_in_tx(&mut tx, ctx.tenant_id, rid, mult, &empty_subs)
                        .await?;
                for (iid, (name, qty)) in dem {
                    let entry = demand_map
                        .entry(iid)
                        .or_insert((name, Decimal::ZERO, Decimal::ZERO));
                    if status == "CONFIRMED" || status == "IN_PRODUCTION" {
                        entry.1 += qty;
                    } else {
                        entry.2 += qty;
                    }
                }
            }

            let mut items = Vec::with_capacity(demand_map.len());
            for (iid, (name, confirmed, potential)) in demand_map {
                let item_meta: (String, String, Option<String>) = sqlx::query_as(
                    "SELECT ii.sku_code, u.code,
                            COALESCE(pma_item.public_url, pma_prod.public_url)
                     FROM inventory_items ii
                     JOIN units u ON u.id = ii.base_unit_id
                     LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id
                     LEFT JOIN LATERAL (
                         SELECT p.image_asset_id FROM product_variants pv
                         JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL
                         WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL
                           AND p.image_asset_id IS NOT NULL
                         ORDER BY pv.created_at ASC LIMIT 1
                     ) lp ON TRUE
                     LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id
                     WHERE ii.id = $1 AND ii.tenant_id = $2",
                )
                .bind(iid)
                .bind(ctx.tenant_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;

                let stock: (Decimal, Decimal) = sqlx::query_as(
                    "SELECT
                        COALESCE(SUM(l.qty_remaining) FILTER (WHERE l.expiry_date IS NULL OR l.expiry_date >= $5), 0),
                        COALESCE(SUM(l.qty_remaining) FILTER (WHERE l.expiry_date IS NOT NULL AND l.expiry_date < $5), 0)
                     FROM inventory_lots l
                     LEFT JOIN storage_locations sl ON sl.id = l.storage_location_id
                     WHERE l.tenant_id = $1 AND l.inventory_item_id = $2
                       AND l.deleted_at IS NULL AND l.qty_remaining > 0
                       AND ($4::uuid IS NULL OR sl.warehouse_id = $3 OR l.outlet_id = $4)",
                )
                .bind(ctx.tenant_id)
                .bind(iid)
                .bind(source_wh_id)
                .bind(q.outlet_id)
                .bind(q.date_to)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;

                let conf_r = round_scale4(confirmed);
                let pot_r = round_scale4(potential);
                let elig_r = round_scale4(stock.0);
                let exp_r = round_scale4(stock.1);
                let shortage = if conf_r > elig_r {
                    round_scale4(conf_r - elig_r)
                } else {
                    Decimal::ZERO
                };
                items.push(MaterialShortageItemDto {
                    inventory_item_id: iid,
                    sku_code: item_meta.0,
                    item_name: name,
                    base_unit_code: item_meta.1,
                    image_url: item_meta.2,
                    confirmed_demand_qty: conf_r.to_string(),
                    potential_demand_qty: pot_r.to_string(),
                    eligible_stock_qty: elig_r.to_string(),
                    expired_excluded_qty: exp_r.to_string(),
                    has_expired_stock_excluded: exp_r > Decimal::ZERO,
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
                    source_warehouse_name: source_wh_name,
                    is_all_outlets,
                    outlet_count,
                    expiry_cutoff_date: q.date_to,
                    in_production_order_count: in_prod_order_count,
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
