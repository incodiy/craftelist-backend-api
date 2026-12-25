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
    pub item_name: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub system_qty: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub counted_qty: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub variance_qty: Decimal,
    pub waste_reason_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockOpnameDto {
    pub id: Uuid,
    pub opname_code: String,
    pub outlet_id: Uuid,
    pub warehouse_id: Uuid,
    pub status: String,
    pub posted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub lines: Vec<StockOpnameLineDto>,
}

type OpnameHeaderRow = (
    Uuid,
    String,
    Uuid,
    Uuid,
    String,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);
type OpnameLineRow = (
    Uuid,
    Uuid,
    String,
    String,
    Decimal,
    Decimal,
    Decimal,
    Option<Uuid>,
);

async fn load_opname_lines_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
) -> AppResult<Vec<StockOpnameLineDto>> {
    let rows: Vec<OpnameLineRow> = sqlx::query_as(
        "SELECT l.id, l.inventory_lot_id, il.lot_code, ii.name, \
                l.system_qty, l.counted_qty, l.variance_qty, l.waste_reason_id \
         FROM stock_opname_lines l \
         JOIN inventory_lots il ON il.id = l.inventory_lot_id \
         JOIN inventory_items ii ON ii.id = il.inventory_item_id \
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
        .map(|r| StockOpnameLineDto {
            id: r.0,
            inventory_lot_id: r.1,
            lot_code: r.2,
            item_name: r.3,
            system_qty: r.4,
            counted_qty: r.5,
            variance_qty: r.6,
            waste_reason_id: r.7,
        })
        .collect())
}

pub async fn load_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
) -> AppResult<StockOpnameDto> {
    let hdr: Option<OpnameHeaderRow> = sqlx::query_as(
        "SELECT id, opname_code, outlet_id, warehouse_id, status::text, posted_at, created_at \
         FROM stock_opnames WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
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
    Ok(StockOpnameDto {
        id: h.0,
        opname_code: h.1,
        outlet_id: h.2,
        warehouse_id: h.3,
        status: h.4,
        posted_at: h.5,
        created_at: h.6,
        lines,
    })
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
        "SELECT id, opname_code, outlet_id, warehouse_id, status::text, posted_at, created_at \
         FROM stock_opnames \
         WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::uuid IS NULL OR outlet_id=$2) \
         ORDER BY created_at DESC LIMIT $3 OFFSET $4",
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
        out.push(StockOpnameDto {
            id: h.0,
            opname_code: h.1,
            outlet_id: h.2,
            warehouse_id: h.3,
            status: h.4,
            posted_at: h.5,
            created_at: h.6,
            lines,
        });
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
