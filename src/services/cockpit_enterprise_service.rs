//! Owner Cockpit & Operational Pulse Enterprise Read-Model (`PRD-F-21`, `ADR-022`).
//! Aggregates Product Studio R&D, normalized Fixed Burn/BEP, HR, Finance GL, and
//! 30-day Cashflow Forecast with strict entitlement & RBAC gating (zero cost/PRIBADI leak).

use chrono::{Datelike, Duration, NaiveDate};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::product_plan_bep_service::load_bep_defaults_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

/// Resolved read capability flags computed once from tenant entitlements.
#[derive(Debug, Clone, Copy)]
pub struct CockpitEntitlementFlags {
    pub finance_full_read: bool,
    pub hr_read: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProductStudioPulseDto {
    pub draft_plans_count: i64,
    pub ready_for_launch_count: i64,
    pub launched_plans_count: i64,
    pub margin_eroded_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FixedCostBepPulseDto {
    pub recurring_available: bool,
    pub recurring_unavailable_reason: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub monthly_fixed_burn: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_capex_active: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub mtd_gross_profit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub bep_coverage_pct: Decimal,
    pub capex_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HrPulseDto {
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub active_employees_count: i64,
    pub pending_leaves_count: i64,
    pub open_cash_advances_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub open_cash_advances_balance: Decimal,
    pub latest_payroll_status: Option<String>,
    pub latest_payroll_period: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct FinanceGlPulseDto {
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub gl_cutover_status: String,
    pub draft_journals_count: i64,
    pub unbalanced_draft_journals_count: i64,
    pub pending_manual_payments_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnterprisePulseDto {
    pub product_studio: ProductStudioPulseDto,
    pub fixed_cost_bep: FixedCostBepPulseDto,
    pub hr_summary: HrPulseDto,
    pub finance_gl_summary: FinanceGlPulseDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashflowForecast30dDto {
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub po_expected_in_30d: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub ap_due_30d: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub recurring_due_30d: Decimal,
    pub recurring_included: bool,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub projected_net_30d: Decimal,
}

/// Non-sensitive HR pulse subset for `OWNER` / `HR_ADMIN` on `GET /workspace/operational-pulse`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PulseHrSummaryDto {
    pub active_employees_count: i64,
    pub pending_leaves_count: i64,
    pub open_cash_advances_count: i64,
    pub latest_payroll_status: Option<String>,
    pub latest_payroll_period: Option<String>,
}

/// Non-sensitive Finance ops subset for `OWNER` / `FINANCE_ADMIN` on `GET /workspace/operational-pulse`.
/// Strictly excludes `PRIBADI` cash, P&L profit, HPP, and `MARGIN_EROSION`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PulseFinanceSummaryDto {
    pub pending_manual_payments_count: i64,
    pub unpaid_supplier_invoices_count: i64,
    pub gl_cutover_status: Option<String>,
    pub draft_journals_count: i64,
    pub unbalanced_draft_journals_count: i64,
}

pub async fn fetch_hr_counts_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<(i64, i64, i64, Decimal, Option<String>, Option<String>)> {
    let (active_emp,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM employees WHERE tenant_id = $1 AND deleted_at IS NULL \
         AND employment_status = 'ACTIVE'::employee_status \
         AND ($2::uuid IS NULL OR home_outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (pending_leaves,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM leave_requests lr \
         JOIN employees e ON e.id = lr.employee_id AND e.tenant_id = lr.tenant_id \
         WHERE lr.tenant_id = $1 AND lr.status = 'PENDING'::leave_request_status \
         AND e.deleted_at IS NULL AND ($2::uuid IS NULL OR e.home_outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (adv_cnt, adv_bal): (i64, Decimal) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(remaining_balance), 0) FROM employee_cash_advances \
         WHERE tenant_id = $1 AND status = 'DISBURSED'::cash_advance_status \
         AND ($2::uuid IS NULL OR outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let payroll_row: Option<(i32, i32, String)> = sqlx::query_as(
        "SELECT period_year, period_month, status::text FROM payroll_runs \
         WHERE tenant_id = $1 ORDER BY period_year DESC, period_month DESC, created_at DESC LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx).await.map_err(map_db_err)?;

    let (latest_period, latest_status) = match payroll_row {
        Some((y, m, st)) => (Some(format!("{y:04}-{m:02}")), Some(st)),
        None => (None, None),
    };
    Ok((active_emp, pending_leaves, adv_cnt, round_scale4(adv_bal), latest_status, latest_period))
}

pub async fn fetch_finance_gl_counts_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<(String, i64, i64, i64, i64)> {
    let (pending_pay,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         WHERE op.tenant_id = $1 AND op.verification_status = 'PENDING_MANUAL'::payment_verification_status \
         AND ($2::uuid IS NULL OR o.outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (unpaid_po,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM purchase_orders WHERE tenant_id = $1 \
         AND status = 'RECEIVED'::purchase_order_status \
         AND payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status) \
         AND ($2::uuid IS NULL OR outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let has_active_cutover: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND gl_cutover_status = 'ACTIVE'::gl_cutover_status)",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;
    let cutover = if has_active_cutover { "ACTIVE" } else { "PENDING_CUTOVER" }.to_owned();

    let (draft_j, unbal_j): (i64, i64) = sqlx::query_as(
        "WITH d AS ( \
           SELECT je.id, COALESCE(SUM(jl.debit), 0) AS dr, COALESCE(SUM(jl.credit), 0) AS cr \
           FROM journal_entries je \
           LEFT JOIN journal_lines jl ON jl.journal_entry_id = je.id AND jl.tenant_id = je.tenant_id \
           WHERE je.tenant_id = $1 AND je.status = 'DRAFT'::journal_status GROUP BY je.id \
         ) SELECT COUNT(*), COUNT(*) FILTER (WHERE dr <> cr) FROM d",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    Ok((cutover, draft_j, unbal_j, pending_pay, unpaid_po))
}

/// Computes the 4-card Enterprise Pulse (reusing `load_bep_defaults_in_tx` for zero duplication).
pub async fn fetch_enterprise_pulse_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    flags: CockpitEntitlementFlags,
    margin_eroded_count: i64,
    mtd_gross_profit: Decimal,
) -> AppResult<(EnterprisePulseDto, Decimal)> {
    let (draft_plans, ready_plans, launched_plans): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE status = 'DRAFT'::product_plan_status), \
                COUNT(*) FILTER (WHERE status = 'READY_FOR_LAUNCH'::product_plan_status), \
                COUNT(*) FILTER (WHERE status = 'LAUNCHED'::product_plan_status) \
         FROM product_plans WHERE tenant_id = $1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let bep = load_bep_defaults_in_tx(tx, tenant_id, flags.finance_full_read).await?;
    let monthly_burn = bep.recurring_expenses_monthly.parse::<Decimal>().unwrap_or(Decimal::ZERO);
    let total_capex = bep.total_capex_cost.parse::<Decimal>().unwrap_or(Decimal::ZERO);
    let capex_count = bep.capex_assets.len() as i64;
    let bep_coverage_pct = if monthly_burn > Decimal::ZERO {
        ((mtd_gross_profit.max(Decimal::ZERO) / monthly_burn) * Decimal::from(100)).round_dp(1)
    } else {
        Decimal::ZERO
    };

    let hr_summary = if flags.hr_read {
        let (emp, leaves, adv_c, adv_b, pay_st, pay_p) =
            fetch_hr_counts_in_tx(tx, tenant_id, outlet_id).await?;
        HrPulseDto {
            available: true,
            unavailable_reason: None,
            active_employees_count: emp,
            pending_leaves_count: leaves,
            open_cash_advances_count: adv_c,
            open_cash_advances_balance: adv_b,
            latest_payroll_status: pay_st,
            latest_payroll_period: pay_p,
        }
    } else {
        HrPulseDto {
            available: false,
            unavailable_reason: Some("Modul SDM tidak aktif pada paket langganan ini.".to_owned()),
            active_employees_count: 0,
            pending_leaves_count: 0,
            open_cash_advances_count: 0,
            open_cash_advances_balance: Decimal::ZERO,
            latest_payroll_status: None,
            latest_payroll_period: None,
        }
    };

    let (pending_pay,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         WHERE op.tenant_id = $1 AND op.verification_status = 'PENDING_MANUAL'::payment_verification_status \
         AND ($2::uuid IS NULL OR o.outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let finance_gl_summary = if flags.finance_full_read {
        let (cutover, draft_j, unbal_j, p_pay, _) =
            fetch_finance_gl_counts_in_tx(tx, tenant_id, outlet_id).await?;
        FinanceGlPulseDto {
            available: true,
            unavailable_reason: None,
            gl_cutover_status: cutover,
            draft_journals_count: draft_j,
            unbalanced_draft_journals_count: unbal_j,
            pending_manual_payments_count: p_pay,
        }
    } else {
        FinanceGlPulseDto {
            available: false,
            unavailable_reason: Some("Modul Finance FULL diperlukan untuk status Jurnal & GL.".to_owned()),
            gl_cutover_status: "UNAVAILABLE".to_owned(),
            draft_journals_count: 0,
            unbalanced_draft_journals_count: 0,
            pending_manual_payments_count: pending_pay,
        }
    };

    Ok((
        EnterprisePulseDto {
            product_studio: ProductStudioPulseDto {
                draft_plans_count: draft_plans,
                ready_for_launch_count: ready_plans,
                launched_plans_count: launched_plans,
                margin_eroded_count,
            },
            fixed_cost_bep: FixedCostBepPulseDto {
                recurring_available: bep.recurring_available,
                recurring_unavailable_reason: bep.recurring_unavailable_reason,
                monthly_fixed_burn: round_scale4(monthly_burn),
                total_capex_active: round_scale4(total_capex),
                mtd_gross_profit: round_scale4(mtd_gross_profit),
                bep_coverage_pct,
                capex_count,
            },
            hr_summary,
            finance_gl_summary,
        },
        round_scale4(monthly_burn),
    ))
}

/// Computes a 30-day forward cashflow runway from confirmed PO receivables, AP due dates, and normalized recurring burn.
pub async fn fetch_cashflow_forecast_30d_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    today: NaiveDate,
    outlet_id: Option<Uuid>,
    recurring_included: bool,
    monthly_fixed_burn: Decimal,
) -> AppResult<CashflowForecast30dDto> {
    let horizon = today + Duration::days(30);
    let (po_expected_in,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(GREATEST(total_amount - paid_amount, 0)), 0) FROM orders \
         WHERE tenant_id = $1 AND order_type = 'PRE_ORDER'::order_type \
           AND status IN ('CONFIRMED'::order_status, 'IN_PRODUCTION'::order_status, 'READY'::order_status) \
           AND ($2::uuid IS NULL OR outlet_id = $2) \
           AND (pickup_date IS NULL OR pickup_date <= $3)",
    )
    .bind(tenant_id).bind(outlet_id).bind(horizon)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (ap_due,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(GREATEST(total_amount - paid_amount, 0)), 0) FROM purchase_orders \
         WHERE tenant_id = $1 AND status = 'RECEIVED'::purchase_order_status \
           AND payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status) \
           AND ($2::uuid IS NULL OR outlet_id = $2) \
           AND (due_date IS NULL OR due_date <= $3)",
    )
    .bind(tenant_id).bind(outlet_id).bind(horizon)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let rec_due = if recurring_included { monthly_fixed_burn } else { Decimal::ZERO };
    let projected_net = round_scale4(po_expected_in - ap_due - rec_due);
    Ok(CashflowForecast30dDto {
        po_expected_in_30d: round_scale4(po_expected_in),
        ap_due_30d: round_scale4(ap_due),
        recurring_due_30d: round_scale4(rec_due),
        recurring_included,
        projected_net_30d: projected_net,
    })
}

/// Computes current-month start date from `today` without external helpers.
pub fn month_start_of(today: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today)
}
