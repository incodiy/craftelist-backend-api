use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::inventory_common::{advisory_xact_lock_idem, clean_optional_note};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
pub use crate::services::transfer_receive_service::receive_transfer_in_tx;
use crate::services::transfer_service::{
    load_transfer_in_tx, validate_and_insert_transfer_items_in_tx, CreateTransferRequest,
    StockTransferDto, UpdateTransferRequest,
};

pub async fn create_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreateTransferRequest,
    cost_visible: bool,
) -> AppResult<StockTransferDto> {
    if req.from_outlet_id == req.to_outlet_id {
        return Err(AppError::validation(
            "to_outlet_id",
            "Outlet tujuan harus berbeda dengan outlet asal",
        ));
    }
    let (outlet_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM outlets WHERE tenant_id=$1 AND id IN ($2,$3) AND deleted_at IS NULL",
    )
    .bind(tenant_id).bind(req.from_outlet_id).bind(req.to_outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;
    if outlet_cnt != 2 {
        return Err(AppError::NotFound("Outlet asal atau tujuan tidak ditemukan".to_owned()));
    }

    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let transfer_id = Uuid::now_v7();
    let short = &transfer_id.simple().to_string()[24..];
    let code = format!("TRF-{}-{}", today.format("%Y%m%d"), short.to_uppercase());
    let notes = clean_optional_note(req.notes.as_deref());

    sqlx::query(
        "INSERT INTO stock_transfers \
            (id, tenant_id, transfer_code, from_outlet_id, to_outlet_id, status, created_by_user_id, notes) \
         VALUES ($1,$2,$3,$4,$5,'DRAFT'::stock_transfer_status,$6,$7)",
    )
    .bind(transfer_id).bind(tenant_id).bind(&code).bind(req.from_outlet_id)
    .bind(req.to_outlet_id).bind(actor_user_id).bind(notes)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    validate_and_insert_transfer_items_in_tx(
        tx, tenant_id, transfer_id, req.from_outlet_id, today, &req.items,
    ).await?;
    load_transfer_in_tx(tx, tenant_id, transfer_id, cost_visible).await
}

pub async fn update_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    transfer_id: Uuid,
    req: &UpdateTransferRequest,
    cost_visible: bool,
) -> AppResult<StockTransferDto> {
    let hdr: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT from_outlet_id, status::text FROM stock_transfers \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(transfer_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((from_outlet_id, status)) = hdr else {
        return Err(AppError::NotFound("Mutasi transfer stok tidak ditemukan".to_owned()));
    };
    if status != "DRAFT" {
        return Err(AppError::Conflict(format!(
            "Transfer berstatus {status} tidak dapat diubah (harus DRAFT)"
        )));
    }
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    sqlx::query(
        "UPDATE stock_transfer_items SET deleted_at=NOW(), updated_at=NOW() \
         WHERE tenant_id=$1 AND stock_transfer_id=$2 AND deleted_at IS NULL",
    )
    .bind(tenant_id).bind(transfer_id).execute(&mut **tx).await.map_err(map_db_err)?;
    validate_and_insert_transfer_items_in_tx(
        tx, tenant_id, transfer_id, from_outlet_id, today, &req.items,
    ).await?;
    if req.notes.is_some() {
        let notes = clean_optional_note(req.notes.as_deref());
        sqlx::query("UPDATE stock_transfers SET notes=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
            .bind(transfer_id).bind(tenant_id).bind(notes)
            .execute(&mut **tx).await.map_err(map_db_err)?;
    }
    load_transfer_in_tx(tx, tenant_id, transfer_id, cost_visible).await
}

pub async fn ship_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    transfer_id: Uuid,
    idem_key: &str,
    cost_visible: bool,
) -> AppResult<(StockTransferDto, bool)> {
    advisory_xact_lock_idem(tx, tenant_id, "trf-ship", idem_key).await?;

    let hdr: Option<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT from_outlet_id, status::text, ship_idempotency_key FROM stock_transfers \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(transfer_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((from_outlet_id, status, stored_idem)) = hdr else {
        return Err(AppError::NotFound("Mutasi transfer stok tidak ditemukan".to_owned()));
    };
    if status != "DRAFT" && stored_idem.as_deref() == Some(idem_key) {
        let dto = load_transfer_in_tx(tx, tenant_id, transfer_id, cost_visible).await?;
        return Ok((dto, true));
    }
    if status != "DRAFT" {
        return Err(AppError::Conflict(format!(
            "Transfer berstatus {status} tidak dapat dikirim (harus DRAFT)"
        )));
    }

    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    // Deterministic ORDER BY source_lot_id ASC prevents AB-BA deadlocks across concurrent requests.
    let items: Vec<(Uuid, Uuid, Decimal)> = sqlx::query_as(
        "SELECT id, source_lot_id, qty_sent FROM stock_transfer_items \
         WHERE tenant_id=$1 AND stock_transfer_id=$2 AND deleted_at IS NULL \
         ORDER BY source_lot_id ASC",
    )
    .bind(tenant_id).bind(transfer_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    for (idx, (ti_id, lot_id, qty_sent)) in items.into_iter().enumerate() {
        let (item_id, cur_qty, cur_val, expiry): (Uuid, Decimal, Decimal, Option<NaiveDate>) =
            sqlx::query_as(
                "SELECT inventory_item_id, qty_remaining, remaining_value, expiry_date \
                 FROM inventory_lots WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(lot_id).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

        if let Some(exp) = expiry {
            if exp < today {
                return Err(AppError::Conflict("Lot kedaluwarsa tidak boleh dikirim (SP-02)".to_owned()));
            }
        }
        if qty_sent > cur_qty {
            return Err(AppError::Conflict("Sisa lot sumber tidak mencukupi untuk pengiriman".to_owned()));
        }

        let new_qty = round_scale4(cur_qty - qty_sent);
        let new_val = if new_qty == Decimal::ZERO {
            Decimal::ZERO
        } else if cur_qty > Decimal::ZERO {
            round_scale4((cur_val * new_qty) / cur_qty).min(cur_val)
        } else {
            Decimal::ZERO
        };
        let val_out = round_scale4(cur_val - new_val);

        sqlx::query(
            "UPDATE inventory_lots SET qty_remaining=$3, remaining_value=$4, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
        )
        .bind(lot_id).bind(tenant_id).bind(new_qty).bind(new_val)
        .execute(&mut **tx).await.map_err(map_db_err)?;

        sqlx::query("UPDATE stock_transfer_items SET shipped_value=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
            .bind(ti_id).bind(tenant_id).bind(val_out)
            .execute(&mut **tx).await.map_err(map_db_err)?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                 movement_type, qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'TRANSFER_OUT'::stock_movement_type,$6,$7,'stock_transfers',$8,$9,$10)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(from_outlet_id).bind(lot_id)
        .bind(item_id).bind(round_scale4(-qty_sent)).bind(round_scale4(-val_out))
        .bind(transfer_id).bind(format!("{idem_key}:out:{idx}")).bind(actor_user_id)
        .execute(&mut **tx).await.map_err(map_db_err)?;

        if val_out > Decimal::ZERO {
            use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
            let _ = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, Some(from_outlet_id), MappedEventJournalInput {
                actor_user_id, event_type: "stock_transfer_inter_outlet", entry_date: today,
                amount: val_out, description: &format!("Transfer antar-outlet lot #{idx}"),
                idempotency_key: &format!("trf-gl-{transfer_id}-{idx}"),
            }).await?;
        }
    }

    sqlx::query(
        "UPDATE stock_transfers SET status='IN_TRANSIT'::stock_transfer_status, \
         shipped_at=NOW(), ship_idempotency_key=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
    )
    .bind(transfer_id).bind(tenant_id).bind(idem_key)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    let dto = load_transfer_in_tx(tx, tenant_id, transfer_id, cost_visible).await?;
    Ok((dto, false))
}

pub async fn cancel_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    transfer_id: Uuid,
    idem_key: &str,
    cost_visible: bool,
) -> AppResult<StockTransferDto> {
    advisory_xact_lock_idem(tx, tenant_id, "trf-cancel", idem_key).await?;

    let hdr: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT from_outlet_id, status::text FROM stock_transfers \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(transfer_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((from_outlet_id, status)) = hdr else {
        return Err(AppError::NotFound("Mutasi transfer stok tidak ditemukan".to_owned()));
    };
    if status == "RECEIVED" || status == "CANCELLED" {
        return Err(AppError::Conflict(format!(
            "Transfer berstatus {status} tidak dapat dibatalkan"
        )));
    }

    if status == "IN_TRANSIT" {
        let items: Vec<(Uuid, Decimal, Option<Decimal>)> = sqlx::query_as(
            "SELECT source_lot_id, qty_sent, shipped_value FROM stock_transfer_items \
             WHERE tenant_id=$1 AND stock_transfer_id=$2 AND deleted_at IS NULL ORDER BY source_lot_id ASC",
        )
        .bind(tenant_id).bind(transfer_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;

        for (idx, (lot_id, qty_sent, shipped_val_opt)) in items.into_iter().enumerate() {
            let (item_id, unit_cost): (Uuid, Decimal) = sqlx::query_as(
                "SELECT inventory_item_id, actual_unit_cost FROM inventory_lots WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
            )
            .bind(lot_id).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
            let restore_val = match shipped_val_opt {
                Some(v) => v,
                None => {
                    let row: Option<(Decimal,)> = sqlx::query_as(
                        "SELECT -value_delta FROM stock_movements \
                         WHERE tenant_id=$1 AND ref_table='stock_transfers' AND ref_id=$2 \
                           AND inventory_lot_id=$3 AND movement_type='TRANSFER_OUT'::stock_movement_type LIMIT 1",
                    )
                    .bind(tenant_id).bind(transfer_id).bind(lot_id)
                    .fetch_optional(&mut **tx).await.map_err(map_db_err)?;
                    row.map(|r| r.0).unwrap_or_else(|| round_scale4(qty_sent * unit_cost))
                }
            };
            sqlx::query(
                "UPDATE inventory_lots SET qty_remaining=qty_remaining+$3, remaining_value=remaining_value+$4, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(lot_id).bind(tenant_id).bind(qty_sent).bind(restore_val)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            sqlx::query(
                "INSERT INTO stock_movements \
                    (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                     movement_type, qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
                 VALUES ($1,$2,$3,$4,$5,'VOID_RESTORE'::stock_movement_type,$6,$7,'stock_transfers',$8,$9,$10)",
            )
            .bind(Uuid::now_v7()).bind(tenant_id).bind(from_outlet_id).bind(lot_id)
            .bind(item_id).bind(qty_sent).bind(restore_val).bind(transfer_id)
            .bind(format!("{idem_key}:restore:{idx}")).bind(actor_user_id)
            .execute(&mut **tx).await.map_err(map_db_err)?;
        }
    }

    sqlx::query("UPDATE stock_transfers SET status='CANCELLED'::stock_transfer_status, updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
        .bind(transfer_id).bind(tenant_id).execute(&mut **tx).await.map_err(map_db_err)?;
    load_transfer_in_tx(tx, tenant_id, transfer_id, cost_visible).await
}
