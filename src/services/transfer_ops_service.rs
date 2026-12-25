use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::transfer_service::{
    load_transfer_in_tx, ReceiveTransferRequest, StockTransferDto,
};

pub async fn ship_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    transfer_id: Uuid,
    idem_key: &str,
) -> AppResult<StockTransferDto> {
    let hdr: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT from_outlet_id, status::text FROM stock_transfers \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(transfer_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((from_outlet_id, status)) = hdr else {
        return Err(AppError::NotFound(
            "Mutasi transfer stok tidak ditemukan".to_owned(),
        ));
    };
    if status != "DRAFT" {
        return Err(AppError::Conflict(format!(
            "Transfer berstatus {status} tidak dapat dikirim (harus DRAFT)"
        )));
    }

    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let items: Vec<(Uuid, Uuid, Decimal)> = sqlx::query_as(
        "SELECT id, source_lot_id, qty_sent FROM stock_transfer_items \
         WHERE tenant_id=$1 AND stock_transfer_id=$2 AND deleted_at IS NULL \
         ORDER BY created_at ASC",
    )
    .bind(tenant_id)
    .bind(transfer_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for (idx, (_ti_id, lot_id, qty_sent)) in items.into_iter().enumerate() {
        let (item_id, cur_qty, cur_val, _unit_cost, expiry): (
            Uuid,
            Decimal,
            Decimal,
            Decimal,
            Option<NaiveDate>,
        ) = sqlx::query_as(
            "SELECT inventory_item_id, qty_remaining, remaining_value, actual_unit_cost, expiry_date \
             FROM inventory_lots WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        )
        .bind(lot_id)
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;

        if let Some(exp) = expiry {
            if exp < today {
                return Err(AppError::Conflict(
                    "Lot kedaluwarsa tidak boleh dikirim (SP-02)".to_owned(),
                ));
            }
        }
        if qty_sent > cur_qty {
            return Err(AppError::Conflict(
                "Sisa lot sumber tidak mencukupi untuk pengiriman".to_owned(),
            ));
        }

        let new_qty = round_scale4(cur_qty - qty_sent);
        // ADR-015: proportional remaining_value to absorb residual rounding (0g == Rp 0).
        let new_val = if new_qty == Decimal::ZERO {
            Decimal::ZERO
        } else if cur_qty > Decimal::ZERO {
            round_scale4((cur_val * new_qty) / cur_qty).min(cur_val)
        } else {
            Decimal::ZERO
        };
        let val_out = round_scale4(cur_val - new_val);

        sqlx::query(
            "UPDATE inventory_lots SET qty_remaining=$3, remaining_value=$4, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(lot_id)
        .bind(tenant_id)
        .bind(new_qty)
        .bind(new_val)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                 movement_type, qty_delta, value_delta, ref_table, ref_id, \
                 idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'TRANSFER_OUT'::stock_movement_type,$6,$7,\
                     'stock_transfers',$8,$9,$10)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(from_outlet_id)
        .bind(lot_id)
        .bind(item_id)
        .bind(round_scale4(-qty_sent))
        .bind(round_scale4(-val_out))
        .bind(transfer_id)
        .bind(format!("{idem_key}:out:{idx}"))
        .bind(actor_user_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    sqlx::query(
        "UPDATE stock_transfers SET status='IN_TRANSIT'::stock_transfer_status, \
         shipped_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
    )
    .bind(transfer_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    load_transfer_in_tx(tx, tenant_id, transfer_id).await
}

pub async fn receive_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    transfer_id: Uuid,
    idem_key: &str,
    req: &ReceiveTransferRequest,
) -> AppResult<StockTransferDto> {
    let hdr: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT to_outlet_id, transfer_code, status::text FROM stock_transfers \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(transfer_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((to_outlet_id, transfer_code, status)) = hdr else {
        return Err(AppError::NotFound(
            "Mutasi transfer stok tidak ditemukan".to_owned(),
        ));
    };
    if status != "IN_TRANSIT" {
        return Err(AppError::Conflict(format!(
            "Transfer berstatus {status} tidak dapat diterima (harus IN_TRANSIT)"
        )));
    }

    let loc_ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT sl.id FROM storage_locations sl \
         JOIN warehouses w ON w.id = sl.warehouse_id \
         WHERE sl.id=$1 AND sl.tenant_id=$2 AND w.outlet_id=$3 \
           AND sl.deleted_at IS NULL AND w.deleted_at IS NULL",
    )
    .bind(req.dest_storage_location_id)
    .bind(tenant_id)
    .bind(to_outlet_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if loc_ok.is_none() {
        return Err(AppError::NotFound(
            "Lokasi simpan tujuan tidak ditemukan pada outlet penerima".to_owned(),
        ));
    }

    let items: Vec<(Uuid, Uuid, Decimal)> = sqlx::query_as(
        "SELECT id, source_lot_id, qty_sent FROM stock_transfer_items \
         WHERE tenant_id=$1 AND stock_transfer_id=$2 AND deleted_at IS NULL \
         ORDER BY created_at ASC",
    )
    .bind(tenant_id)
    .bind(transfer_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for (idx, (ti_id, src_lot_id, qty_sent)) in items.into_iter().enumerate() {
        let override_line = req
            .items
            .as_ref()
            .and_then(|v| v.iter().find(|x| x.transfer_item_id == ti_id));
        let qty_rec = round_scale4(override_line.map_or(qty_sent, |x| x.qty_received));
        if qty_rec < Decimal::ZERO || qty_rec > qty_sent {
            return Err(AppError::validation(
                "qty_received",
                "Kuantitas diterima harus di antara 0 dan kuantitas dikirim",
            ));
        }

        let (item_id, src_code, expiry, unit_cost): (Uuid, String, Option<NaiveDate>, Decimal) =
            sqlx::query_as(
                "SELECT inventory_item_id, lot_code, expiry_date, actual_unit_cost \
                 FROM inventory_lots WHERE id=$1 AND tenant_id=$2",
            )
            .bind(src_lot_id)
            .bind(tenant_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_db_err)?;

        let dest_lot_id = Uuid::now_v7();
        let dest_val = if qty_rec == Decimal::ZERO {
            Decimal::ZERO
        } else {
            round_scale4(qty_rec * unit_cost)
        };
        let dest_code = format!("{src_code}-{transfer_code}");

        sqlx::query(
            "INSERT INTO inventory_lots \
                (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                 source_type, source_ref_id, expiry_date, qty_initial, qty_remaining, \
                 initial_total_value, remaining_value, actual_unit_cost) \
             VALUES ($1,$2,$3,$4,$5,$6,'TRANSFER'::inventory_lot_source_type,$7,$8,$9,$9,$10,$10,$11)",
        )
        .bind(dest_lot_id)
        .bind(tenant_id)
        .bind(to_outlet_id)
        .bind(req.dest_storage_location_id)
        .bind(item_id)
        .bind(&dest_code)
        .bind(transfer_id)
        .bind(expiry)
        .bind(qty_rec)
        .bind(dest_val)
        .bind(unit_cost)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;

        if qty_rec > Decimal::ZERO {
            sqlx::query(
                "INSERT INTO stock_movements \
                    (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                     movement_type, qty_delta, value_delta, ref_table, ref_id, \
                     idempotency_key, created_by_user_id) \
                 VALUES ($1,$2,$3,$4,$5,'TRANSFER_IN'::stock_movement_type,$6,$7,\
                         'stock_transfers',$8,$9,$10)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(to_outlet_id)
            .bind(dest_lot_id)
            .bind(item_id)
            .bind(qty_rec)
            .bind(dest_val)
            .bind(transfer_id)
            .bind(format!("{idem_key}:in:{idx}"))
            .bind(actor_user_id)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }

        if qty_rec < qty_sent {
            let Some(reason_id) = override_line.and_then(|x| x.waste_reason_id) else {
                return Err(AppError::validation(
                    "waste_reason_id",
                    "Selisih kurang saat terima transfer wajib memilih waste_reason_id",
                ));
            };
            let shrink_qty = round_scale4(qty_sent - qty_rec);
            sqlx::query(
                "INSERT INTO lot_write_offs \
                    (id, tenant_id, outlet_id, inventory_lot_id, waste_reason_id, \
                     qty_written_off, value_written_off, source_context, notes, idempotency_key) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,'SPOILAGE'::write_off_source_context,\
                         'Susut perjalanan transfer antar-outlet',$8)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(to_outlet_id)
            .bind(dest_lot_id)
            .bind(reason_id)
            .bind(shrink_qty)
            .bind(round_scale4(shrink_qty * unit_cost))
            .bind(format!("{idem_key}:shrink:{idx}"))
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }

        sqlx::query(
            "UPDATE stock_transfer_items SET dest_lot_id=$3, qty_received=$4, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(ti_id)
        .bind(tenant_id)
        .bind(dest_lot_id)
        .bind(qty_rec)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    sqlx::query(
        "UPDATE stock_transfers SET status='RECEIVED'::stock_transfer_status, \
         received_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
    )
    .bind(transfer_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    load_transfer_in_tx(tx, tenant_id, transfer_id).await
}
