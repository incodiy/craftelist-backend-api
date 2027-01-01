use std::collections::HashSet;

use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::inventory_common::{
    advisory_xact_lock_idem, assert_active_waste_reason_in_tx, clean_optional_note,
    resolve_opname_write_off_context,
};
use crate::services::opname_service::{
    load_opname_in_tx, CreateOpnameLineInput, StockOpnameDto, UpdateOpnameRequest,
};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

pub async fn validate_and_insert_opname_lines_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
    outlet_id: Uuid,
    warehouse_id: Uuid,
    lines: &[CreateOpnameLineInput],
) -> AppResult<()> {
    if lines.is_empty() {
        return Err(AppError::validation(
            "lines",
            "Minimal 1 lot wajib dihitung pada sesi stock opname",
        ));
    }

    let mut seen_lots = HashSet::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        if !seen_lots.insert(line.inventory_lot_id) {
            return Err(AppError::validation(
                "lines",
                format!("Baris {}: lot duplikat dalam satu sesi stock opname", idx + 1),
            ));
        }
        if line.counted_qty < Decimal::ZERO {
            return Err(AppError::validation(
                "counted_qty",
                format!("Baris {}: kuantitas hitung fisik tidak boleh negatif", idx + 1),
            ));
        }
        let lot: Option<(Decimal,)> = sqlx::query_as(
            "SELECT il.qty_remaining \
             FROM inventory_lots il \
             JOIN storage_locations sl ON sl.id = il.storage_location_id AND sl.tenant_id = il.tenant_id \
             WHERE il.id=$1 AND il.tenant_id=$2 AND il.outlet_id=$3 \
               AND sl.warehouse_id=$4 AND il.deleted_at IS NULL AND sl.deleted_at IS NULL",
        )
        .bind(line.inventory_lot_id)
        .bind(tenant_id)
        .bind(outlet_id)
        .bind(warehouse_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((sys_qty,)) = lot else {
            return Err(AppError::validation(
                "inventory_lot_id",
                format!(
                    "Baris {}: lot tidak ditemukan pada gudang & outlet terpilih",
                    idx + 1
                ),
            ));
        };

        let counted = round_scale4(line.counted_qty);
        let variance = round_scale4(counted - sys_qty);
        if variance < Decimal::ZERO {
            let Some(reason_id) = line.waste_reason_id else {
                return Err(AppError::validation(
                    "waste_reason_id",
                    format!(
                        "Baris {}: selisih stok kurang (minus) wajib memilih alasan waste",
                        idx + 1
                    ),
                ));
            };
            let _ = assert_active_waste_reason_in_tx(tx, tenant_id, reason_id).await?;
        } else if let Some(reason_id) = line.waste_reason_id {
            let _ = assert_active_waste_reason_in_tx(tx, tenant_id, reason_id).await?;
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

    Ok(())
}

pub async fn update_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
    req: &UpdateOpnameRequest,
    cost_visible: bool,
) -> AppResult<StockOpnameDto> {
    let hdr: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT outlet_id, warehouse_id, status::text FROM stock_opnames \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((outlet_id, warehouse_id, status)) = hdr else {
        return Err(AppError::NotFound(
            "Sesi stock opname tidak ditemukan".to_owned(),
        ));
    };
    if status != "DRAFT" && status != "COUNTING" {
        return Err(AppError::Conflict(format!(
            "Sesi stock opname berstatus {status} tidak dapat diubah"
        )));
    }

    sqlx::query(
        "UPDATE stock_opname_lines SET deleted_at=NOW(), updated_at=NOW() \
         WHERE tenant_id=$1 AND stock_opname_id=$2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(opname_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    validate_and_insert_opname_lines_in_tx(
        tx,
        tenant_id,
        opname_id,
        outlet_id,
        warehouse_id,
        &req.lines,
    )
    .await?;

    if req.notes.is_some() {
        let notes = clean_optional_note(req.notes.as_deref());
        sqlx::query(
            "UPDATE stock_opnames SET notes=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
        )
        .bind(opname_id)
        .bind(tenant_id)
        .bind(notes)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    load_opname_in_tx(tx, tenant_id, opname_id, cost_visible).await
}

pub async fn cancel_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
    cost_visible: bool,
) -> AppResult<StockOpnameDto> {
    let hdr: Option<(String,)> = sqlx::query_as(
        "SELECT status::text FROM stock_opnames \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((status,)) = hdr else {
        return Err(AppError::NotFound(
            "Sesi stock opname tidak ditemukan".to_owned(),
        ));
    };
    if status != "DRAFT" && status != "COUNTING" {
        return Err(AppError::Conflict(format!(
            "Sesi stock opname berstatus {status} tidak dapat dibatalkan"
        )));
    }

    sqlx::query(
        "UPDATE stock_opnames SET status='CANCELLED'::stock_opname_status, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    load_opname_in_tx(tx, tenant_id, opname_id, cost_visible).await
}

pub async fn post_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    opname_id: Uuid,
    idem_key: &str,
    accept_drift: bool,
    cost_visible: bool,
) -> AppResult<(StockOpnameDto, bool)> {
    advisory_xact_lock_idem(tx, tenant_id, "opn-post", idem_key).await?;

    let hdr: Option<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT outlet_id, status::text, idempotency_key FROM stock_opnames \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((outlet_id, status, stored_idem)) = hdr else {
        return Err(AppError::NotFound(
            "Sesi stock opname tidak ditemukan".to_owned(),
        ));
    };

    if status == "POSTED" && stored_idem.as_deref() == Some(idem_key) {
        let dto = load_opname_in_tx(tx, tenant_id, opname_id, cost_visible).await?;
        return Ok((dto, true));
    }
    if status != "DRAFT" && status != "COUNTING" {
        return Err(AppError::Conflict(format!(
            "Sesi stock opname berstatus {status} tidak dapat diposting ulang"
        )));
    }

    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    // Deterministic ORDER BY inventory_lot_id ASC prevents AB-BA deadlocks across concurrent sessions.
    let lines: Vec<(Uuid, Uuid, Decimal, Decimal, Option<Uuid>)> = sqlx::query_as(
        "SELECT id, inventory_lot_id, system_qty, counted_qty, waste_reason_id \
         FROM stock_opname_lines \
         WHERE tenant_id=$1 AND stock_opname_id=$2 AND deleted_at IS NULL \
         ORDER BY inventory_lot_id ASC",
    )
    .bind(tenant_id)
    .bind(opname_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for (idx, (line_id, lot_id, draft_sys_qty, counted_qty, waste_reason_id)) in
        lines.into_iter().enumerate()
    {
        let (item_id, cur_qty, cur_val, unit_cost, expiry_date): (
            Uuid,
            Decimal,
            Decimal,
            Decimal,
            Option<chrono::NaiveDate>,
        ) = sqlx::query_as(
            "SELECT inventory_item_id, qty_remaining, remaining_value, actual_unit_cost, expiry_date \
             FROM inventory_lots WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        )
        .bind(lot_id)
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;

        if !accept_drift && cur_qty != draft_sys_qty {
            return Err(AppError::Conflict(format!(
                "Saldo sistem lot berubah sejak draf dibuat ({draft_sys_qty} -> {cur_qty}). Perbarui hitungan fisik atau konfirmasi lanjutkan dengan drift."
            )));
        }

        let variance = round_scale4(counted_qty - cur_qty);
        // ADR-015: proportional remaining_value absorbs residual rounding (0g == Rp 0).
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
            let _ = assert_active_waste_reason_in_tx(tx, tenant_id, reason_id).await?;
            let wo_ctx = resolve_opname_write_off_context(expiry_date, today);
            let wo_val = round_scale4((-val_delta).max(Decimal::ZERO));
            sqlx::query(
                "INSERT INTO lot_write_offs \
                    (id, tenant_id, outlet_id, inventory_lot_id, waste_reason_id, \
                     qty_written_off, value_written_off, source_context, notes, idempotency_key, created_by_user_id) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8::write_off_source_context,\
                         'Selisih kurang stock opname',$9,$10)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(outlet_id)
            .bind(lot_id)
            .bind(reason_id)
            .bind(round_scale4(-variance))
            .bind(wo_val)
            .bind(wo_ctx)
            .bind(format!("{idem_key}:wo:{idx}"))
            .bind(actor_user_id)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
            if wo_val > Decimal::ZERO {
                use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
                let _ = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, Some(outlet_id), MappedEventJournalInput {
                    actor_user_id, event_type: "stock_opname_adjustment", entry_date: today,
                    amount: wo_val, description: &format!("Penyesuaian kurang opname #{idx}"),
                    idempotency_key: &format!("opn-gl-{opname_id}-{idx}"),
                }).await?;
            }
        }
    }

    sqlx::query(
        "UPDATE stock_opnames SET status='POSTED'::stock_opname_status, posted_at=NOW(), \
         posted_by_user_id=$3, idempotency_key=$4, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(idem_key)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let dto = load_opname_in_tx(tx, tenant_id, opname_id, cost_visible).await?;
    Ok((dto, false))
}
