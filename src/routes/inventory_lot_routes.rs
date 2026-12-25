use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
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
use crate::routes::master_routes::page_meta;
use crate::services::alerts_service::{get_inventory_alerts_cached, InventoryAlertsDto};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::recipe_hpp_types::{map_db_err, norm_opt_str, parse_pos_dec};
use crate::AppState;

const VALID_WO_CTX: &[&str] = &["EXPIRED", "DAMAGED_RETURN", "SPOILAGE", "MANUAL"];

#[derive(sqlx::FromRow)]
struct LotRow {
    id: Uuid, outlet_id: Uuid, outlet_name: String,
    storage_location_id: Uuid, storage_location_name: String,
    warehouse_name: String, temperature_zone: Option<String>,
    inventory_item_id: Uuid, item_sku: String, item_name: String, item_type: String,
    base_unit_code: String, base_unit_name: String, image_url: Option<String>,
    lot_code: String, source_type: String, source_ref_id: Option<Uuid>,
    source_ref_code: Option<String>, supplier_name: Option<String>,
    produced_at: Option<chrono::DateTime<chrono::Utc>>, expiry_date: Option<NaiveDate>,
    received_date: Option<NaiveDate>,
    qty_initial: Decimal, qty_remaining: Decimal,
    initial_total_value: Decimal, remaining_value: Decimal,
    actual_unit_cost: Decimal, has_negative_conflict: bool,
}
type LockedWoLot = (Uuid, Uuid, Decimal, Decimal);
type ExistingWoRow = (Uuid, Uuid, Uuid, Decimal, Decimal, String, Option<String>);

#[derive(Debug, Deserialize)]
pub struct InventoryLotQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub outlet_id: Option<Uuid>,
    pub expiring_within_days: Option<i32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InventoryLotDto {
    pub id: Uuid,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub storage_location_id: Uuid,
    pub storage_location_name: String,
    pub warehouse_name: String,
    pub temperature_zone: Option<String>,
    pub inventory_item_id: Uuid,
    pub item_sku: String,
    pub item_name: String,
    pub item_type: String,
    pub base_unit_code: String,
    pub base_unit_name: String,
    pub image_url: Option<String>,
    pub lot_code: String,
    pub source_type: String,
    pub source_ref_id: Option<Uuid>,
    pub source_ref_code: Option<String>,
    pub supplier_name: Option<String>,
    pub produced_at: Option<chrono::DateTime<chrono::Utc>>,
    pub expiry_date: Option<NaiveDate>,
    pub received_date: Option<NaiveDate>,
    pub qty_initial: String,
    pub qty_remaining: String,
    pub initial_total_value: String,
    pub remaining_value: String,
    pub actual_unit_cost: String,
    pub has_negative_conflict: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct LotWriteOffRequest {
    pub inventory_lot_id: Uuid,
    pub waste_reason_id: Uuid,
    pub qty_written_off: String,
    pub source_context: String,
    pub notes: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LotWriteOffDto {
    pub id: Uuid,
    pub inventory_lot_id: Uuid,
    pub waste_reason_id: Uuid,
    pub qty_written_off: String,
    pub value_written_off: String,
    pub source_context: String,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AlertQuery {
    pub outlet_id: Option<Uuid>,
}

fn map_lot(r: LotRow) -> InventoryLotDto {
    InventoryLotDto {
        id: r.id,
        outlet_id: r.outlet_id,
        outlet_name: r.outlet_name,
        storage_location_id: r.storage_location_id,
        storage_location_name: r.storage_location_name,
        warehouse_name: r.warehouse_name,
        temperature_zone: r.temperature_zone,
        inventory_item_id: r.inventory_item_id,
        item_sku: r.item_sku,
        item_name: r.item_name,
        item_type: r.item_type,
        base_unit_code: r.base_unit_code,
        base_unit_name: r.base_unit_name,
        image_url: r.image_url,
        lot_code: r.lot_code,
        source_type: r.source_type,
        source_ref_id: r.source_ref_id,
        source_ref_code: r.source_ref_code,
        supplier_name: r.supplier_name,
        produced_at: r.produced_at,
        expiry_date: r.expiry_date,
        received_date: r.received_date,
        qty_initial: r.qty_initial.to_string(),
        qty_remaining: r.qty_remaining.to_string(),
        initial_total_value: r.initial_total_value.to_string(),
        remaining_value: r.remaining_value.to_string(),
        actual_unit_cost: r.actual_unit_cost.to_string(),
        has_negative_conflict: r.has_negative_conflict,
    }
}

pub async fn list_inventory_lots(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<InventoryLotQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<InventoryLotDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let p = q.page.unwrap_or(1).max(1);
    let pp = q.per_page.unwrap_or(50).clamp(1, 100);
    let off = (p - 1) * pp;
    let oid = q.outlet_id;
    let exp_days = q.expiring_within_days;

    let (rows, tot): (Vec<LotRow>, i64) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM inventory_lots l \
                 WHERE l.tenant_id=$1 AND l.deleted_at IS NULL \
                   AND ($2::uuid IS NULL OR l.outlet_id=$2) \
                   AND ($3::int IS NULL OR (l.expiry_date IS NOT NULL AND l.expiry_date <= CURRENT_DATE + $3))",
            )
            .bind(ctx.tenant_id)
            .bind(oid)
            .bind(exp_days)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let rows: Vec<LotRow> = sqlx::query_as(
                "SELECT l.id, l.outlet_id, o.name AS outlet_name, l.storage_location_id, \
                        sl.name AS storage_location_name, w.name AS warehouse_name, \
                        sl.temperature_zone, l.inventory_item_id, ii.sku_code AS item_sku, \
                        ii.name AS item_name, ii.item_type::text AS item_type, \
                        u.code AS base_unit_code, u.name AS base_unit_name, \
                        COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                        l.lot_code, l.source_type::text AS source_type, l.source_ref_id, \
                        COALESCE(po.po_number, pb.batch_code, st.transfer_code) AS source_ref_code, \
                        sup.name AS supplier_name, l.produced_at, l.expiry_date, \
                        COALESCE(po.purchase_date, l.produced_at::date, l.created_at::date) AS received_date, \
                        l.qty_initial, l.qty_remaining, l.initial_total_value, \
                        l.remaining_value, l.actual_unit_cost, l.has_negative_conflict \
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
                 WHERE l.tenant_id=$1 AND l.deleted_at IS NULL \
                   AND ($2::uuid IS NULL OR l.outlet_id=$2) \
                   AND ($3::int IS NULL OR (l.expiry_date IS NOT NULL AND l.expiry_date <= CURRENT_DATE + $3)) \
                 ORDER BY l.expiry_date ASC NULLS LAST, l.created_at ASC \
                 LIMIT $4 OFFSET $5",
            )
            .bind(ctx.tenant_id)
            .bind(oid)
            .bind(exp_days)
            .bind(i64::from(pp))
            .bind(i64::from(off))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok(((rows, tot.0), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_lot).collect(),
        page_meta(p, pp, tot),
        "Daftar lot persediaan (urutan FEFO)",
    )))
}

pub async fn write_off_inventory_lot(
    State(st): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Json(req): Json<LotWriteOffRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<LotWriteOffDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let idem = require_idempotency_key(&headers)?;
    let qty_wo = parse_pos_dec("qty_written_off", &req.qty_written_off)?;
    let src_ctx = req.source_context.trim().to_ascii_uppercase();
    if !VALID_WO_CTX.contains(&src_ctx.as_str()) {
        return Err(AppError::validation(
            "source_context",
            "Konteks write-off harus EXPIRED, DAMAGED_RETURN, SPOILAGE, atau MANUAL",
        ));
    }
    let notes = norm_opt_str(req.notes);
    let wo_id = Uuid::now_v7();

    let (replayed, outlet_id, dto): (bool, Option<Uuid>, LotWriteOffDto) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let ex: Option<ExistingWoRow> = sqlx::query_as(
                "SELECT id, inventory_lot_id, waste_reason_id, qty_written_off, \
                        value_written_off, source_context::text, notes \
                 FROM lot_write_offs WHERE tenant_id=$1 AND idempotency_key=$2",
            )
            .bind(ctx.tenant_id)
            .bind(&idem)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if let Some(e) = ex {
                return Ok((
                    (
                        true,
                        None,
                        LotWriteOffDto {
                            id: e.0,
                            inventory_lot_id: e.1,
                            waste_reason_id: e.2,
                            qty_written_off: e.3.to_string(),
                            value_written_off: e.4.to_string(),
                            source_context: e.5,
                            notes: e.6,
                        },
                    ),
                    tx,
                ));
            }

            let lot: Option<LockedWoLot> = sqlx::query_as(
                "SELECT outlet_id, inventory_item_id, qty_remaining, remaining_value \
                 FROM inventory_lots \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL \
                 FOR UPDATE",
            )
            .bind(req.inventory_lot_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((outlet_id, item_id, qty_rem, val_rem)) = lot else {
                return Err(AppError::NotFound(
                    "Lot persediaan tidak ditemukan".to_owned(),
                ));
            };
            if qty_wo > qty_rem {
                return Err(AppError::validation(
                    "qty_written_off",
                    "Kuantitas write-off melebihi sisa stok lot",
                ));
            }

            // ADR-015: absorb residual rounding so exhausted lot equals exactly Rp 0
            let (val_wo, qty_after, val_after) = if qty_wo == qty_rem {
                (val_rem, Decimal::ZERO, Decimal::ZERO)
            } else {
                let proportional = round_scale4((val_rem * qty_wo) / qty_rem).min(val_rem);
                (proportional, qty_rem - qty_wo, val_rem - proportional)
            };

            sqlx::query(
                "UPDATE inventory_lots SET qty_remaining=$3, remaining_value=$4, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(req.inventory_lot_id)
            .bind(ctx.tenant_id)
            .bind(qty_after)
            .bind(val_after)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            sqlx::query(
                "INSERT INTO lot_write_offs \
                    (id, tenant_id, outlet_id, inventory_lot_id, waste_reason_id, \
                     qty_written_off, value_written_off, source_context, notes, idempotency_key) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8::write_off_source_context,$9,$10)",
            )
            .bind(wo_id)
            .bind(ctx.tenant_id)
            .bind(outlet_id)
            .bind(req.inventory_lot_id)
            .bind(req.waste_reason_id)
            .bind(qty_wo)
            .bind(val_wo)
            .bind(&src_ctx)
            .bind(&notes)
            .bind(&idem)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            sqlx::query(
                "INSERT INTO stock_movements \
                    (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                     movement_type, qty_delta, value_delta, ref_table, ref_id, \
                     idempotency_key, created_by_user_id) \
                 VALUES ($1,$2,$3,$4,$5,'WRITE_OFF'::stock_movement_type,$6,$7,\
                         'lot_write_offs',$8,$9,$10)",
            )
            .bind(Uuid::now_v7())
            .bind(ctx.tenant_id)
            .bind(outlet_id)
            .bind(req.inventory_lot_id)
            .bind(item_id)
            .bind(-qty_wo)
            .bind(-val_wo)
            .bind(wo_id)
            .bind(format!("wo:{idem}"))
            .bind(ctx.user.user_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            Ok((
                (
                    false,
                    Some(outlet_id),
                    LotWriteOffDto {
                        id: wo_id,
                        inventory_lot_id: req.inventory_lot_id,
                        waste_reason_id: req.waste_reason_id,
                        qty_written_off: qty_wo.to_string(),
                        value_written_off: val_wo.to_string(),
                        source_context: src_ctx,
                        notes,
                    },
                ),
                tx,
            ))
        },
    )
    .await?;

    if !replayed {
        invalidate_alerts_cache(&st.redis, ctx.tenant_id, outlet_id).await;
    }
    let status = if replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        Json(ApiEnvelope::ok(dto, "Write-off lot berhasil dicatat")),
    ))
}

pub async fn get_inventory_alerts(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<AlertQuery>,
) -> AppResult<Json<ApiEnvelope<InventoryAlertsDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let include_margin_erosion = ctx.role == ROLE_OWNER || ctx.role == ROLE_ADMIN;
    let mut dto =
        get_inventory_alerts_cached(&st, ctx.tenant_id, ctx.user.user_id, q.outlet_id).await?;
    if !include_margin_erosion {
        dto.alerts.retain(|a| a.category != "MARGIN_EROSION");
    }
    Ok(Json(ApiEnvelope::ok(dto, "Daftar peringatan persediaan")))
}
