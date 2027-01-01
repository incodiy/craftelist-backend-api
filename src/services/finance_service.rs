//! Dual-Costing Profit & Loss calculation engine (`PRD-F-13`, `AC #5`).
//! Cash Ledger CRUD, summary charts, and append-only reversals live in `finance_ledger_service`.

use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
pub use crate::services::finance_ledger_service::*;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProfitAndLossDto {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub outlet_id: Option<Uuid>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub gross_revenue_completed: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub refund_contra_revenue: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_revenue: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub direct_cogs_actual: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub gross_profit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub business_operational_expense: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub payroll_expense: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub waste_spoilage_expense: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub dp_forfeit_other_income: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_business_profit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub personal_cash_out: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub po_deposit_liability_balance: Decimal,
}

/// Computes the double-count-free Dual-Costing Profit & Loss report (`PRD-F-13`, `AC #5`).
/// `payroll_expense` (`PAYROLL_EXPENSE`) is surfaced separately from `OPERATIONAL_EXPENSE`
/// and both (plus `personal_cash_out`) are computed net of append-only reversals (`OUT - IN`).
pub async fn compute_pnl_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
    outlet_id: Option<Uuid>,
) -> AppResult<ProfitAndLossDto> {
    compute_pnl_filtered_in_tx(tx, tenant_id, date_from, date_to, outlet_id, None).await
}

/// Same P&L engine with optional `channel` filter for order-side metrics (`revenue`, `COGS`, `refund`, `dp_forfeit`).
/// Overhead (`OPERATIONAL_EXPENSE`, `PAYROLL_EXPENSE`, `waste_spoilage_expense`, `personal_cash_out`) remain outlet/tenant-wide.
pub async fn compute_pnl_filtered_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
    outlet_id: Option<Uuid>,
    channel: Option<&str>,
) -> AppResult<ProfitAndLossDto> {
    if date_to < date_from {
        return Err(AppError::validation(
            "date_to",
            "Tanggal akhir tidak boleh lebih awal dari tanggal awal",
        ));
    }

    let (gross_revenue, direct_cogs): (Decimal, Decimal) = sqlx::query_as(
        "SELECT COALESCE(SUM(o.total_amount), 0), COALESCE(SUM(o.total_direct_cogs_snapshot), 0) \
         FROM orders o JOIN tenants t ON t.id = o.tenant_id \
         WHERE o.tenant_id = $1 AND o.status IN ('COMPLETED'::order_status, 'REFUNDED'::order_status) \
           AND o.completed_at IS NOT NULL AND ($4::uuid IS NULL OR o.outlet_id = $4) \
           AND ($5::text IS NULL OR o.channel::text = $5) \
           AND (o.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id).bind(channel)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (refund_contra, dp_forfeit): (Decimal, Decimal) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN op.payment_kind = 'REFUND'::order_payment_kind THEN op.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN op.payment_kind = 'DP_FORFEIT'::order_payment_kind THEN op.amount ELSE 0 END), 0) \
         FROM order_payments op JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN tenants t ON t.id = op.tenant_id \
         WHERE op.tenant_id = $1 AND op.payment_kind IN ('REFUND'::order_payment_kind, 'DP_FORFEIT'::order_payment_kind) \
           AND ($4::uuid IS NULL OR o.outlet_id = $4) AND ($5::text IS NULL OR o.channel::text = $5) \
           AND (op.paid_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id).bind(channel)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (biz_opex, payroll_out, personal_out): (Decimal, Decimal, Decimal) = sqlx::query_as(
        "SELECT \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS'::expense_allocation AND c.entry_kind='OPERATIONAL_EXPENSE'::cash_entry_kind \
                THEN CASE WHEN c.direction='OUT'::cash_direction THEN c.amount ELSE -c.amount END ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='BISNIS'::expense_allocation AND c.entry_kind='PAYROLL_EXPENSE'::cash_entry_kind \
                THEN CASE WHEN c.direction='OUT'::cash_direction THEN c.amount ELSE -c.amount END ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN c.allocation='PRIBADI'::expense_allocation \
                THEN CASE WHEN c.direction='OUT'::cash_direction THEN c.amount ELSE -c.amount END ELSE 0 END), 0) \
         FROM cash_ledger_entries c JOIN tenants t ON t.id = c.tenant_id \
         WHERE c.tenant_id = $1 AND ($4::uuid IS NULL OR c.outlet_id = $4) \
           AND (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (batch_waste,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(pb.waste_spoilage_expense), 0) FROM production_batches pb JOIN tenants t ON t.id = pb.tenant_id \
         WHERE pb.tenant_id = $1 AND pb.deleted_at IS NULL AND pb.completed_at IS NOT NULL \
           AND ($4::uuid IS NULL OR pb.outlet_id = $4) \
           AND (pb.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (lot_waste,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(lw.value_written_off), 0) FROM lot_write_offs lw JOIN tenants t ON t.id = lw.tenant_id \
         WHERE lw.tenant_id = $1 AND ($4::uuid IS NULL OR lw.outlet_id = $4) \
           AND (lw.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (po_deposit_balance,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(o.deposit_liability_amount), 0) FROM orders o \
         WHERE o.tenant_id = $1 AND o.order_type = 'PRE_ORDER'::order_type \
           AND o.status NOT IN ('COMPLETED'::order_status,'VOIDED'::order_status,'REFUNDED'::order_status,'EXPIRED'::order_status) \
           AND ($2::uuid IS NULL OR o.outlet_id = $2) AND ($3::text IS NULL OR o.channel::text = $3)",
    )
    .bind(tenant_id).bind(outlet_id).bind(channel)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let gross_revenue_completed = round_scale4(gross_revenue);
    let refund_contra_revenue = round_scale4(refund_contra);
    let net_revenue = round_scale4(gross_revenue_completed - refund_contra_revenue);
    let direct_cogs_actual = round_scale4(direct_cogs);
    let gross_profit = round_scale4(net_revenue - direct_cogs_actual);
    let business_operational_expense = round_scale4(biz_opex);
    let payroll_expense = round_scale4(payroll_out);
    let waste_spoilage_expense = round_scale4(batch_waste + lot_waste);
    let dp_forfeit_other_income = round_scale4(dp_forfeit);
    let net_business_profit = round_scale4(
        gross_profit - business_operational_expense - payroll_expense - waste_spoilage_expense
            + dp_forfeit_other_income,
    );

    Ok(ProfitAndLossDto {
        date_from,
        date_to,
        outlet_id,
        gross_revenue_completed,
        refund_contra_revenue,
        net_revenue,
        direct_cogs_actual,
        gross_profit,
        business_operational_expense,
        payroll_expense,
        waste_spoilage_expense,
        dp_forfeit_other_income,
        net_business_profit,
        personal_cash_out: round_scale4(personal_out),
        po_deposit_liability_balance: round_scale4(po_deposit_balance),
    })
}
