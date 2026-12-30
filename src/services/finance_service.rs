use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashLedgerEntryDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub expense_category_id: Option<Uuid>,
    pub allocation: String,
    pub direction: String,
    pub entry_kind: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub occurred_at: DateTime<Utc>,
    pub ref_table: Option<String>,
    pub ref_id: Option<Uuid>,
    pub notes: Option<String>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateCashLedgerRequest {
    pub outlet_id: Option<Uuid>,
    pub expense_category_id: Option<Uuid>,
    pub allocation: String,
    pub direction: String,
    pub entry_kind: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub occurred_at: DateTime<Utc>,
    pub notes: Option<String>,
}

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

type CashRow = (
    Uuid,
    Option<Uuid>,
    Option<Uuid>,
    String,
    String,
    String,
    Decimal,
    DateTime<Utc>,
    Option<String>,
    Option<Uuid>,
    Option<String>,
    String,
);

fn map_cash_row(r: CashRow) -> CashLedgerEntryDto {
    CashLedgerEntryDto {
        id: r.0,
        outlet_id: r.1,
        expense_category_id: r.2,
        allocation: r.3,
        direction: r.4,
        entry_kind: r.5,
        amount: r.6,
        occurred_at: r.7,
        ref_table: r.8,
        ref_id: r.9,
        notes: r.10,
        idempotency_key: r.11,
    }
}

pub fn validate_allocation(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "BISNIS" => Ok("BISNIS"),
        "PRIBADI" => Ok("PRIBADI"),
        _ => Err(AppError::validation(
            "allocation",
            "Alokasi kas wajib dipilih: BISNIS atau PRIBADI (SP-07)",
        )),
    }
}

pub fn validate_direction(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "IN" => Ok("IN"),
        "OUT" => Ok("OUT"),
        _ => Err(AppError::validation(
            "direction",
            "Arah arus kas harus IN atau OUT",
        )),
    }
}

pub fn validate_entry_kind(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "OPERATIONAL_EXPENSE" => Ok("OPERATIONAL_EXPENSE"),
        "OWNER_DRAW" => Ok("OWNER_DRAW"),
        "PO_DEPOSIT_LIABILITY" => Ok("PO_DEPOSIT_LIABILITY"),
        "ORDER_REVENUE" => Ok("ORDER_REVENUE"),
        "DP_FORFEIT_OTHER_INCOME" => Ok("DP_FORFEIT_OTHER_INCOME"),
        "SUPPLIER_PAYMENT" => Ok("SUPPLIER_PAYMENT"),
        "REFUND_OUT" => Ok("REFUND_OUT"),
        "CAPITAL_INJECTION" => Ok("CAPITAL_INJECTION"),
        "CAPEX_OUT" => Ok("CAPEX_OUT"),
        "EMPLOYEE_CASH_ADVANCE" => Ok("EMPLOYEE_CASH_ADVANCE"),
        "PAYROLL_EXPENSE" => Ok("PAYROLL_EXPENSE"),
        _ => Err(AppError::validation(
            "entry_kind",
            "Jenis entri kas tidak valid",
        )),
    }
}

pub struct CashLedgerFilter {
    pub allocation: Option<String>,
    pub direction: Option<String>,
    pub entry_kind: Option<String>,
    pub outlet_id: Option<Uuid>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub page: i64,
    pub per_page: i64,
}

pub async fn list_cash_ledger_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: CashLedgerFilter,
) -> AppResult<(Vec<CashLedgerEntryDto>, i64)> {
    let offset = (f.page.max(1) - 1) * f.per_page.clamp(1, 100);
    let limit = f.per_page.clamp(1, 100);

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM cash_ledger_entries c \
         JOIN tenants t ON t.id = c.tenant_id \
         WHERE c.tenant_id = $1 \
           AND ($2::text IS NULL OR c.allocation::text = $2) \
           AND ($3::text IS NULL OR c.direction::text = $3) \
           AND ($4::text IS NULL OR c.entry_kind::text = $4) \
           AND ($5::uuid IS NULL OR c.outlet_id = $5) \
           AND ($6::date IS NULL OR (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date >= $6) \
           AND ($7::date IS NULL OR (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date <= $7)",
    )
    .bind(tenant_id)
    .bind(f.allocation.as_deref())
    .bind(f.direction.as_deref())
    .bind(f.entry_kind.as_deref())
    .bind(f.outlet_id)
    .bind(f.date_from)
    .bind(f.date_to)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let rows: Vec<CashRow> = sqlx::query_as(
        "SELECT c.id, c.outlet_id, c.expense_category_id, c.allocation::text, \
                c.direction::text, c.entry_kind::text, c.amount, c.occurred_at, \
                c.ref_table, c.ref_id, c.notes, c.idempotency_key \
         FROM cash_ledger_entries c \
         JOIN tenants t ON t.id = c.tenant_id \
         WHERE c.tenant_id = $1 \
           AND ($2::text IS NULL OR c.allocation::text = $2) \
           AND ($3::text IS NULL OR c.direction::text = $3) \
           AND ($4::text IS NULL OR c.entry_kind::text = $4) \
           AND ($5::uuid IS NULL OR c.outlet_id = $5) \
           AND ($6::date IS NULL OR (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date >= $6) \
           AND ($7::date IS NULL OR (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date <= $7) \
         ORDER BY c.occurred_at DESC, c.created_at DESC \
         LIMIT $8 OFFSET $9",
    )
    .bind(tenant_id)
    .bind(f.allocation.as_deref())
    .bind(f.direction.as_deref())
    .bind(f.entry_kind.as_deref())
    .bind(f.outlet_id)
    .bind(f.date_from)
    .bind(f.date_to)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok((rows.into_iter().map(map_cash_row).collect(), total))
}

pub async fn create_cash_ledger_entry_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    idem_key: &str,
    req: &CreateCashLedgerRequest,
) -> AppResult<(CashLedgerEntryDto, bool)> {
    let allocation = validate_allocation(&req.allocation)?;
    let direction = validate_direction(&req.direction)?;
    let entry_kind = validate_entry_kind(&req.entry_kind)?;

    if req.amount <= Decimal::ZERO {
        return Err(AppError::validation(
            "amount",
            "Nominal kas wajib lebih besar dari 0",
        ));
    }

    // Idempotent replay check
    let existing: Option<CashRow> = sqlx::query_as(
        "SELECT id, outlet_id, expense_category_id, allocation::text, direction::text, \
                entry_kind::text, amount, occurred_at, ref_table, ref_id, notes, idempotency_key \
         FROM cash_ledger_entries WHERE tenant_id=$1 AND idempotency_key=$2 LIMIT 1",
    )
    .bind(tenant_id)
    .bind(idem_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some(row) = existing {
        return Ok((map_cash_row(row), false));
    }

    if let Some(oid) = req.outlet_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(oid)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }
    }

    if let Some(cat_id) = req.expense_category_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM expense_categories WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(cat_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if ok.is_none() {
            return Err(AppError::NotFound(
                "Kategori beban tidak ditemukan".to_owned(),
            ));
        }
    }

    let id = Uuid::now_v7();
    let clean_notes = req
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let rounded_amt = round_scale4(req.amount);

    let inserted: CashRow = sqlx::query_as(
        "INSERT INTO cash_ledger_entries \
            (id, tenant_id, outlet_id, expense_category_id, allocation, direction, \
             entry_kind, amount, occurred_at, notes, idempotency_key) \
         VALUES ($1,$2,$3,$4,$5::expense_allocation,$6::cash_direction,$7::cash_entry_kind,\
                 $8,$9,$10,$11) \
         RETURNING id, outlet_id, expense_category_id, allocation::text, direction::text, \
                   entry_kind::text, amount, occurred_at, ref_table, ref_id, notes, idempotency_key",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(req.expense_category_id)
    .bind(allocation)
    .bind(direction)
    .bind(entry_kind)
    .bind(rounded_amt)
    .bind(req.occurred_at)
    .bind(clean_notes)
    .bind(idem_key)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok((map_cash_row(inserted), true))
}

/// Computes the double-count-free Dual-Costing Profit & Loss report (`PRD-F-13`, `AC #5`).
/// Computes the double-count-free Dual-Costing Profit & Loss report (`PRD-F-13`, `AC #5`).
/// `payroll_expense` (`PAYROLL_EXPENSE`) is surfaced separately from `OPERATIONAL_EXPENSE`
/// so payroll never double-counts and net profit stays accurate in `CASH_LEDGER` mode.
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
        "SELECT COALESCE(SUM(CASE WHEN c.allocation='BISNIS'::expense_allocation AND c.direction='OUT'::cash_direction AND c.entry_kind='OPERATIONAL_EXPENSE'::cash_entry_kind THEN c.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN c.allocation='BISNIS'::expense_allocation AND c.direction='OUT'::cash_direction AND c.entry_kind='PAYROLL_EXPENSE'::cash_entry_kind THEN c.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN c.allocation='PRIBADI'::expense_allocation AND c.direction='OUT'::cash_direction THEN c.amount ELSE 0 END), 0) \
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
