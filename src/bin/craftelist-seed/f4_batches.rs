//! Demo production batch seeding & double-run-safe historical `PRODUCTION_CONSUME`
//! audit reconciliation (`Enh-25`, keeps `qty_remaining == SUM(stock_movements)` at `0` diff).

use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::error::{AppError, AppResult};

use crate::f1_f2::SeedTenantContext;
use crate::f3::SeedF3Context;

fn dec(val: &str) -> Decimal {
    val.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

struct HistLotSeed<'a> {
    batch_id: Uuid,
    raw_item_id: Uuid,
    lot_code: &'a str,
    qty: Decimal,
    total_cost: Decimal,
    idem_suffix: &'a str,
}

async fn ensure_historical_consumed_lot(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    s: HistLotSeed<'_>,
) -> AppResult<()> {
    let existing: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM inventory_lots WHERE tenant_id=$1 AND lot_code=$2 LIMIT 1")
            .bind(tctx.oven_tenant_id)
            .bind(s.lot_code)
            .fetch_optional(&mut **tx)
            .await?;
    let lot_id = if let Some((id,)) = existing {
        id
    } else {
        let id = Uuid::now_v7();
        let unit_cost = if s.qty > Decimal::ZERO {
            (s.total_cost / s.qty).round_dp(4)
        } else {
            Decimal::ZERO
        };
        let storage_loc = tctx.rak_kering_id;
        sqlx::query(
            "INSERT INTO inventory_lots \
                (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                 source_type, produced_at, qty_initial, qty_remaining, \
                 initial_total_value, remaining_value, actual_unit_cost) \
             VALUES ($1,$2,$3,$4,$5,$6,'ADJUSTMENT'::inventory_lot_source_type, \
                     NOW() - INTERVAL '3 days',$7,0,$8,0,$9)",
        )
        .bind(id)
        .bind(tctx.oven_tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(storage_loc)
        .bind(s.raw_item_id)
        .bind(s.lot_code)
        .bind(s.qty)
        .bind(s.total_cost)
        .bind(unit_cost)
        .execute(&mut **tx)
        .await?;
        id
    };

    sqlx::query(
        "INSERT INTO stock_movements \
            (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
             qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,'OPNAME_ADJ'::stock_movement_type,$6,$7,'production_batches',$8,$9,$10) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(lot_id)
    .bind(s.raw_item_id)
    .bind(s.qty)
    .bind(s.total_cost)
    .bind(s.batch_id)
    .bind(format!("seed-{}-in", s.idem_suffix))
    .bind(tctx.owner_id)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO stock_movements \
            (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
             qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,'PRODUCTION_CONSUME'::stock_movement_type,$6,$7,'production_batches',$8,$9,$10) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(lot_id)
    .bind(s.raw_item_id)
    .bind(-s.qty)
    .bind(-s.total_cost)
    .bind(s.batch_id)
    .bind(format!("seed-{}-consume", s.idem_suffix))
    .bind(tctx.owner_id)
    .execute(&mut **tx)
    .await?;

    Ok(())
}

pub async fn ensure_batches(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    f3: &SeedF3Context,
) -> AppResult<()> {
    let today = Utc::now().date_naive();
    let bcg_recipe_id = f3.recipes["BCG-REG"];
    let bcg_item_id = f3.items["BCG-REG"];
    let bhn01_id = f3.items["BHN-01"];
    let rsk_recipe_id = f3.recipes["RSK-06"];
    let cfp_recipe_id = f3.recipes["CFP-01"];
    let gosong_id = tctx
        .waste_reasons
        .get("GOSONG")
        .copied()
        .ok_or_else(|| AppError::Internal("waste reason GOSONG missing".to_owned()))?;

    // 1. COMPLETED batch producing finished-good lot for BCG-REG (multiplier = 4x base = 5 box).
    let b1_row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM production_batches WHERE tenant_id = $1 AND batch_code = 'SEED-BATCH-001' AND deleted_at IS NULL",
    )
    .bind(tctx.oven_tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let batch1_id = if let Some((id,)) = b1_row {
        sqlx::query(
            "UPDATE production_batches SET multiplier = 4, created_by_user_id = COALESCE(created_by_user_id, $2), \
                 completed_by_user_id = COALESCE(completed_by_user_id, $2) WHERE id = $1 AND tenant_id = $3",
        )
        .bind(id)
        .bind(tctx.owner_id)
        .bind(tctx.oven_tenant_id)
        .execute(&mut **tx)
        .await?;
        id
    } else {
        let batch_id = Uuid::now_v7();
        let lot_id = Uuid::now_v7();
        let yield_qty = dec("5");
        let mat_cost = dec("103335.0000");
        let unit_cogs = (mat_cost / yield_qty).round_dp(4);
        sqlx::query(
            "INSERT INTO inventory_lots \
                (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                 source_type, source_ref_id, produced_at, expiry_date, qty_initial, qty_remaining, \
                 initial_total_value, remaining_value, actual_unit_cost) \
             VALUES ($1,$2,$3,$4,$5,'LOT-SEED-BCG-001','PRODUCTION'::inventory_lot_source_type, \
                     $6,NOW(),$7,$8,$8,$9,$9,$10)",
        )
        .bind(lot_id).bind(tctx.oven_tenant_id).bind(tctx.out_pusat_id).bind(tctx.etalase_id)
        .bind(bcg_item_id).bind(batch_id).bind(today + Duration::days(7))
        .bind(yield_qty).bind(mat_cost).bind(unit_cogs)
        .execute(&mut **tx).await?;

        sqlx::query(
            "INSERT INTO production_batches \
                (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier, expected_yield_qty, \
                 actual_yield_qty, total_actual_material_cost, unit_direct_cogs, waste_spoilage_expense, \
                 status, output_lot_id, created_by_user_id, started_at, started_by_user_id, \
                 completed_by_user_id, completed_at) \
             VALUES ($1,$2,$3,$4,'SEED-BATCH-001',4,$5,$5,$6,$7,0, \
                     'COMPLETED'::production_batch_status,$8,$9,NOW() - INTERVAL '2 hours',$9,$9,NOW())",
        )
        .bind(batch_id).bind(tctx.oven_tenant_id).bind(tctx.out_pusat_id).bind(bcg_recipe_id)
        .bind(yield_qty).bind(mat_cost).bind(unit_cogs).bind(lot_id).bind(tctx.owner_id)
        .execute(&mut **tx).await?;

        sqlx::query(
            "INSERT INTO stock_movements \
                (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
                 qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,$4,$5,'PRODUCTION_OUT'::stock_movement_type, \
                     $6,$7,'production_batches',$8,'seed-batch-001-out',$9) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7()).bind(tctx.oven_tenant_id).bind(tctx.out_pusat_id)
        .bind(lot_id).bind(bcg_item_id).bind(yield_qty).bind(mat_cost)
        .bind(batch_id).bind(tctx.owner_id)
        .execute(&mut **tx).await?;
        batch_id
    };

    ensure_historical_consumed_lot(
        tx,
        tctx,
        HistLotSeed {
            batch_id: batch1_id,
            raw_item_id: bhn01_id,
            lot_code: "LOT-HIST-B1-BHN01",
            qty: dec("600"),
            total_cost: dec("103335.0000"),
            idem_suffix: "batch-001",
        },
    )
    .await?;

    // 2. PLANNED batch ready to test Check Stock -> Edit -> Start -> Complete from UI.
    sqlx::query(
        "INSERT INTO production_batches \
            (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier, expected_yield_qty, status, created_by_user_id) \
         VALUES ($1,$2,$3,$4,'SEED-BATCH-002',1,6,'PLANNED'::production_batch_status,$5) \
         ON CONFLICT (tenant_id, batch_code) DO NOTHING",
    )
    .bind(Uuid::now_v7()).bind(tctx.oven_tenant_id).bind(tctx.out_pusat_id)
    .bind(rsk_recipe_id).bind(tctx.owner_id)
    .execute(&mut **tx).await?;

    // 3. FAILED_WRITTEN_OFF batch (single-source waste AC #5, zero lot_write_offs row).
    let b3_row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM production_batches WHERE tenant_id = $1 AND batch_code = 'SEED-BATCH-003' AND deleted_at IS NULL",
    )
    .bind(tctx.oven_tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let batch3_id = if let Some((id,)) = b3_row {
        sqlx::query(
            "UPDATE production_batches SET created_by_user_id = COALESCE(created_by_user_id, $2), \
                 completed_by_user_id = COALESCE(completed_by_user_id, $2) WHERE id = $1 AND tenant_id = $3",
        )
        .bind(id).bind(tctx.owner_id).bind(tctx.oven_tenant_id)
        .execute(&mut **tx).await?;
        id
    } else {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO production_batches \
                (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier, expected_yield_qty, \
                 actual_yield_qty, total_actual_material_cost, unit_direct_cogs, waste_spoilage_expense, \
                 waste_reason_id, status, created_by_user_id, started_at, started_by_user_id, \
                 completed_by_user_id, completed_at) \
             VALUES ($1,$2,$3,$4,'SEED-BATCH-003',1,4,0,48000,0,48000, \
                     $5,'FAILED_WRITTEN_OFF'::production_batch_status,$6,NOW() - INTERVAL '3 hours',$6,$6,NOW())",
        )
        .bind(id).bind(tctx.oven_tenant_id).bind(tctx.out_pusat_id)
        .bind(cfp_recipe_id).bind(gosong_id).bind(tctx.owner_id)
        .execute(&mut **tx).await?;
        id
    };

    ensure_historical_consumed_lot(
        tx,
        tctx,
        HistLotSeed {
            batch_id: batch3_id,
            raw_item_id: bhn01_id,
            lot_code: "LOT-HIST-B3-BHN01",
            qty: dec("600"),
            total_cost: dec("48000.0000"),
            idem_suffix: "batch-003",
        },
    )
    .await?;

    Ok(())
}
