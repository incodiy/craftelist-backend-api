//! Receive transfer transaction preserving exact `shipped_value` (`ADR-015`)
//! and reconciling transit shrinkage with paired `TRANSFER_IN` + `WRITE_OFF` movements (`Enh-24`).

use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::inventory_common::{
    advisory_xact_lock_idem, assert_active_waste_reason_in_tx, format_transfer_dest_lot_code,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::transfer_service::{
    load_transfer_in_tx, ReceiveTransferRequest, StockTransferDto,
};

pub async fn receive_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    transfer_id: Uuid,
    idem_key: &str,
    req: &ReceiveTransferRequest,
    cost_visible: bool,
) -> AppResult<(StockTransferDto, bool)> {
    advisory_xact_lock_idem(tx, tenant_id, "trf-rec", idem_key).await?;

    let hdr: Option<(Uuid, String, String, Option<String>)> = sqlx::query_as(
        "SELECT to_outlet_id, transfer_code, status::text, receive_idempotency_key \
         FROM stock_transfers WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(transfer_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((to_outlet_id, transfer_code, status, stored_idem)) = hdr else {
        return Err(AppError::NotFound("Mutasi transfer stok tidak ditemukan".to_owned()));
    };
    if status == "RECEIVED" && stored_idem.as_deref() == Some(idem_key) {
        let dto = load_transfer_in_tx(tx, tenant_id, transfer_id, cost_visible).await?;
        return Ok((dto, true));
    }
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
    .bind(req.dest_storage_location_id).bind(tenant_id).bind(to_outlet_id)
    .fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if loc_ok.is_none() {
        return Err(AppError::NotFound(
            "Lokasi simpan tujuan tidak ditemukan pada outlet penerima".to_owned(),
        ));
    }

    let items: Vec<(Uuid, Uuid, Decimal, Option<Decimal>)> = sqlx::query_as(
        "SELECT id, source_lot_id, qty_sent, shipped_value FROM stock_transfer_items \
         WHERE tenant_id=$1 AND stock_transfer_id=$2 AND deleted_at IS NULL \
         ORDER BY source_lot_id ASC",
    )
    .bind(tenant_id).bind(transfer_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    for (idx, (ti_id, src_lot_id, qty_sent, shipped_val_opt)) in items.into_iter().enumerate() {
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
            .bind(src_lot_id).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

        let val_out = match shipped_val_opt {
            Some(v) => v,
            None => {
                let row: Option<(Decimal,)> = sqlx::query_as(
                    "SELECT -value_delta FROM stock_movements \
                     WHERE tenant_id=$1 AND ref_table='stock_transfers' AND ref_id=$2 \
                       AND inventory_lot_id=$3 AND movement_type='TRANSFER_OUT'::stock_movement_type LIMIT 1",
                )
                .bind(tenant_id).bind(transfer_id).bind(src_lot_id)
                .fetch_optional(&mut **tx).await.map_err(map_db_err)?;
                row.map(|r| r.0).unwrap_or_else(|| round_scale4(qty_sent * unit_cost))
            }
        };

        let (dest_rem_val, shrink_val) = if qty_rec == qty_sent {
            (val_out, Decimal::ZERO)
        } else if qty_rec == Decimal::ZERO {
            (Decimal::ZERO, val_out)
        } else {
            let prop = round_scale4((val_out * qty_rec) / qty_sent).min(val_out);
            (prop, round_scale4(val_out - prop))
        };

        let dest_lot_id = Uuid::now_v7();
        let dest_code = format_transfer_dest_lot_code(&src_code, &transfer_code);
        let eff_unit_cost = if qty_sent > Decimal::ZERO {
            round_scale4(val_out / qty_sent)
        } else {
            unit_cost
        };

        sqlx::query(
            "INSERT INTO inventory_lots \
                (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                 source_type, source_ref_id, expiry_date, qty_initial, qty_remaining, \
                 initial_total_value, remaining_value, actual_unit_cost) \
             VALUES ($1,$2,$3,$4,$5,$6,'TRANSFER'::inventory_lot_source_type,$7,$8,$9,$10,$11,$12,$13)",
        )
        .bind(dest_lot_id).bind(tenant_id).bind(to_outlet_id).bind(req.dest_storage_location_id)
        .bind(item_id).bind(&dest_code).bind(transfer_id).bind(expiry)
        .bind(qty_sent).bind(qty_rec).bind(val_out).bind(dest_rem_val).bind(eff_unit_cost)
        .execute(&mut **tx).await.map_err(map_db_err)?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                 movement_type, qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'TRANSFER_IN'::stock_movement_type,$6,$7,'stock_transfers',$8,$9,$10)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(to_outlet_id).bind(dest_lot_id)
        .bind(item_id).bind(qty_sent).bind(val_out).bind(transfer_id)
        .bind(format!("{idem_key}:in:{idx}")).bind(actor_user_id)
        .execute(&mut **tx).await.map_err(map_db_err)?;

        if qty_rec < qty_sent {
            let Some(reason_id) = override_line.and_then(|x| x.waste_reason_id) else {
                return Err(AppError::validation(
                    "waste_reason_id",
                    "Selisih kurang saat terima transfer wajib memilih waste_reason_id",
                ));
            };
            let _ = assert_active_waste_reason_in_tx(tx, tenant_id, reason_id).await?;
            let shrink_qty = round_scale4(qty_sent - qty_rec);
            let wo_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO lot_write_offs \
                    (id, tenant_id, outlet_id, inventory_lot_id, waste_reason_id, \
                     qty_written_off, value_written_off, source_context, notes, idempotency_key, created_by_user_id) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,'SPOILAGE'::write_off_source_context,\
                         'Susut perjalanan transfer antar-outlet',$8,$9)",
            )
            .bind(wo_id).bind(tenant_id).bind(to_outlet_id).bind(dest_lot_id)
            .bind(reason_id).bind(shrink_qty).bind(shrink_val)
            .bind(format!("{idem_key}:shrink:{idx}")).bind(actor_user_id)
            .execute(&mut **tx).await.map_err(map_db_err)?;

            sqlx::query(
                "INSERT INTO stock_movements \
                    (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, \
                     movement_type, qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
                 VALUES ($1,$2,$3,$4,$5,'WRITE_OFF'::stock_movement_type,$6,$7,'lot_write_offs',$8,$9,$10)",
            )
            .bind(Uuid::now_v7()).bind(tenant_id).bind(to_outlet_id).bind(dest_lot_id)
            .bind(item_id).bind(-shrink_qty).bind(-shrink_val).bind(wo_id)
            .bind(format!("{idem_key}:shrink-mov:{idx}")).bind(actor_user_id)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            if shrink_val > Decimal::ZERO {
                use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
                let _ = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, Some(to_outlet_id), MappedEventJournalInput {
                    actor_user_id, event_type: "waste_write_off", entry_date: chrono::Utc::now().date_naive(),
                    amount: shrink_val, description: "Susut perjalanan transfer antar-outlet",
                    idempotency_key: &format!("wo-gl-{wo_id}"),
                }).await?;
            }
        }

        sqlx::query(
            "UPDATE stock_transfer_items SET dest_lot_id=$3, qty_received=$4, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
        )
        .bind(ti_id).bind(tenant_id).bind(dest_lot_id).bind(qty_rec)
        .execute(&mut **tx).await.map_err(map_db_err)?;
    }

    sqlx::query(
        "UPDATE stock_transfers SET status='RECEIVED'::stock_transfer_status, \
         received_at=NOW(), receive_idempotency_key=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
    )
    .bind(transfer_id).bind(tenant_id).bind(idem_key)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    let dto = load_transfer_in_tx(tx, tenant_id, transfer_id, cost_visible).await?;
    Ok((dto, false))
}
