use chrono::{DateTime, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateOpnameLineInput {
    pub inventory_lot_id: Uuid,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub counted_qty: Decimal,
    pub waste_reason_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateOpnameRequest {
    pub outlet_id: Uuid,
    pub warehouse_id: Uuid,
    pub lines: Vec<CreateOpnameLineInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockOpnameLineDto {
    pub id: Uuid,
    pub inventory_lot_id: Uuid,
    pub lot_code: String,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub base_unit_code: String,
    pub base_unit_name: String,
    pub image_url: Option<String>,
    pub storage_location_name: String,
    pub expiry_date: Option<chrono::NaiveDate>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub system_qty: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub counted_qty: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub variance_qty: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub actual_unit_cost: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub value_delta: Decimal,
    pub waste_reason_id: Option<Uuid>,
    pub waste_reason_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockOpnameDto {
    pub id: Uuid,
    pub opname_code: String,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub warehouse_id: Uuid,
    pub warehouse_name: String,
    pub status: String,
    pub posted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_variance_value: Decimal,
    pub shortage_line_count: i64,
    pub lines: Vec<StockOpnameLineDto>,
}

type OpnameHeaderRow = (
    Uuid, String, Uuid, String, Uuid, String, String, Option<DateTime<Utc>>, DateTime<Utc>,
);
#[derive(sqlx::FromRow)]
struct OpnameLineRow {
    id: Uuid, inventory_lot_id: Uuid, lot_code: String, sku_code: String,
    item_name: String, item_type: String, base_unit_code: String, base_unit_name: String,
    image_url: Option<String>, storage_location_name: String, expiry_date: Option<chrono::NaiveDate>,
    system_qty: Decimal, counted_qty: Decimal, variance_qty: Decimal,
    actual_unit_cost: Decimal, waste_reason_id: Option<Uuid>, waste_reason_name: Option<String>,
}

async fn load_opname_lines_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
) -> AppResult<Vec<StockOpnameLineDto>> {
    let rows: Vec<OpnameLineRow> = sqlx::query_as(
        "SELECT l.id, l.inventory_lot_id, il.lot_code, ii.sku_code, ii.name AS item_name, \
                ii.item_type::text AS item_type, u.code AS base_unit_code, u.name AS base_unit_name, \
                COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                sl.name AS storage_location_name, il.expiry_date, l.system_qty, l.counted_qty, \
                l.variance_qty, il.actual_unit_cost, l.waste_reason_id, wr.name AS waste_reason_name \
         FROM stock_opname_lines l \
         JOIN inventory_lots il ON il.id = l.inventory_lot_id \
         JOIN inventory_items ii ON ii.id = il.inventory_item_id \
         JOIN units u ON u.id = ii.base_unit_id \
         JOIN storage_locations sl ON sl.id = il.storage_location_id \
         LEFT JOIN waste_reasons wr ON wr.id = l.waste_reason_id \
         LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
         LEFT JOIN LATERAL ( \
             SELECT p.image_asset_id FROM product_variants pv \
             JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
             WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
             ORDER BY pv.created_at ASC LIMIT 1 \
         ) lp ON TRUE \
         LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
         WHERE l.tenant_id = $1 AND l.stock_opname_id = $2 AND l.deleted_at IS NULL \
         ORDER BY l.created_at ASC",
    )
    .bind(tenant_id)
    .bind(opname_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            let value_delta = round_scale4(r.variance_qty * r.actual_unit_cost);
            StockOpnameLineDto {
                id: r.id,
                inventory_lot_id: r.inventory_lot_id,
                lot_code: r.lot_code,
                sku_code: r.sku_code,
                item_name: r.item_name,
                item_type: r.item_type,
                base_unit_code: r.base_unit_code,
                base_unit_name: r.base_unit_name,
                image_url: r.image_url,
                storage_location_name: r.storage_location_name,
                expiry_date: r.expiry_date,
                system_qty: r.system_qty,
                counted_qty: r.counted_qty,
                variance_qty: r.variance_qty,
                actual_unit_cost: r.actual_unit_cost,
                value_delta,
                waste_reason_id: r.waste_reason_id,
                waste_reason_name: r.waste_reason_name,
            }
        })
        .collect())
}

fn build_opname_dto(h: OpnameHeaderRow, lines: Vec<StockOpnameLineDto>) -> StockOpnameDto {
    let total_variance_value =
        round_scale4(lines.iter().map(|l| l.value_delta).sum::<Decimal>());
    let shortage_line_count = lines.iter().filter(|l| l.variance_qty < Decimal::ZERO).count() as i64;
    StockOpnameDto {
        id: h.0,
        opname_code: h.1,
        outlet_id: h.2,
        outlet_name: h.3,
        warehouse_id: h.4,
        warehouse_name: h.5,
        status: h.6,
        posted_at: h.7,
        created_at: h.8,
        total_variance_value,
        shortage_line_count,
        lines,
    }
}

pub async fn load_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
) -> AppResult<StockOpnameDto> {
    let hdr: Option<OpnameHeaderRow> = sqlx::query_as(
        "SELECT so.id, so.opname_code, so.outlet_id, o.name, so.warehouse_id, w.name, \
                so.status::text, so.posted_at, so.created_at \
         FROM stock_opnames so \
         JOIN outlets o ON o.id = so.outlet_id \
         JOIN warehouses w ON w.id = so.warehouse_id \
         WHERE so.id=$1 AND so.tenant_id=$2 AND so.deleted_at IS NULL",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some(h) = hdr else {
        return Err(AppError::NotFound(
            "Sesi stock opname tidak ditemukan".to_owned(),
        ));
    };
    let lines = load_opname_lines_in_tx(tx, tenant_id, opname_id).await?;
    Ok(build_opname_dto(h, lines))
}

pub async fn list_opnames_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<StockOpnameDto>, i64)> {
    let limit = per_page.clamp(1, 100);
    let offset = (page.max(1) - 1) * limit;

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM stock_opnames \
         WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::uuid IS NULL OR outlet_id=$2)",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let headers: Vec<OpnameHeaderRow> = sqlx::query_as(
        "SELECT so.id, so.opname_code, so.outlet_id, o.name, so.warehouse_id, w.name, \
                so.status::text, so.posted_at, so.created_at \
         FROM stock_opnames so \
         JOIN outlets o ON o.id = so.outlet_id \
         JOIN warehouses w ON w.id = so.warehouse_id \
         WHERE so.tenant_id=$1 AND so.deleted_at IS NULL AND ($2::uuid IS NULL OR so.outlet_id=$2) \
         ORDER BY so.created_at DESC LIMIT $3 OFFSET $4",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        let lines = load_opname_lines_in_tx(tx, tenant_id, h.0).await?;
        out.push(build_opname_dto(h, lines));
    }
    Ok((out, total))
}

pub async fn create_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateOpnameRequest,
) -> AppResult<StockOpnameDto> {
    if req.lines.is_empty() {
        return Err(AppError::validation(
            "lines",
            "Minimal 1 lot wajib dihitung pada sesi stock opname",
        ));
    }

    let wh_ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM warehouses WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND deleted_at IS NULL",
    )
    .bind(req.warehouse_id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if wh_ok.is_none() {
        return Err(AppError::NotFound(
            "Gudang tidak ditemukan pada outlet terpilih".to_owned(),
        ));
    }

    let opname_id = Uuid::now_v7();
    let short = &opname_id.simple().to_string()[24..];
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let opname_code = format!("OPN-{}-{}", today.format("%Y%m%d"), short.to_uppercase());

    sqlx::query(
        "INSERT INTO stock_opnames (id, tenant_id, outlet_id, warehouse_id, opname_code, status) \
         VALUES ($1,$2,$3,$4,$5,'DRAFT'::stock_opname_status)",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(req.warehouse_id)
    .bind(&opname_code)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for line in &req.lines {
        if line.counted_qty < Decimal::ZERO {
            return Err(AppError::validation(
                "counted_qty",
                "Kuantitas hitung fisik tidak boleh negatif",
            ));
        }
        let lot: Option<(Decimal,)> = sqlx::query_as(
            "SELECT qty_remaining FROM inventory_lots \
             WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND deleted_at IS NULL",
        )
        .bind(line.inventory_lot_id)
        .bind(tenant_id)
        .bind(req.outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((sys_qty,)) = lot else {
            return Err(AppError::NotFound(
                "Lot persediaan tidak ditemukan pada outlet ini".to_owned(),
            ));
        };

        let counted = round_scale4(line.counted_qty);
        let variance = round_scale4(counted - sys_qty);
        if variance < Decimal::ZERO && line.waste_reason_id.is_none() {
            return Err(AppError::validation(
                "waste_reason_id",
                "Selisih stok kurang (minus) wajib memilih alasan waste",
            ));
        }

        sqlx::query(
            "INSERT INTO stock_opname_lines \
                (id, tenant_id, stock_opname_id, inventory_lot_id, system_qty, counted_qty, variance_qty, waste_reason_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(opname_id)
        .bind(line.inventory_lot_id)
        .bind(sys_qty)
        .bind(counted)
        .bind(variance)
        .bind(line.waste_reason_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    load_opname_in_tx(tx, tenant_id, opname_id).await
}

pub async fn post_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    opname_id: Uuid,
    idem_key: &str,
) -> AppResult<StockOpnameDto> {
    let hdr: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT outlet_id, status::text FROM stock_opnames \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((outlet_id, status)) = hdr else {
        return Err(AppError::NotFound(
            "Sesi stock opname tidak ditemukan".to_owned(),
        ));
    };

    if status != "DRAFT" && status != "COUNTING" {
        return Err(AppError::Conflict(format!(
            "Sesi stock opname berstatus {status} tidak dapat diposting ulang"
        )));
    }

    let lines: Vec<(Uuid, Uuid, Decimal, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, inventory_lot_id, counted_qty, waste_reason_id \
         FROM stock_opname_lines \
         WHERE tenant_id=$1 AND stock_opname_id=$2 AND deleted_at IS NULL \
         ORDER BY created_at ASC",
    )
    .bind(tenant_id)
    .bind(opname_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for (idx, (line_id, lot_id, counted_qty, waste_reason_id)) in lines.into_iter().enumerate() {
        let (item_id, cur_qty, cur_val, unit_cost): (Uuid, Decimal, Decimal, Decimal) =
            sqlx::query_as(
                "SELECT inventory_item_id, qty_remaining, remaining_value, actual_unit_cost \
                 FROM inventory_lots WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(lot_id)
            .bind(tenant_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_db_err)?;

        let variance = round_scale4(counted_qty - cur_qty);
        // ADR-015: proportional remaining_value to absorb residual rounding (0g == Rp 0).
        let new_val = if counted_qty == Decimal::ZERO {
            Decimal::ZERO
        } else if counted_qty < cur_qty && cur_qty > Decimal::ZERO {
            round_scale4((cur_val * counted_qty) / cur_qty).min(cur_val)
        } else if counted_qty == cur_qty {
            cur_val
        } else {
            round_scale4(cur_val + (counted_qty - cur_qty) * unit_cost)
        };
        let val_delta = round_scale4(new_val - cur_val);

        sqlx::query(
            "UPDATE stock_opname_lines SET system_qty=$3, variance_qty=$4, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(line_id)
        .bind(tenant_id)
        .bind(cur_qty)
        .bind(variance)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        if variance == Decimal::ZERO && val_delta == Decimal::ZERO {
            continue;
        }

        sqlx::query(
            "UPDATE inventory_lots SET qty_remaining=$3, remaining_value=$4, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(lot_id)
        .bind(tenant_id)
        .bind(counted_qty)
        .bind(new_val)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                 movement_type, qty_delta, value_delta, ref_table, ref_id, \
                 idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'OPNAME_ADJ'::stock_movement_type,$6,$7,\
                     'stock_opnames',$8,$9,$10)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(outlet_id)
        .bind(lot_id)
        .bind(item_id)
        .bind(variance)
        .bind(val_delta)
        .bind(opname_id)
        .bind(format!("{idem_key}:adj:{idx}"))
        .bind(actor_user_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        if variance < Decimal::ZERO {
            let Some(reason_id) = waste_reason_id else {
                return Err(AppError::validation(
                    "waste_reason_id",
                    "Selisih kurang wajib memiliki waste_reason_id",
                ));
            };
            sqlx::query(
                "INSERT INTO lot_write_offs \
                    (id, tenant_id, outlet_id, inventory_lot_id, waste_reason_id, \
                     qty_written_off, value_written_off, source_context, notes, idempotency_key) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,'SPOILAGE'::write_off_source_context,\
                         'Selisih kurang stock opname',$8)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(outlet_id)
            .bind(lot_id)
            .bind(reason_id)
            .bind(round_scale4(-variance))
            .bind(round_scale4((-val_delta).max(Decimal::ZERO)))
            .bind(format!("{idem_key}:wo:{idx}"))
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
    }

    sqlx::query(
        "UPDATE stock_opnames SET status='POSTED'::stock_opname_status, posted_at=NOW(), updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    load_opname_in_tx(tx, tenant_id, opname_id).await
}
