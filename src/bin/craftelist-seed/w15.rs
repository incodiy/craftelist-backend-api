use chrono::Utc;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::{AppError, AppResult};
use craftelist_api::services::payable_service::{
    record_supplier_payment_in_tx, RecordSupplierPaymentRequest,
};

use crate::f1_f2::SeedTenantContext;

fn dec(val: &str) -> Decimal {
    val.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

type SeedTransferLotRow = (
    Uuid,
    Uuid,
    String,
    Option<chrono::NaiveDate>,
    Decimal,
    Decimal,
    Decimal,
);

async fn ensure_dago_location(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<(Uuid, Uuid)> {
    let out_dago: (Uuid,) = sqlx::query_as(
        "SELECT id FROM outlets WHERE tenant_id=$1 AND code='OUT-BDG-02' AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await?;

    let wh_dago: (Uuid,) = sqlx::query_as(
        "SELECT id FROM warehouses WHERE tenant_id=$1 AND outlet_id=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(out_dago.0)
    .fetch_one(&mut **tx)
    .await?;

    let existing_loc: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM storage_locations WHERE tenant_id=$1 AND warehouse_id=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(wh_dago.0)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((lid,)) = existing_loc {
        return Ok((out_dago.0, lid));
    }

    let loc_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name, temperature_zone) \
         VALUES ($1,$2,$3,'RAK-DAGO-01','Rak Kering Cabang Dago','AMBIENT')",
    )
    .bind(loc_id)
    .bind(tenant_id)
    .bind(wh_dago.0)
    .execute(&mut **tx)
    .await?;
    Ok((out_dago.0, loc_id))
}

async fn ensure_seed_opnames(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
) -> AppResult<()> {
    let tenant_id = tctx.oven_tenant_id;
    let wh_main: (Uuid,) = sqlx::query_as(
        "SELECT id FROM warehouses WHERE tenant_id=$1 AND outlet_id=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(tctx.out_pusat_id)
    .fetch_one(&mut **tx)
    .await?;

    let reason_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM waste_reasons WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at ASC LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await?;

    // 1. SEED-OPN-001 (POSTED)
    let opn1_exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM stock_opnames WHERE tenant_id=$1 AND opname_code='SEED-OPN-001'",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    if opn1_exists.is_none() {
        let lot: (Uuid, Uuid, Decimal, Decimal, Decimal) = sqlx::query_as(
            "SELECT id, inventory_item_id, qty_remaining, remaining_value, actual_unit_cost \
             FROM inventory_lots \
             WHERE tenant_id=$1 AND outlet_id=$2 AND qty_remaining >= 100 AND deleted_at IS NULL \
             ORDER BY created_at ASC LIMIT 1 FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(tctx.out_pusat_id)
        .fetch_one(&mut **tx)
        .await?;
        let (lot_id, item_id, sys_qty, cur_val, unit_cost) = lot;
        let shrink = dec("5");
        let counted = round_scale4(sys_qty - shrink);
        let new_val = round_scale4(counted * unit_cost);
        let val_delta = round_scale4(new_val - cur_val);
        let opn_id = Uuid::now_v7();

        sqlx::query(
            "INSERT INTO stock_opnames (id, tenant_id, outlet_id, warehouse_id, opname_code, status, posted_at) \
             VALUES ($1,$2,$3,$4,'SEED-OPN-001','POSTED'::stock_opname_status,NOW())",
        )
        .bind(opn_id)
        .bind(tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(wh_main.0)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO stock_opname_lines \
                (id, tenant_id, stock_opname_id, inventory_lot_id, system_qty, counted_qty, variance_qty, waste_reason_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(opn_id)
        .bind(lot_id)
        .bind(sys_qty)
        .bind(counted)
        .bind(round_scale4(-shrink))
        .bind(reason_id)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "UPDATE inventory_lots SET qty_remaining=$3, remaining_value=$4, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(lot_id)
        .bind(tenant_id)
        .bind(counted)
        .bind(new_val)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
                 qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'OPNAME_ADJ'::stock_movement_type,$6,$7,'stock_opnames',$8,'seed-w15-opn1-adj',$9) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(lot_id)
        .bind(item_id)
        .bind(round_scale4(-shrink))
        .bind(val_delta)
        .bind(opn_id)
        .bind(tctx.owner_id)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO lot_write_offs \
                (id, tenant_id, outlet_id, inventory_lot_id, waste_reason_id, qty_written_off, \
                 value_written_off, source_context, notes, idempotency_key) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,'SPOILAGE'::write_off_source_context,\
                     'Selisih hitung fisik stock opname SEED-OPN-001','seed-w15-opn1-wo') \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(lot_id)
        .bind(reason_id)
        .bind(shrink)
        .bind(round_scale4((-val_delta).max(Decimal::ZERO)))
        .execute(&mut **tx)
        .await?;
    }

    // 2. SEED-OPN-002 (DRAFT, ready for interactive Posting in UI)
    let opn2_exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM stock_opnames WHERE tenant_id=$1 AND opname_code='SEED-OPN-002'",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    if opn2_exists.is_none() {
        let lot: (Uuid, Decimal) = sqlx::query_as(
            "SELECT id, qty_remaining FROM inventory_lots \
             WHERE tenant_id=$1 AND outlet_id=$2 AND qty_remaining >= 50 AND deleted_at IS NULL \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(tenant_id)
        .bind(tctx.out_pusat_id)
        .fetch_one(&mut **tx)
        .await?;
        let opn_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO stock_opnames (id, tenant_id, outlet_id, warehouse_id, opname_code, status) \
             VALUES ($1,$2,$3,$4,'SEED-OPN-002','DRAFT'::stock_opname_status)",
        )
        .bind(opn_id)
        .bind(tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(wh_main.0)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO stock_opname_lines \
                (id, tenant_id, stock_opname_id, inventory_lot_id, system_qty, counted_qty, variance_qty) \
             VALUES ($1,$2,$3,$4,$5,$5,0)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(opn_id)
        .bind(lot.0)
        .bind(lot.1)
        .execute(&mut **tx)
        .await?;
    }

    Ok(())
}

async fn ensure_seed_transfers(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    out_dago_id: Uuid,
    dago_loc_id: Uuid,
) -> AppResult<()> {
    let tenant_id = tctx.oven_tenant_id;
    let today = Utc::now().date_naive();

    // 1. SEED-TRF-001 (RECEIVED at OUT-BDG-02)
    let trf1_exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM stock_transfers WHERE tenant_id=$1 AND transfer_code='SEED-TRF-001'",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    if trf1_exists.is_none() {
        let lot: SeedTransferLotRow =
            sqlx::query_as(
                "SELECT id, inventory_item_id, lot_code, expiry_date, qty_remaining, remaining_value, actual_unit_cost \
                 FROM inventory_lots \
                 WHERE tenant_id=$1 AND outlet_id=$2 AND qty_remaining >= 200 \
                   AND (expiry_date IS NULL OR expiry_date > $3) AND deleted_at IS NULL \
                 ORDER BY created_at ASC LIMIT 1 FOR UPDATE",
            )
            .bind(tenant_id)
            .bind(tctx.out_pusat_id)
            .bind(today)
            .fetch_one(&mut **tx)
            .await?;
        let (src_lot_id, item_id, src_code, expiry, cur_qty, cur_val, unit_cost) = lot;
        let qty_sent = dec("50");
        let new_src_qty = round_scale4(cur_qty - qty_sent);
        let new_src_val = round_scale4(new_src_qty * unit_cost);
        let val_moved = round_scale4(cur_val - new_src_val);
        let trf_id = Uuid::now_v7();
        let dest_lot_id = Uuid::now_v7();

        sqlx::query(
            "UPDATE inventory_lots SET qty_remaining=$3, remaining_value=$4, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(src_lot_id)
        .bind(tenant_id)
        .bind(new_src_qty)
        .bind(new_src_val)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO inventory_lots \
                (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                 source_type, source_ref_id, expiry_date, qty_initial, qty_remaining, \
                 initial_total_value, remaining_value, actual_unit_cost) \
             VALUES ($1,$2,$3,$4,$5,$6,'TRANSFER'::inventory_lot_source_type,$7,$8,$9,$9,$10,$10,$11)",
        )
        .bind(dest_lot_id)
        .bind(tenant_id)
        .bind(out_dago_id)
        .bind(dago_loc_id)
        .bind(item_id)
        .bind(format!("{src_code}-SEED-TRF-001"))
        .bind(trf_id)
        .bind(expiry)
        .bind(qty_sent)
        .bind(val_moved)
        .bind(unit_cost)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO stock_transfers \
                (id, tenant_id, transfer_code, from_outlet_id, to_outlet_id, status, shipped_at, received_at) \
             VALUES ($1,$2,'SEED-TRF-001',$3,$4,'RECEIVED'::stock_transfer_status,NOW(),NOW())",
        )
        .bind(trf_id)
        .bind(tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(out_dago_id)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO stock_transfer_items \
                (id, tenant_id, stock_transfer_id, source_lot_id, dest_lot_id, qty_sent, qty_received) \
             VALUES ($1,$2,$3,$4,$5,$6,$6)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(trf_id)
        .bind(src_lot_id)
        .bind(dest_lot_id)
        .bind(qty_sent)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
                 qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'TRANSFER_OUT'::stock_movement_type,$6,$7,'stock_transfers',$8,'seed-w15-trf1-out',$9) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(src_lot_id)
        .bind(item_id)
        .bind(round_scale4(-qty_sent))
        .bind(round_scale4(-val_moved))
        .bind(trf_id)
        .bind(tctx.owner_id)
        .execute(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
                 qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'TRANSFER_IN'::stock_movement_type,$6,$7,'stock_transfers',$8,'seed-w15-trf1-in',$9) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(out_dago_id)
        .bind(dest_lot_id)
        .bind(item_id)
        .bind(qty_sent)
        .bind(val_moved)
        .bind(trf_id)
        .bind(tctx.owner_id)
        .execute(&mut **tx)
        .await?;
    }

    Ok(())
}

async fn ensure_seed_supplier_payment(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
) -> AppResult<()> {
    let tenant_id = tctx.oven_tenant_id;
    let po3: Option<(Uuid, Decimal, Decimal)> = sqlx::query_as(
        "SELECT id, total_amount, paid_amount FROM purchase_orders \
         WHERE tenant_id=$1 AND po_number='SEED-PO-003' AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((po_id, total_amt, paid_amt)) = po3 else {
        return Err(AppError::Internal("SEED-PO-003 missing".to_owned()));
    };

    let pm_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM payment_methods WHERE tenant_id=$1 AND code='TRF-BCA' AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await?;

    let rem = round_scale4(total_amt - paid_amt);
    if rem <= Decimal::ZERO {
        return Ok(());
    }
    let partial_amt = round_scale4((total_amt * dec("0.25")).min(rem));
    if partial_amt <= Decimal::ZERO {
        return Ok(());
    }

    let owner_row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT user_id FROM tenant_memberships WHERE tenant_id=$1 AND role='OWNER'::tenant_member_role AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let actor_id = owner_row.map(|r| r.0).unwrap_or(Uuid::nil());

    let _ = record_supplier_payment_in_tx(
        tx,
        tenant_id,
        actor_id,
        po_id,
        "seed-w15-suppay-001",
        &RecordSupplierPaymentRequest {
            payment_method_id: pm_id,
            amount: partial_amt,
            paid_at: Some(Utc::now()),
            proof_asset_id: None,
            notes: Some("Cicilan pertama hutang supplier SEED-PO-003 (PRD-F-31)".to_owned()),
        },
    )
    .await?;
    Ok(())
}

pub async fn run_w15_6a(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    with_tenant_tx(
        pool,
        tctx.oven_tenant_id,
        tctx.owner_id,
        |mut tx| async move {
            let (out_dago_id, dago_loc_id) =
                ensure_dago_location(&mut tx, tctx.oven_tenant_id).await?;
            ensure_seed_opnames(&mut tx, tctx).await?;
            ensure_seed_transfers(&mut tx, tctx, out_dago_id, dago_loc_id).await?;
            ensure_seed_supplier_payment(&mut tx, tctx).await?;
            Ok(((), tx))
        },
    )
    .await
}
