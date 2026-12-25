use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::{AppError, AppResult};

use crate::f1_f2::SeedTenantContext;
use crate::f3::SeedF3Context;

struct PoLine<'a> {
    sku: &'a str,
    qty_base: &'a str,
    expiry_days: i64,
    use_chiller: bool,
    lot_suffix: &'a str,
}

fn dec(val: &str) -> Decimal {
    val.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

struct PurchaseSeed<'a> {
    po_number: &'a str,
    supplier_code: &'a str,
    payment_status: &'a str,
    paid_ratio: Decimal,
    due_offset_days: Option<i64>,
    lines: &'a [PoLine<'a>],
}

async fn ensure_purchase(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    f3: &SeedF3Context,
    spec: PurchaseSeed<'_>,
) -> AppResult<bool> {
    let po_number = spec.po_number;
    let supplier_code = spec.supplier_code;
    let payment_status = spec.payment_status;
    let paid_ratio = spec.paid_ratio;
    let due_offset_days = spec.due_offset_days;
    let lines = spec.lines;
    let exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM purchase_orders WHERE tenant_id = $1 AND po_number = $2 AND deleted_at IS NULL",
    )
    .bind(tctx.oven_tenant_id)
    .bind(po_number)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((existing_po_id,)) = exists {
        // Reconcile legacy seed POs that were created before supplier_payments backfill existed.
        let po_meta: Option<(Decimal, String, Uuid)> = sqlx::query_as(
            "SELECT paid_amount, po_number, outlet_id FROM purchase_orders WHERE id=$1 AND tenant_id=$2",
        )
        .bind(existing_po_id)
        .bind(tctx.oven_tenant_id)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some((existing_paid, po_num, out_id)) = po_meta {
            let sp_cnt: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM supplier_payments WHERE tenant_id=$1 AND purchase_order_id=$2",
            )
            .bind(tctx.oven_tenant_id)
            .bind(existing_po_id)
            .fetch_one(&mut **tx)
            .await?;
            if existing_paid > Decimal::ZERO && sp_cnt.0 == 0 {
                let pm_id: Uuid = sqlx::query_scalar(
                    "SELECT id FROM payment_methods WHERE tenant_id=$1 AND code='TRF-BCA' AND deleted_at IS NULL LIMIT 1",
                )
                .bind(tctx.oven_tenant_id)
                .fetch_one(&mut **tx)
                .await?;
                let pay_id = Uuid::now_v7();
                let pay_idem = format!("seed-{}-init-pay", po_num.to_ascii_lowercase());
                sqlx::query(
                    "INSERT INTO supplier_payments \
                     (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, idempotency_key) \
                     VALUES ($1,$2,$3,$4,$5,NOW(),$6) ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
                )
                .bind(pay_id).bind(tctx.oven_tenant_id).bind(existing_po_id).bind(pm_id).bind(existing_paid).bind(&pay_idem)
                .execute(&mut **tx).await?;
                sqlx::query(
                    "INSERT INTO cash_ledger_entries \
                     (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, \
                      ref_table, ref_id, notes, idempotency_key) \
                     VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,\
                             'SUPPLIER_PAYMENT'::cash_entry_kind,$4,NOW(),'supplier_payments',$5,$6,$7) \
                     ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
                )
                .bind(Uuid::now_v7()).bind(tctx.oven_tenant_id).bind(out_id).bind(existing_paid)
                .bind(pay_id).bind(format!("Pembayaran awal {po_num}")).bind(format!("{pay_idem}:cash"))
                .execute(&mut **tx).await?;
            }
        }
        return Ok(false);
    }

    let supplier_id = *tctx
        .suppliers
        .get(supplier_code)
        .ok_or_else(|| AppError::Internal("supplier missing".to_owned()))?;
    let today = Utc::now().date_naive();
    let due_date = due_offset_days.map(|d| today + Duration::days(d));
    let mut total_amount = Decimal::ZERO;
    for line in lines {
        let unit_cost = f3
            .item_costs
            .get(line.sku)
            .copied()
            .unwrap_or(Decimal::ZERO);
        total_amount += (unit_cost * dec(line.qty_base)).round_dp(4);
    }
    let paid_amount = (total_amount * paid_ratio).round_dp(4);
    let po_id = Uuid::now_v7();

    sqlx::query(
        "INSERT INTO purchase_orders \
         (id, tenant_id, outlet_id, supplier_id, po_number, purchase_date, \
          total_amount, paid_amount, payment_status, due_date, status) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::purchase_payment_status, \
                 $10, 'RECEIVED'::purchase_order_status)",
    )
    .bind(po_id)
    .bind(tctx.oven_tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(supplier_id)
    .bind(po_number)
    .bind(today)
    .bind(total_amount)
    .bind(paid_amount)
    .bind(payment_status)
    .bind(due_date)
    .execute(&mut **tx)
    .await?;

    for line in lines {
        let item_id = *f3
            .items
            .get(line.sku)
            .ok_or_else(|| AppError::Internal("item missing for PO".to_owned()))?;
        let unit_cost = f3
            .item_costs
            .get(line.sku)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let qty = dec(line.qty_base);
        let line_cost = (unit_cost * qty).round_dp(4);
        let expiry = today + Duration::days(line.expiry_days);
        let loc_id = if line.use_chiller {
            tctx.chiller_id
        } else {
            tctx.rak_kering_id
        };
        let lot_code = format!("LOT-{po_number}-{}-{}", line.sku, line.lot_suffix);

        sqlx::query(
            "INSERT INTO purchase_order_items \
             (id, tenant_id, purchase_order_id, inventory_item_id, qty_purchased, \
              qty_base_received, pack_price, actual_total_cost, update_reference_cost, \
              lot_code, expiry_date, storage_location_id) \
             VALUES ($1, $2, $3, $4, 1, $5, $6, $6, FALSE, $7, $8, $9)",
        )
        .bind(Uuid::now_v7())
        .bind(tctx.oven_tenant_id)
        .bind(po_id)
        .bind(item_id)
        .bind(qty)
        .bind(line_cost)
        .bind(&lot_code)
        .bind(expiry)
        .bind(loc_id)
        .execute(&mut **tx)
        .await?;

        let lot_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO inventory_lots \
             (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
              source_type, source_ref_id, expiry_date, qty_initial, qty_remaining, \
              initial_total_value, remaining_value, actual_unit_cost) \
             VALUES ($1, $2, $3, $4, $5, $6, 'PURCHASE'::inventory_lot_source_type, \
                     $7, $8, $9, $9, $10, $10, $11)",
        )
        .bind(lot_id)
        .bind(tctx.oven_tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(loc_id)
        .bind(item_id)
        .bind(&lot_code)
        .bind(po_id)
        .bind(expiry)
        .bind(qty)
        .bind(line_cost)
        .bind(unit_cost)
        .execute(&mut **tx)
        .await?;

        let idem = format!(
            "seed-{}-{}-{}",
            po_number.to_ascii_lowercase(),
            line.sku.to_ascii_lowercase(),
            line.lot_suffix.to_ascii_lowercase()
        );
        sqlx::query(
            "INSERT INTO stock_movements \
             (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
              qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1, $2, $3, $4, $5, 'PURCHASE_IN'::stock_movement_type, \
                     $6, $7, 'purchase_orders', $8, $9, $10) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tctx.oven_tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(lot_id)
        .bind(item_id)
        .bind(qty)
        .bind(line_cost)
        .bind(po_id)
        .bind(&idem)
        .bind(tctx.owner_id)
        .execute(&mut **tx)
        .await?;
    }

    if paid_amount > Decimal::ZERO {
        let pm_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM payment_methods WHERE tenant_id=$1 AND code='TRF-BCA' AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tctx.oven_tenant_id)
        .fetch_one(&mut **tx)
        .await?;
        let pay_id = Uuid::now_v7();
        let pay_idem = format!("seed-{}-init-pay", po_number.to_ascii_lowercase());
        sqlx::query(
            "INSERT INTO supplier_payments \
             (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, idempotency_key) \
             VALUES ($1, $2, $3, $4, $5, NOW(), $6) ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(pay_id)
        .bind(tctx.oven_tenant_id)
        .bind(po_id)
        .bind(pm_id)
        .bind(paid_amount)
        .bind(&pay_idem)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO cash_ledger_entries \
             (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, \
              ref_table, ref_id, notes, idempotency_key) \
             VALUES ($1, $2, $3, 'BISNIS'::expense_allocation, 'OUT'::cash_direction, \
                     'SUPPLIER_PAYMENT'::cash_entry_kind, $4, NOW(), 'supplier_payments', $5, $6, $7) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tctx.oven_tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(paid_amount)
        .bind(pay_id)
        .bind(format!("Pembayaran awal {po_number}"))
        .bind(format!("{pay_idem}:cash"))
        .execute(&mut **tx)
        .await?;
    }
    Ok(true)
}

async fn ensure_batches(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    f3: &SeedF3Context,
) -> AppResult<()> {
    let today = Utc::now().date_naive();
    let bcg_recipe_id = f3.recipes["BCG-REG"];
    let bcg_item_id = f3.items["BCG-REG"];
    let rsk_recipe_id = f3.recipes["RSK-06"];
    let cfp_recipe_id = f3.recipes["CFP-01"];
    let gosong_id = tctx
        .waste_reasons
        .get("GOSONG")
        .copied()
        .ok_or_else(|| AppError::Internal("waste reason GOSONG missing".to_owned()))?;

    // 1. COMPLETED batch producing finished-good lot for BCG-REG
    let b1_exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM production_batches WHERE tenant_id = $1 AND batch_code = 'SEED-BATCH-001' AND deleted_at IS NULL",
    ).bind(tctx.oven_tenant_id).fetch_optional(&mut **tx).await?;
    if b1_exists.is_none() {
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
             VALUES ($1, $2, $3, $4, $5, 'LOT-SEED-BCG-001', 'PRODUCTION'::inventory_lot_source_type, \
                     $6, NOW(), $7, $8, $8, $9, $9, $10)",
        )
        .bind(lot_id).bind(tctx.oven_tenant_id).bind(tctx.out_pusat_id).bind(tctx.etalase_id)
        .bind(bcg_item_id).bind(batch_id).bind(today + Duration::days(7))
        .bind(yield_qty).bind(mat_cost).bind(unit_cogs)
        .execute(&mut **tx).await?;

        sqlx::query(
            "INSERT INTO production_batches \
             (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier, expected_yield_qty, \
              actual_yield_qty, total_actual_material_cost, unit_direct_cogs, waste_spoilage_expense, \
              status, output_lot_id, completed_at) \
             VALUES ($1, $2, $3, $4, 'SEED-BATCH-001', 1, $5, $5, $6, $7, 0, \
                     'COMPLETED'::production_batch_status, $8, NOW())",
        )
        .bind(batch_id).bind(tctx.oven_tenant_id).bind(tctx.out_pusat_id).bind(bcg_recipe_id)
        .bind(yield_qty).bind(mat_cost).bind(unit_cogs).bind(lot_id)
        .execute(&mut **tx).await?;

        sqlx::query(
            "INSERT INTO stock_movements \
             (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
              qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
             VALUES ($1, $2, $3, $4, $5, 'PRODUCTION_OUT'::stock_movement_type, \
                     $6, $7, 'production_batches', $8, 'seed-batch-001-out', $9) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tctx.oven_tenant_id)
        .bind(tctx.out_pusat_id)
        .bind(lot_id)
        .bind(bcg_item_id)
        .bind(yield_qty)
        .bind(mat_cost)
        .bind(batch_id)
        .bind(tctx.owner_id)
        .execute(&mut **tx)
        .await?;
    }

    // 2. PLANNED batch ready to test Check Stock -> Start -> Complete from UI
    sqlx::query(
        "INSERT INTO production_batches \
         (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier, expected_yield_qty, status) \
         VALUES ($1, $2, $3, $4, 'SEED-BATCH-002', 1, 6, 'PLANNED'::production_batch_status) \
         ON CONFLICT (tenant_id, batch_code) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(rsk_recipe_id)
    .execute(&mut **tx)
    .await?;

    // 3. FAILED_WRITTEN_OFF batch (actual_yield = 0, single-source waste AC #5, zero lot_write_offs row)
    sqlx::query(
        "INSERT INTO production_batches \
         (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier, expected_yield_qty, \
          actual_yield_qty, total_actual_material_cost, unit_direct_cogs, waste_spoilage_expense, \
          waste_reason_id, status, completed_at) \
         VALUES ($1, $2, $3, $4, 'SEED-BATCH-003', 1, 4, 0, 48000, 0, 48000, \
                 $5, 'FAILED_WRITTEN_OFF'::production_batch_status, NOW()) \
         ON CONFLICT (tenant_id, batch_code) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(cfp_recipe_id)
    .bind(gosong_id)
    .execute(&mut **tx)
    .await?;

    Ok(())
}

pub async fn run_f4(pool: &PgPool, tctx: &SeedTenantContext, f3: &SeedF3Context) -> AppResult<()> {
    let tctx_c = tctx.clone();
    let f3_c = f3.clone();
    with_tenant_tx(
        pool,
        tctx.oven_tenant_id,
        tctx.owner_id,
        move |mut tx| async move {
            let po1_lines = [
                PoLine { sku: "BHN-01", qty_base: "2500", expiry_days: 45, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-02", qty_base: "1000", expiry_days: 90, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-03", qty_base: "1000", expiry_days: 45, use_chiller: true, lot_suffix: "A" },
                PoLine { sku: "BHN-04", qty_base: "1500", expiry_days: 60, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-05", qty_base: "60", expiry_days: 14, use_chiller: true, lot_suffix: "A" },
                PoLine { sku: "BHN-06", qty_base: "3000", expiry_days: 120, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-07", qty_base: "500", expiry_days: 180, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-08", qty_base: "5000", expiry_days: 90, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-10", qty_base: "500", expiry_days: 90, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-11", qty_base: "500", expiry_days: 90, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-12", qty_base: "500", expiry_days: 60, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-16", qty_base: "500", expiry_days: 60, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "KMS-02", qty_base: "100", expiry_days: 365, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "KMS-04", qty_base: "200", expiry_days: 365, use_chiller: false, lot_suffix: "A" },
                PoLine { sku: "BHN-22", qty_base: "250", expiry_days: 60, use_chiller: false, lot_suffix: "A" },
            ];
            ensure_purchase(
                &mut tx,
                &tctx_c,
                &f3_c,
                PurchaseSeed {
                    po_number: "SEED-PO-001",
                    supplier_code: "SUP-01",
                    payment_status: "LUNAS",
                    paid_ratio: Decimal::ONE,
                    due_offset_days: None,
                    lines: &po1_lines,
                },
            )
            .await?;

            // PARTIAL PO: Keju expiring in +3d (EXPIRING_SOON) & Ragi below threshold (LOW_STOCK)
            let po2_lines = [
                PoLine {
                    sku: "BHN-13",
                    qty_base: "500",
                    expiry_days: 3,
                    use_chiller: true,
                    lot_suffix: "EXP",
                },
                PoLine {
                    sku: "BHN-21",
                    qty_base: "80",
                    expiry_days: 60,
                    use_chiller: false,
                    lot_suffix: "LOW",
                },
            ];
            ensure_purchase(
                &mut tx,
                &tctx_c,
                &f3_c,
                PurchaseSeed {
                    po_number: "SEED-PO-002",
                    supplier_code: "SUP-02",
                    payment_status: "PARTIAL",
                    paid_ratio: dec("0.5"),
                    due_offset_days: Some(7),
                    lines: &po2_lines,
                },
            )
            .await?;

            // TEMPO PO: Susu UHT expired -2d (EXPIRED_PENDING_WRITEOFF) + fresh lot
            let po3_lines = [
                PoLine {
                    sku: "BHN-20",
                    qty_base: "1500",
                    expiry_days: -2,
                    use_chiller: true,
                    lot_suffix: "OLD",
                },
                PoLine {
                    sku: "BHN-20",
                    qty_base: "3000",
                    expiry_days: 20,
                    use_chiller: true,
                    lot_suffix: "NEW",
                },
            ];
            ensure_purchase(
                &mut tx,
                &tctx_c,
                &f3_c,
                PurchaseSeed {
                    po_number: "SEED-PO-003",
                    supplier_code: "SUP-03",
                    payment_status: "TEMPO",
                    paid_ratio: Decimal::ZERO,
                    due_offset_days: Some(14),
                    lines: &po3_lines,
                },
            )
            .await?;

            ensure_batches(&mut tx, &tctx_c, &f3_c).await?;
            Ok(((), tx))
        },
    )
    .await
}
