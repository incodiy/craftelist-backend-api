use chrono::{DateTime, Duration, Utc};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::{AppError, AppResult};

use crate::f1_f2::SeedTenantContext;

fn dec(val: &str) -> Decimal {
    val.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

struct CashEntrySeed<'a> {
    outlet_id: Option<Uuid>,
    expense_cat_code: Option<&'a str>,
    allocation: &'a str,
    direction: &'a str,
    entry_kind: &'a str,
    amount: &'a str,
    occurred_at: DateTime<Utc>,
    notes: &'a str,
    idem_key: &'a str,
}

async fn ensure_expense_cat(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    code: &str,
    name: &str,
    alloc: &str,
) -> AppResult<Uuid> {
    if let Some(id) = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM expense_categories WHERE tenant_id=$1 AND code=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(code)
    .fetch_optional(&mut **tx)
    .await?
    {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation, is_cogs_excluded_operational) \
         VALUES ($1,$2,$3,$4,$5::expense_allocation,TRUE) \
         ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(code)
    .bind(name)
    .bind(alloc)
    .execute(&mut **tx)
    .await?;
    let found: Uuid = sqlx::query_scalar(
        "SELECT id FROM expense_categories WHERE tenant_id=$1 AND code=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(code)
    .fetch_one(&mut **tx)
    .await?;
    Ok(found)
}

async fn ensure_cash_entry(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    s: CashEntrySeed<'_>,
) -> AppResult<()> {
    let cat_id: Option<Uuid> = if let Some(code) = s.expense_cat_code {
        sqlx::query_scalar(
            "SELECT id FROM expense_categories WHERE tenant_id=$1 AND code=$2 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tctx.oven_tenant_id)
        .bind(code)
        .fetch_optional(&mut **tx)
        .await?
    } else {
        None
    };

    sqlx::query(
        "INSERT INTO cash_ledger_entries \
            (id, tenant_id, outlet_id, expense_category_id, allocation, direction, \
             entry_kind, amount, occurred_at, notes, idempotency_key, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5::expense_allocation,$6::cash_direction,$7::cash_entry_kind,\
                 $8,$9,$10,$11,$12) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(s.outlet_id)
    .bind(cat_id)
    .bind(s.allocation)
    .bind(s.direction)
    .bind(s.entry_kind)
    .bind(dec(s.amount))
    .bind(s.occurred_at)
    .bind(s.notes)
    .bind(s.idem_key)
    .bind(tctx.owner_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn ensure_cross_month_refund_order(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let order_no = "SEED-PNL-REFUND-001";
    let exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM orders WHERE tenant_id=$1 AND order_no=$2")
            .bind(tctx.oven_tenant_id)
            .bind(order_no)
            .fetch_optional(&mut **tx)
            .await?;
    if exists.is_some() {
        return Ok(());
    }

    let pm: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM payment_methods WHERE tenant_id=$1 AND code='TUNAI' AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tctx.oven_tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((pm_id,)) = pm else {
        return Err(AppError::Internal(
            "seed payment method TUNAI missing".to_owned(),
        ));
    };

    let completed_at = now - Duration::days(35);
    let refunded_at = now - Duration::days(2);
    let oid = Uuid::now_v7();

    sqlx::query(
        "INSERT INTO orders \
            (id, tenant_id, outlet_id, order_no, channel, order_type, fulfillment_type, \
             status, subtotal_amount, discount_amount, tax_amount, service_charge_amount, \
             delivery_fee_amount, total_amount, deposit_liability_amount, paid_amount, \
             total_direct_cogs_snapshot, total_full_hpp_snapshot, void_reason_kind, \
             refunded_at, completed_at, idempotency_key, notes) \
         VALUES ($1,$2,$3,$4,'WEB_POS'::order_channel,'WALK_IN'::order_type,\
                 'PICKUP'::order_fulfillment_type,'REFUNDED'::order_status,\
                 110000,0,0,0,0,110000,0,110000,70000,78000,\
                 'DAMAGED_FOOD_RETURN'::order_void_reason_kind,$5,$6,$7,\
                 'Sampel refund lintas bulan (PRD-F-13 contra-revenue di paid_at)')",
    )
    .bind(oid)
    .bind(tctx.oven_tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(order_no)
    .bind(refunded_at)
    .bind(completed_at)
    .bind("seed-f7-refund-001")
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO order_payments \
            (id, tenant_id, order_id, payment_method_id, payment_kind, \
             verification_status, amount, idempotency_key, paid_at) \
         VALUES ($1,$2,$3,$4,'FULL'::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,\
                 110000,'seed-f7-refund-001-pay',$5) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(oid)
    .bind(pm_id)
    .bind(completed_at)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO order_payments \
            (id, tenant_id, order_id, payment_method_id, payment_kind, \
             verification_status, amount, idempotency_key, paid_at) \
         VALUES ($1,$2,$3,$4,'REFUND'::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,\
                 55000,'seed-f7-refund-001-ref',$5) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(oid)
    .bind(pm_id)
    .bind(refunded_at)
    .execute(&mut **tx)
    .await?;

    Ok(())
}

async fn ensure_dp_forfeit_order(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let order_no = "SEED-PNL-FORFEIT-001";
    let exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM orders WHERE tenant_id=$1 AND order_no=$2")
            .bind(tctx.oven_tenant_id)
            .bind(order_no)
            .fetch_optional(&mut **tx)
            .await?;
    if exists.is_some() {
        return Ok(());
    }

    let pm: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM payment_methods WHERE tenant_id=$1 AND code='TRF-BCA' AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tctx.oven_tenant_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((pm_id,)) = pm else {
        return Err(AppError::Internal(
            "seed payment method TRF-BCA missing".to_owned(),
        ));
    };

    let oid = Uuid::now_v7();
    let forfeited_at = now - Duration::days(1);

    sqlx::query(
        "INSERT INTO orders \
            (id, tenant_id, outlet_id, order_no, channel, order_type, fulfillment_type, \
             status, subtotal_amount, discount_amount, tax_amount, service_charge_amount, \
             delivery_fee_amount, total_amount, deposit_liability_amount, paid_amount, \
             total_direct_cogs_snapshot, total_full_hpp_snapshot, void_reason_kind, \
             voided_at, idempotency_key, notes) \
         VALUES ($1,$2,$3,$4,'WEB_POS'::order_channel,'PRE_ORDER'::order_type,\
                 'PICKUP'::order_fulfillment_type,'VOIDED'::order_status,\
                 150000,0,0,0,0,150000,0,50000,0,0,\
                 'CUSTOMER_CANCEL_PO'::order_void_reason_kind,$5,'seed-f7-forfeit-001',\
                 'Sampel DP Hangus (PRD-F-13 Pendapatan Lain-Lain)')",
    )
    .bind(oid)
    .bind(tctx.oven_tenant_id)
    .bind(tctx.out_pusat_id)
    .bind(order_no)
    .bind(forfeited_at)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO order_payments \
            (id, tenant_id, order_id, payment_method_id, payment_kind, \
             verification_status, amount, idempotency_key, paid_at) \
         VALUES ($1,$2,$3,$4,'DP_FORFEIT'::order_payment_kind,'AUTO_VERIFIED'::payment_verification_status,\
                 50000,'seed-f7-forfeit-001-dpf',$5) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tctx.oven_tenant_id)
    .bind(oid)
    .bind(pm_id)
    .bind(forfeited_at)
    .execute(&mut **tx)
    .await?;

    Ok(())
}

pub async fn run_f7(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    with_tenant_tx(
        pool,
        tctx.oven_tenant_id,
        tctx.owner_id,
        |mut tx| async move {
            let now = Utc::now();
            let main_outlet = Some(tctx.out_pusat_id);
            let _ = ensure_expense_cat(&mut tx, tctx.oven_tenant_id, "GAS_LPG", "Gas LPG", "BISNIS").await?;
            let _ = ensure_expense_cat(&mut tx, tctx.oven_tenant_id, "LISTRIK_AIR", "Listrik & Air", "BISNIS").await?;
            let _ = ensure_expense_cat(&mut tx, tctx.oven_tenant_id, "UPAH_HARIAN", "Upah Harian", "BISNIS").await?;

            // BISNIS operational expenses (counted in P&L)
            let entries = [
                CashEntrySeed {
                    outlet_id: main_outlet,
                    expense_cat_code: Some("GAS_LPG"),
                    allocation: "BISNIS",
                    direction: "OUT",
                    entry_kind: "OPERATIONAL_EXPENSE",
                    amount: "185000",
                    occurred_at: now - Duration::days(3),
                    notes: "Gas Elpiji 12kg oven produksi utama",
                    idem_key: "seed-f7-cash-gas-001",
                },
                CashEntrySeed {
                    outlet_id: main_outlet,
                    expense_cat_code: Some("LISTRIK_AIR"),
                    allocation: "BISNIS",
                    direction: "OUT",
                    entry_kind: "OPERATIONAL_EXPENSE",
                    amount: "320000",
                    occurred_at: now - Duration::days(2),
                    notes: "Token listrik chiller dan mixer dapur",
                    idem_key: "seed-f7-cash-listrik-001",
                },
                CashEntrySeed {
                    outlet_id: main_outlet,
                    expense_cat_code: Some("UPAH_HARIAN"),
                    allocation: "BISNIS",
                    direction: "OUT",
                    entry_kind: "OPERATIONAL_EXPENSE",
                    amount: "250000",
                    occurred_at: now - Duration::days(1),
                    notes: "Upah asisten baker harian",
                    idem_key: "seed-f7-cash-upah-001",
                },
                // PRIBADI owner draw (strictly isolated from P&L)
                CashEntrySeed {
                    outlet_id: None,
                    expense_cat_code: None,
                    allocation: "PRIBADI",
                    direction: "OUT",
                    entry_kind: "OWNER_DRAW",
                    amount: "450000",
                    occurred_at: now - Duration::days(1),
                    notes: "Kebutuhan rumah tangga owner (terisolasi dari P&L)",
                    idem_key: "seed-f7-cash-pribadi-001",
                },
                // AC #5 cross-month PO deposit liability cash-in (NOT counted as revenue)
                CashEntrySeed {
                    outlet_id: main_outlet,
                    expense_cat_code: None,
                    allocation: "BISNIS",
                    direction: "IN",
                    entry_kind: "PO_DEPOSIT_LIABILITY",
                    amount: "50000",
                    occurred_at: now - Duration::days(31),
                    notes: "Titipan DP Pre-Order lintas bulan (AC #5 — belum diakui Omzet)",
                    idem_key: "seed-f7-cash-dp-001",
                },
            ];
            for entry in entries {
                ensure_cash_entry(&mut tx, tctx, entry).await?;
            }

            ensure_cross_month_refund_order(&mut tx, tctx, now).await?;
            ensure_dp_forfeit_order(&mut tx, tctx, now).await?;

            Ok(((), tx))
        },
    )
    .await
}
