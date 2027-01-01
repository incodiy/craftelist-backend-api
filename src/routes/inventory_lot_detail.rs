use std::collections::{HashMap, HashSet};

use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::{with_auth_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_service::{
    can_view_inventory_costs_in_tx, ensure_outlet_access_in_tx,
};
use crate::AppState;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LotMovementItemDto {
    pub id: Uuid,
    pub movement_type: String,
    pub qty_delta: String,
    pub value_delta: Option<String>,
    pub ref_table: String,
    pub ref_id: Option<Uuid>,
    pub actor_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LotWriteOffHistoryDto {
    pub id: Uuid,
    pub waste_reason_name: String,
    pub qty_written_off: String,
    pub value_written_off: Option<String>,
    pub source_context: String,
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct InventoryLotDetailDto {
    pub id: Uuid,
    pub lot_code: String,
    pub inventory_item_id: Uuid,
    pub item_sku: String,
    pub item_name: String,
    pub item_type: String,
    pub base_unit_code: String,
    pub base_unit_name: String,
    pub image_url: Option<String>,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub warehouse_name: String,
    pub storage_location_name: String,
    pub temperature_zone: Option<String>,
    pub source_type: String,
    pub source_ref_id: Option<Uuid>,
    pub source_ref_code: Option<String>,
    pub supplier_name: Option<String>,
    pub produced_at: Option<DateTime<Utc>>,
    pub expiry_date: Option<NaiveDate>,
    pub qty_initial: String,
    pub qty_remaining: String,
    pub initial_total_value: Option<String>,
    pub remaining_value: Option<String>,
    pub actual_unit_cost: Option<String>,
    pub cost_visible: bool,
    pub has_negative_conflict: bool,
    pub created_at: DateTime<Utc>,
    pub movements: Vec<LotMovementItemDto>,
    pub write_offs: Vec<LotWriteOffHistoryDto>,
}

#[derive(sqlx::FromRow)]
struct LotHdrRow {
    id: Uuid, lot_code: String, inventory_item_id: Uuid,
    item_sku: String, item_name: String, item_type: String,
    base_unit_code: String, base_unit_name: String, image_url: Option<String>,
    outlet_id: Uuid, outlet_name: String, warehouse_name: String,
    storage_location_name: String, temperature_zone: Option<String>,
    source_type: String, source_ref_id: Option<Uuid>,
    source_ref_code: Option<String>, supplier_name: Option<String>,
    produced_at: Option<DateTime<Utc>>, expiry_date: Option<NaiveDate>,
    qty_initial: Decimal, qty_remaining: Decimal,
    initial_total_value: Decimal, remaining_value: Decimal,
    actual_unit_cost: Decimal, has_negative_conflict: bool,
    created_at: DateTime<Utc>,
}
type MovRow = (Uuid, String, Decimal, Decimal, String, Option<Uuid>, Option<Uuid>, DateTime<Utc>);
type WoRow = (Uuid, String, Decimal, Decimal, String, Option<String>, DateTime<Utc>);

pub async fn get_inventory_lot_detail(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(lot_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<InventoryLotDetailDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN, ROLE_FINANCE_ADMIN])?;

    let (h, movs, wos, cost_visible): (LotHdrRow, Vec<MovRow>, Vec<WoRow>, bool) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let hdr: Option<LotHdrRow> = sqlx::query_as(
                "SELECT l.id, l.lot_code, ii.id AS inventory_item_id, ii.sku_code AS item_sku, \
                        ii.name AS item_name, ii.item_type::text AS item_type, \
                        u.code AS base_unit_code, u.name AS base_unit_name, \
                        COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                        o.id AS outlet_id, o.name AS outlet_name, w.name AS warehouse_name, \
                        sl.name AS storage_location_name, sl.temperature_zone, \
                        l.source_type::text AS source_type, l.source_ref_id, \
                        COALESCE(po.po_number, pb.batch_code, st.transfer_code) AS source_ref_code, \
                        sup.name AS supplier_name, \
                        l.produced_at, l.expiry_date, l.qty_initial, l.qty_remaining, \
                        l.initial_total_value, l.remaining_value, l.actual_unit_cost, \
                        l.has_negative_conflict, l.created_at \
                 FROM inventory_lots l \
                 JOIN inventory_items ii ON ii.id = l.inventory_item_id \
                 JOIN units u ON u.id = ii.base_unit_id \
                 JOIN outlets o ON o.id = l.outlet_id \
                 JOIN storage_locations sl ON sl.id = l.storage_location_id \
                 JOIN warehouses w ON w.id = sl.warehouse_id \
                 LEFT JOIN purchase_orders po ON l.source_type = 'PURCHASE' AND po.id = l.source_ref_id \
                 LEFT JOIN suppliers sup ON sup.id = po.supplier_id \
                 LEFT JOIN production_batches pb ON l.source_type = 'PRODUCTION' AND pb.id = l.source_ref_id \
                 LEFT JOIN stock_transfers st ON l.source_type = 'TRANSFER' AND st.id = l.source_ref_id \
                 LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
                 LEFT JOIN LATERAL ( \
                     SELECT p.image_asset_id FROM product_variants pv \
                     JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
                     WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
                     ORDER BY pv.created_at ASC LIMIT 1 \
                 ) lp ON TRUE \
                 LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
                 WHERE l.id = $1 AND l.tenant_id = $2 AND l.deleted_at IS NULL",
            )
            .bind(lot_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let Some(h) = hdr else {
                return Err(AppError::NotFound("Lot persediaan tidak ditemukan".to_owned()));
            };
            ensure_outlet_access_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, h.outlet_id,
            ).await?;

            let movs: Vec<MovRow> = sqlx::query_as(
                "SELECT sm.id, sm.movement_type::text, sm.qty_delta, sm.value_delta, \
                        sm.ref_table, sm.ref_id, sm.created_by_user_id, sm.created_at \
                 FROM stock_movements sm \
                 WHERE sm.tenant_id = $1 AND sm.inventory_lot_id = $2 \
                 ORDER BY sm.created_at DESC LIMIT 100",
            )
            .bind(ctx.tenant_id)
            .bind(lot_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let wos: Vec<WoRow> = sqlx::query_as(
                "SELECT lw.id, wr.name, lw.qty_written_off, lw.value_written_off, \
                        lw.source_context::text, lw.notes, lw.created_at \
                 FROM lot_write_offs lw \
                 JOIN waste_reasons wr ON wr.id = lw.waste_reason_id \
                 WHERE lw.tenant_id = $1 AND lw.inventory_lot_id = $2 \
                 ORDER BY lw.created_at DESC LIMIT 50",
            )
            .bind(ctx.tenant_id)
            .bind(lot_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            Ok(((h, movs, wos, cost_visible), tx))
        },
    )
    .await?;

    let actor_ids: Vec<Uuid> = movs
        .iter()
        .filter_map(|m| m.6)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let actor_names: HashMap<Uuid, String> = if actor_ids.is_empty() {
        HashMap::new()
    } else {
        with_auth_tx(&st.pg, move |mut tx| async move {
            let rows: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT id, full_name FROM users WHERE id = ANY($1::uuid[]) AND deleted_at IS NULL",
            )
            .bind(&actor_ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((rows.into_iter().collect(), tx))
        })
        .await?
    };

    let dto = InventoryLotDetailDto {
        id: h.id,
        lot_code: h.lot_code,
        inventory_item_id: h.inventory_item_id,
        item_sku: h.item_sku,
        item_name: h.item_name,
        item_type: h.item_type,
        base_unit_code: h.base_unit_code,
        base_unit_name: h.base_unit_name,
        image_url: h.image_url,
        outlet_id: h.outlet_id,
        outlet_name: h.outlet_name,
        warehouse_name: h.warehouse_name,
        storage_location_name: h.storage_location_name,
        temperature_zone: h.temperature_zone,
        source_type: h.source_type,
        source_ref_id: h.source_ref_id,
        source_ref_code: h.source_ref_code,
        supplier_name: h.supplier_name,
        produced_at: h.produced_at,
        expiry_date: h.expiry_date,
        qty_initial: h.qty_initial.to_string(),
        qty_remaining: h.qty_remaining.to_string(),
        initial_total_value: cost_visible.then(|| h.initial_total_value.to_string()),
        remaining_value: cost_visible.then(|| h.remaining_value.to_string()),
        actual_unit_cost: cost_visible.then(|| h.actual_unit_cost.to_string()),
        cost_visible,
        has_negative_conflict: h.has_negative_conflict,
        created_at: h.created_at,
        movements: movs
            .into_iter()
            .map(|m| LotMovementItemDto {
                id: m.0,
                movement_type: m.1,
                qty_delta: m.2.to_string(),
                value_delta: cost_visible.then(|| m.3.to_string()),
                ref_table: m.4,
                ref_id: m.5,
                actor_name: m.6.and_then(|uid| actor_names.get(&uid).cloned()),
                created_at: m.7,
            })
            .collect(),
        write_offs: wos
            .into_iter()
            .map(|w| LotWriteOffHistoryDto {
                id: w.0,
                waste_reason_name: w.1,
                qty_written_off: w.2.to_string(),
                value_written_off: cost_visible.then(|| w.3.to_string()),
                source_context: w.4,
                notes: w.5,
                created_at: w.6,
            })
            .collect(),
    };

    Ok(Json(ApiEnvelope::ok(dto, "Detail lot dan riwayat mutasi")))
}
