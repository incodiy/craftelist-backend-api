use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use craftelist_core::TerCategory;

use crate::error::{AppError, AppResult};
use crate::services::hr_full_types::{
    mark_hr_full_usage_in_tx, CashAdvanceDto, CreateCashAdvanceRequest,
    CreatePayrollComponentRequest, CreateTaxTerBracketRequest, PayrollComponentDto,
    TaxTerBracketDto, UpdatePayrollComponentRequest,
};
use crate::services::hr_types::map_hr_db_err;

pub(crate) fn parse_comp_kind(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "EARNING" => Ok("EARNING"),
        "DEDUCTION" => Ok("DEDUCTION"),
        "COMPANY_CONTRIBUTION" => Ok("COMPANY_CONTRIBUTION"),
        _ => Err(AppError::validation(
            "component_type",
            "Tipe komponen harus EARNING, DEDUCTION, atau COMPANY_CONTRIBUTION",
        )),
    }
}

pub(crate) fn to_core_ter_cat(raw: &str) -> AppResult<TerCategory> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "A" => Ok(TerCategory::A),
        "B" => Ok(TerCategory::B),
        "C" => Ok(TerCategory::C),
        _ => Err(AppError::validation("ter_category", "Kategori TER harus A, B, atau C")),
    }
}

pub async fn list_cash_advances_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<CashAdvanceDto>> {
    type Row = (
        Uuid, Uuid, String, String, Option<Uuid>, Decimal, Decimal,
        Decimal, Option<NaiveDate>, String, Option<String>, DateTime<Utc>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT ca.id, ca.employee_id, e.employee_code, e.full_name, ca.outlet_id, \
                ca.amount, ca.remaining_balance, ca.installment_amount, ca.disbursed_at, \
                ca.status::text, ca.notes, ca.created_at \
         FROM employee_cash_advances ca JOIN employees e ON e.id = ca.employee_id \
         WHERE ca.tenant_id = $1 ORDER BY ca.created_at DESC LIMIT 200",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| CashAdvanceDto {
            id: r.0, employee_id: r.1, employee_code: r.2, employee_name: r.3,
            outlet_id: r.4, amount: r.5, remaining_balance: r.6, installment_amount: r.7,
            disbursed_at: r.8, status: r.9, notes: r.10, created_at: r.11,
        })
        .collect())
}

pub async fn create_cash_advance_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateCashAdvanceRequest,
) -> AppResult<Uuid> {
    if req.amount <= Decimal::ZERO || req.installment_amount <= Decimal::ZERO {
        return Err(AppError::validation("amount", "Nominal kasbon dan cicilan wajib > 0"));
    }
    if req.installment_amount > req.amount {
        return Err(AppError::validation("installment_amount", "Cicilan tidak boleh melebihi nominal kasbon"));
    }
    let idem = req.idempotency_key.trim();
    if idem.len() < 4 {
        return Err(AppError::validation("idempotency_key", "idempotency_key minimal 4 karakter"));
    }
    if let Some((existing,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM employee_cash_advances WHERE tenant_id = $1 AND idempotency_key = $2",
    )
    .bind(tenant_id).bind(idem).fetch_optional(&mut **tx).await.map_err(map_hr_db_err)?
    {
        return Ok(existing);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO employee_cash_advances \
         (id, tenant_id, employee_id, outlet_id, amount, remaining_balance, installment_amount, status, notes, idempotency_key) \
         VALUES ($1,$2,$3,$4,$5,$5,$6,'PENDING'::cash_advance_status,$7,$8)",
    )
    .bind(id).bind(tenant_id).bind(req.employee_id).bind(req.outlet_id)
    .bind(req.amount).bind(req.installment_amount)
    .bind(req.notes.as_deref().map(str::trim)).bind(idem)
    .execute(&mut **tx).await.map_err(map_hr_db_err)?;
    mark_hr_full_usage_in_tx(tx, tenant_id).await?;
    Ok(id)
}

/// Disburses a pending cash advance as a receivable (`EMPLOYEE_CASH_ADVANCE`), never salary expense.
pub async fn disburse_cash_advance_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    id: Uuid,
    post_cash_ledger: bool,
) -> AppResult<()> {
    let row: Option<(String, Decimal, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT status::text, amount, outlet_id, idempotency_key \
         FROM employee_cash_advances WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_hr_db_err)?;
    let (status, amount, outlet_id, idem) =
        row.ok_or_else(|| AppError::NotFound("Kasbon tidak ditemukan".to_owned()))?;
    if status != "PENDING" {
        return Err(AppError::Conflict(format!("Kasbon berstatus {status} tidak dapat dicairkan")));
    }
    sqlx::query(
        "UPDATE employee_cash_advances SET status = 'DISBURSED'::cash_advance_status, \
         disbursed_at = CURRENT_DATE WHERE id = $1",
    )
    .bind(id).execute(&mut **tx).await.map_err(map_hr_db_err)?;
    if post_cash_ledger {
        sqlx::query(
            "INSERT INTO cash_ledger_entries \
             (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, \
              ref_table, ref_id, notes, idempotency_key) \
             VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction, \
                     'EMPLOYEE_CASH_ADVANCE'::cash_entry_kind,$4,NOW(),'employee_cash_advances',$5,$6,$7) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(outlet_id).bind(amount).bind(id)
        .bind("Pencairan kasbon karyawan (piutang, bukan beban gaji)")
        .bind(format!("hr-kasbon-disb-{idem}"))
        .execute(&mut **tx).await.map_err(map_hr_db_err)?;
    }
    {
        use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
        let _ = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, outlet_id, MappedEventJournalInput {
            actor_user_id, event_type: "cash_advance_disbursement", entry_date: chrono::Utc::now().date_naive(),
            amount, description: "Pencairan kasbon karyawan", idempotency_key: &format!("hr-kasbon-gl-{id}"),
        }).await?;
    }
    Ok(())
}

pub async fn list_payroll_components_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<PayrollComponentDto>> {
    type Row = (
        Uuid, String, String, String, bool, bool, Option<Decimal>,
        Option<Decimal>, Option<Decimal>, NaiveDate, Option<NaiveDate>, bool,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, code, name, component_type::text, is_taxable, is_jht_or_jp_deduction, \
                rate_percent, fixed_amount, wage_cap_amount, effective_from, effective_to, is_active \
         FROM payroll_components WHERE tenant_id = $1 AND deleted_at IS NULL \
         ORDER BY component_type ASC, code ASC, effective_from DESC",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| PayrollComponentDto {
            id: r.0, code: r.1, name: r.2, component_type: r.3, is_taxable: r.4,
            is_jht_or_jp_deduction: r.5, rate_percent: r.6, fixed_amount: r.7,
            wage_cap_amount: r.8, effective_from: r.9, effective_to: r.10, is_active: r.11,
        })
        .collect())
}

pub async fn create_payroll_component_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreatePayrollComponentRequest,
) -> AppResult<PayrollComponentDto> {
    let kind = parse_comp_kind(&req.component_type)?;
    let code = req.code.trim().to_ascii_uppercase();
    let name = req.name.trim().to_owned();
    if code.is_empty() || name.is_empty() {
        return Err(AppError::validation("code", "Kode dan nama komponen gaji wajib diisi"));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO payroll_components \
         (id, tenant_id, code, name, component_type, is_taxable, is_jht_or_jp_deduction, \
          rate_percent, fixed_amount, wage_cap_amount, effective_from, effective_to, is_active) \
         VALUES ($1,$2,$3,$4,$5::payroll_component_type,$6,$7,$8,$9,$10,$11,$12,TRUE)",
    )
    .bind(id).bind(tenant_id).bind(&code).bind(&name).bind(kind)
    .bind(req.is_taxable).bind(req.is_jht_or_jp_deduction)
    .bind(req.rate_percent).bind(req.fixed_amount).bind(req.wage_cap_amount)
    .bind(req.effective_from).bind(req.effective_to)
    .execute(&mut **tx).await.map_err(map_hr_db_err)?;
    mark_hr_full_usage_in_tx(tx, tenant_id).await?;
    Ok(PayrollComponentDto {
        id, code, name, component_type: kind.to_owned(), is_taxable: req.is_taxable,
        is_jht_or_jp_deduction: req.is_jht_or_jp_deduction, rate_percent: req.rate_percent,
        fixed_amount: req.fixed_amount, wage_cap_amount: req.wage_cap_amount,
        effective_from: req.effective_from, effective_to: req.effective_to, is_active: true,
    })
}

pub async fn update_payroll_component_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdatePayrollComponentRequest,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE payroll_components SET \
         name = COALESCE($3, name), \
         is_taxable = COALESCE($4, is_taxable), \
         is_jht_or_jp_deduction = COALESCE($5, is_jht_or_jp_deduction), \
         rate_percent = COALESCE($6, rate_percent), \
         fixed_amount = COALESCE($7, fixed_amount), \
         wage_cap_amount = COALESCE($8, wage_cap_amount), \
         effective_to = COALESCE($9, effective_to), \
         is_active = COALESCE($10, is_active) \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id).bind(tenant_id)
    .bind(req.name.as_deref().map(str::trim))
    .bind(req.is_taxable).bind(req.is_jht_or_jp_deduction)
    .bind(req.rate_percent).bind(req.fixed_amount).bind(req.wage_cap_amount)
    .bind(req.effective_to).bind(req.is_active)
    .execute(&mut **tx).await.map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Komponen gaji tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn list_ter_brackets_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    category: Option<&str>,
) -> AppResult<Vec<TaxTerBracketDto>> {
    type Row = (Uuid, Option<Uuid>, String, Decimal, Option<Decimal>, Decimal, NaiveDate, Option<NaiveDate>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, tenant_id, ter_category::text, gross_min, gross_max, rate_percent, effective_from, effective_to \
         FROM tax_ter_brackets \
         WHERE (tenant_id IS NULL OR tenant_id = $1) \
           AND ($2::text IS NULL OR ter_category::text = $2) \
         ORDER BY ter_category ASC, gross_min ASC",
    )
    .bind(tenant_id).bind(category).fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| TaxTerBracketDto {
            id: r.0, tenant_id: r.1, ter_category: r.2, gross_min: r.3,
            gross_max: r.4, rate_percent: r.5, effective_from: r.6, effective_to: r.7,
        })
        .collect())
}

pub async fn create_ter_bracket_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateTaxTerBracketRequest,
) -> AppResult<TaxTerBracketDto> {
    let cat = to_core_ter_cat(&req.ter_category)?;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tax_ter_brackets \
         (id, tenant_id, ter_category, gross_min, gross_max, rate_percent, effective_from, effective_to) \
         VALUES ($1,$2,$3::ter_category,$4,$5,$6,$7,$8)",
    )
    .bind(id).bind(tenant_id).bind(cat.as_str()).bind(req.gross_min)
    .bind(req.gross_max).bind(req.rate_percent).bind(req.effective_from).bind(req.effective_to)
    .execute(&mut **tx).await.map_err(map_hr_db_err)?;
    Ok(TaxTerBracketDto {
        id, tenant_id: Some(tenant_id), ter_category: cat.as_str().to_owned(),
        gross_min: req.gross_min, gross_max: req.gross_max, rate_percent: req.rate_percent,
        effective_from: req.effective_from, effective_to: req.effective_to,
    })
}
