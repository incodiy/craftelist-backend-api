use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use craftelist_core::{
    compute_employee_payroll_item, compute_overtime_pay, render_payslip_pdf,
    resolve_payroll_posting_mode, EmployeePayrollInput, PayrollComponentInput,
    PayrollComponentKind, PayslipPdfData, TerBracketInput,
};

use crate::error::{AppError, AppResult};
use crate::services::hr_full_types::{
    mark_hr_full_usage_in_tx, CreateAdjustmentRunRequest, CreatePayrollRunRequest,
    PayrollItemDto, PayrollRunDetailDto, PayrollRunDto,
};
use crate::services::hr_payroll_config_service::to_core_ter_cat;
use crate::services::hr_types::map_hr_db_err;

fn to_core_comp_kind(raw: &str) -> PayrollComponentKind {
    match raw {
        "EARNING" => PayrollComponentKind::Earning,
        "COMPANY_CONTRIBUTION" => PayrollComponentKind::CompanyContribution,
        _ => PayrollComponentKind::Deduction,
    }
}

type RunRow = (
    Uuid, i32, i32, String, Option<Uuid>, String, String, Decimal, Decimal,
    Decimal, Decimal, Option<String>, Option<DateTime<Utc>>, Option<DateTime<Utc>>, DateTime<Utc>,
);

fn map_run_row(r: RunRow) -> PayrollRunDto {
    PayrollRunDto {
        id: r.0, period_year: r.1, period_month: r.2, run_kind: r.3, adjustment_of_run_id: r.4,
        status: r.5, posting_mode_snapshot: r.6, total_gross: r.7, total_deductions: r.8,
        total_company_contributions: r.9, total_net_pay: r.10, notes: r.11,
        approved_at: r.12, paid_at: r.13, created_at: r.14,
    }
}

pub async fn generate_draft_payroll_run_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreatePayrollRunRequest,
) -> AppResult<PayrollRunDetailDto> {
    if !(1..=12).contains(&req.period_month) || !(2020..=2100).contains(&req.period_year) {
        return Err(AppError::validation("period_month", "Periode tahun/bulan payroll tidak valid"));
    }
    let idem = req.idempotency_key.trim();
    if idem.len() < 4 {
        return Err(AppError::validation("idempotency_key", "idempotency_key minimal 4 karakter"));
    }
    if let Some((existing_id,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM payroll_runs WHERE tenant_id = $1 AND idempotency_key = $2",
    )
    .bind(tenant_id).bind(idem).fetch_optional(&mut **tx).await.map_err(map_hr_db_err)?
    {
        return get_payroll_run_detail_in_tx(tx, tenant_id, existing_id).await;
    }

    let period_start = NaiveDate::from_ymd_opt(req.period_year, req.period_month as u32, 1)
        .ok_or_else(|| AppError::validation("period_month", "Tanggal awal periode tidak valid"))?;
    let next_month = if req.period_month == 12 {
        NaiveDate::from_ymd_opt(req.period_year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(req.period_year, req.period_month as u32 + 1, 1)
    }
    .ok_or_else(|| AppError::validation("period_month", "Tanggal akhir periode tidak valid"))?;
    let period_end = next_month.pred_opt().unwrap_or(period_start);

    type PayCompRow = (String, String, bool, bool, Option<Decimal>, Option<Decimal>, Option<Decimal>);
    let comp_rows: Vec<PayCompRow> =
        sqlx::query_as(
            "SELECT code, component_type::text, is_taxable, is_jht_or_jp_deduction, \
                    rate_percent, fixed_amount, wage_cap_amount \
             FROM payroll_components \
             WHERE tenant_id = $1 AND deleted_at IS NULL AND is_active = TRUE \
               AND effective_from <= $2 AND (effective_to IS NULL OR effective_to >= $2)",
        )
        .bind(tenant_id).bind(period_end).fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;
    let components: Vec<PayrollComponentInput> = comp_rows
        .into_iter()
        .map(|r| PayrollComponentInput {
            code: r.0, component_type: to_core_comp_kind(&r.1), is_taxable: r.2,
            is_jht_or_jp_deduction: r.3, rate_percent: r.4, fixed_amount: r.5, wage_cap_amount: r.6,
        })
        .collect();

    let ter_rows: Vec<(String, Decimal, Option<Decimal>, Decimal)> = sqlx::query_as(
        "SELECT ter_category::text, gross_min, gross_max, rate_percent \
         FROM tax_ter_brackets \
         WHERE (tenant_id = $1 OR tenant_id IS NULL) \
           AND effective_from <= $2 AND (effective_to IS NULL OR effective_to >= $2) \
         ORDER BY (tenant_id IS NOT NULL) DESC, gross_min ASC",
    )
    .bind(tenant_id).bind(period_end).fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;
    let ter_brackets: Vec<TerBracketInput> = ter_rows
        .into_iter()
        .filter_map(|r| {
            to_core_ter_cat(&r.0).ok().map(|cat| TerBracketInput {
                ter_category: cat, gross_min: r.1, gross_max: r.2, rate_percent: r.3,
            })
        })
        .collect();

    type EmpRow = (Uuid, Option<Uuid>, String, Decimal, Decimal, Decimal, NaiveDate, Option<NaiveDate>);
    let emps: Vec<EmpRow> = sqlx::query_as(
        "SELECT id, cost_center_outlet_id, ptkp_status, base_salary, ytd_prior_gross, \
                ytd_prior_tax_paid, joined_date, resigned_date \
         FROM employees \
         WHERE tenant_id = $1 AND deleted_at IS NULL \
           AND (employment_status = 'ACTIVE' OR (resigned_date >= $2 AND resigned_date <= $3)) \
         ORDER BY employee_code ASC",
    )
    .bind(tenant_id).bind(period_start).bind(period_end)
    .fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;

    let run_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO payroll_runs \
         (id, tenant_id, period_year, period_month, run_kind, status, posting_mode_snapshot, notes, idempotency_key) \
         VALUES ($1,$2,$3,$4,'REGULAR'::payroll_run_kind,'DRAFT'::payroll_run_status,'NONE'::payroll_posting_mode,$5,$6)",
    )
    .bind(run_id).bind(tenant_id).bind(req.period_year).bind(req.period_month)
    .bind(req.notes.as_deref().map(str::trim)).bind(idem)
    .execute(&mut **tx).await.map_err(map_hr_db_err)?;

    let mut tot_gross = Decimal::ZERO;
    let mut tot_ded = Decimal::ZERO;
    let mut tot_comp = Decimal::ZERO;
    let mut tot_net = Decimal::ZERO;

    for (emp_id, cc_id, ptkp, base_sal, prior_gross, prior_tax, joined, resigned) in emps {
        let ot_rows: Vec<(Decimal, Decimal)> = sqlx::query_as(
            "SELECT hours, multiplier FROM overtime_requests \
             WHERE tenant_id = $1 AND employee_id = $2 AND status = 'APPROVED' \
               AND work_date >= $3 AND work_date <= $4",
        )
        .bind(tenant_id).bind(emp_id).bind(period_start).bind(period_end)
        .fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;
        let overtime_pay = ot_rows
            .into_iter()
            .fold(Decimal::ZERO, |acc, (h, m)| acc + compute_overtime_pay(base_sal, h, m));

        let (ca_rem, ca_inst): (Decimal, Decimal) = sqlx::query_as(
            "SELECT COALESCE(SUM(remaining_balance), 0), COALESCE(SUM(installment_amount), 0) \
             FROM employee_cash_advances \
             WHERE tenant_id = $1 AND employee_id = $2 AND status = 'DISBURSED' AND remaining_balance > 0",
        )
        .bind(tenant_id).bind(emp_id).fetch_one(&mut **tx).await.map_err(map_hr_db_err)?;

        let (paid_gross, paid_tax): (Decimal, Decimal) = sqlx::query_as(
            "SELECT COALESCE(SUM(pi.gross_pay), 0), COALESCE(SUM(pi.pph21_ter), 0) \
             FROM payroll_items pi JOIN payroll_runs pr ON pr.id = pi.payroll_run_id \
             WHERE pi.tenant_id = $1 AND pi.employee_id = $2 AND pr.status = 'PAID' \
               AND pr.period_year = $3 AND pr.period_month < $4",
        )
        .bind(tenant_id).bind(emp_id).bind(req.period_year).bind(req.period_month)
        .fetch_one(&mut **tx).await.map_err(map_hr_db_err)?;

        let resigned_this_period = resigned.map(|rd| rd >= period_start && rd <= period_end).unwrap_or(false);
        let is_true_up = req.period_month == 12 || resigned_this_period;
        let start_m = if chrono::Datelike::year(&joined) == req.period_year {
            chrono::Datelike::month(&joined)
        } else {
            1
        };
        let months_worked = (req.period_month as u32).saturating_sub(start_m).saturating_add(1).clamp(1, 12);

        let calc = compute_employee_payroll_item(&EmployeePayrollInput {
            ptkp_status: ptkp, base_salary: base_sal, overtime_pay,
            components: components.clone(), ter_brackets: ter_brackets.clone(),
            cash_advance_remaining: ca_rem, cash_advance_installment: ca_inst,
            is_true_up_period: is_true_up, months_worked_in_year: months_worked,
            ytd_gross_before_current: prior_gross + paid_gross,
            ytd_pension_deductions_before_current: Decimal::ZERO,
            ytd_tax_paid_before_current: prior_tax + paid_tax,
        })
        .map_err(|e| AppError::validation("payroll", e.to_string()))?;

        let breakdown_json = serde_json::to_value(&calc.breakdown).unwrap_or_else(|_| serde_json::json!([]));
        sqlx::query(
            "INSERT INTO payroll_items \
             (id, tenant_id, payroll_run_id, employee_id, cost_center_outlet_id, base_salary_snapshot, \
              overtime_pay, other_earnings, gross_pay, bpjs_company, bpjs_employee, pph21_ter, \
              cash_advance_deduction, other_deductions, net_pay, is_true_up_period, tax_method, \
              applied_ter_rate, breakdown_json) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(run_id).bind(emp_id).bind(cc_id)
        .bind(base_sal).bind(overtime_pay).bind(calc.other_earnings).bind(calc.gross_pay)
        .bind(calc.bpjs_company).bind(calc.bpjs_employee).bind(calc.pph21_ter)
        .bind(calc.cash_advance_deduction).bind(calc.other_deductions).bind(calc.net_pay)
        .bind(is_true_up).bind(calc.tax_method).bind(calc.applied_ter_rate).bind(breakdown_json)
        .execute(&mut **tx).await.map_err(map_hr_db_err)?;

        tot_gross += calc.gross_pay;
        tot_ded += calc.bpjs_employee + calc.pph21_ter + calc.cash_advance_deduction + calc.other_deductions;
        tot_comp += calc.bpjs_company;
        tot_net += calc.net_pay;
    }

    sqlx::query(
        "UPDATE payroll_runs SET total_gross = $2, total_deductions = $3, \
         total_company_contributions = $4, total_net_pay = $5 WHERE id = $1",
    )
    .bind(run_id).bind(tot_gross).bind(tot_ded).bind(tot_comp).bind(tot_net)
    .execute(&mut **tx).await.map_err(map_hr_db_err)?;

    mark_hr_full_usage_in_tx(tx, tenant_id).await?;
    get_payroll_run_detail_in_tx(tx, tenant_id, run_id).await
}

pub async fn list_payroll_runs_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<PayrollRunDto>> {
    let rows: Vec<RunRow> = sqlx::query_as(
        "SELECT id, period_year, period_month, run_kind::text, adjustment_of_run_id, \
                status::text, posting_mode_snapshot::text, total_gross, total_deductions, \
                total_company_contributions, total_net_pay, notes, approved_at, paid_at, created_at \
         FROM payroll_runs WHERE tenant_id = $1 \
         ORDER BY period_year DESC, period_month DESC, created_at DESC LIMIT 100",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;
    Ok(rows.into_iter().map(map_run_row).collect())
}

#[derive(sqlx::FromRow)]
struct PayrollItemRow {
    id: Uuid,
    payroll_run_id: Uuid,
    employee_id: Uuid,
    employee_code: String,
    full_name: String,
    cost_center_outlet_id: Option<Uuid>,
    base_salary_snapshot: Decimal,
    overtime_pay: Decimal,
    other_earnings: Decimal,
    gross_pay: Decimal,
    bpjs_company: Decimal,
    bpjs_employee: Decimal,
    pph21_ter: Decimal,
    cash_advance_deduction: Decimal,
    other_deductions: Decimal,
    net_pay: Decimal,
    is_true_up_period: bool,
    tax_method: String,
    applied_ter_rate: Decimal,
    breakdown_json: serde_json::Value,
}

#[derive(sqlx::FromRow)]
struct PayslipDbRow {
    tenant_name: String,
    period_year: i32,
    period_month: i32,
    run_kind: String,
    employee_code: String,
    full_name: String,
    department_name: String,
    job_position_name: String,
    ptkp_status: String,
    tax_method: String,
    gross_pay: Decimal,
    bpjs_company: Decimal,
    bpjs_employee: Decimal,
    pph21_ter: Decimal,
    cash_advance_deduction: Decimal,
    other_deductions: Decimal,
    net_pay: Decimal,
    breakdown_json: serde_json::Value,
}

pub async fn get_payroll_run_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    run_id: Uuid,
) -> AppResult<PayrollRunDetailDto> {
    let run_row: RunRow = sqlx::query_as(
        "SELECT id, period_year, period_month, run_kind::text, adjustment_of_run_id, \
                status::text, posting_mode_snapshot::text, total_gross, total_deductions, \
                total_company_contributions, total_net_pay, notes, approved_at, paid_at, created_at \
         FROM payroll_runs WHERE id = $1 AND tenant_id = $2",
    )
    .bind(run_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_hr_db_err)?
    .ok_or_else(|| AppError::NotFound("Payroll run tidak ditemukan".to_owned()))?;

    let item_rows: Vec<PayrollItemRow> = sqlx::query_as(
        "SELECT pi.id, pi.payroll_run_id, pi.employee_id, e.employee_code, e.full_name, \
                pi.cost_center_outlet_id, pi.base_salary_snapshot, pi.overtime_pay, pi.other_earnings, \
                pi.gross_pay, pi.bpjs_company, pi.bpjs_employee, pi.pph21_ter, \
                pi.cash_advance_deduction, pi.other_deductions, pi.net_pay, pi.is_true_up_period, \
                pi.tax_method, pi.applied_ter_rate, pi.breakdown_json \
         FROM payroll_items pi JOIN employees e ON e.id = pi.employee_id \
         WHERE pi.tenant_id = $1 AND pi.payroll_run_id = $2 ORDER BY e.employee_code ASC",
    )
    .bind(tenant_id).bind(run_id).fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;

    let items = item_rows
        .into_iter()
        .map(|r| PayrollItemDto {
            id: r.id, payroll_run_id: r.payroll_run_id, employee_id: r.employee_id,
            employee_code: r.employee_code, employee_name: r.full_name,
            cost_center_outlet_id: r.cost_center_outlet_id,
            base_salary_snapshot: r.base_salary_snapshot, overtime_pay: r.overtime_pay,
            other_earnings: r.other_earnings, gross_pay: r.gross_pay,
            bpjs_company: r.bpjs_company, bpjs_employee: r.bpjs_employee,
            pph21_ter: r.pph21_ter, cash_advance_deduction: r.cash_advance_deduction,
            other_deductions: r.other_deductions, net_pay: r.net_pay,
            is_true_up_period: r.is_true_up_period, tax_method: r.tax_method,
            applied_ter_rate: r.applied_ter_rate, breakdown_json: r.breakdown_json,
        })
        .collect();
    Ok(PayrollRunDetailDto { run: map_run_row(run_row), items })
}

pub async fn approve_payroll_run_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    run_id: Uuid,
    finance_tier: &str,
) -> AppResult<PayrollRunDto> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT status::text FROM payroll_runs WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(run_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_hr_db_err)?;
    let (current,) = row.ok_or_else(|| AppError::NotFound("Payroll run tidak ditemukan".to_owned()))?;
    if current != "DRAFT" {
        return Err(AppError::Conflict(format!("Hanya payroll berstatus DRAFT yang dapat disetujui (saat ini: {current})")));
    }
    let gl_active = crate::services::gl_journal_service::is_gl_cutover_active_in_tx(tx, tenant_id).await?;
    let mode = resolve_payroll_posting_mode(finance_tier, gl_active);
    sqlx::query(
        "UPDATE payroll_runs SET status = 'APPROVED'::payroll_run_status, \
         posting_mode_snapshot = $2::payroll_posting_mode, \
         approved_by_user_id = $3, approved_at = NOW() WHERE id = $1",
    )
    .bind(run_id).bind(mode.as_str()).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_hr_db_err)?;
    Ok(get_payroll_run_detail_in_tx(tx, tenant_id, run_id).await?.run)
}

pub async fn pay_payroll_run_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    run_id: Uuid,
) -> AppResult<PayrollRunDto> {
    let row: Option<(String, String, Decimal, i32, i32, String)> = sqlx::query_as(
        "SELECT status::text, posting_mode_snapshot::text, total_net_pay, \
                period_year, period_month, idempotency_key \
         FROM payroll_runs WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(run_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_hr_db_err)?;
    let (status, posting_mode, total_net, yr, mo, idem) =
        row.ok_or_else(|| AppError::NotFound("Payroll run tidak ditemukan".to_owned()))?;
    if status != "APPROVED" {
        return Err(AppError::Conflict(format!(
            "Payroll berstatus {status} tidak dapat dibayar (wajib APPROVED dan PAID bersifat append-only)"
        )));
    }

    let ded_rows: Vec<(Uuid, Decimal)> = sqlx::query_as(
        "SELECT employee_id, cash_advance_deduction FROM payroll_items \
         WHERE tenant_id = $1 AND payroll_run_id = $2 AND cash_advance_deduction > 0",
    )
    .bind(tenant_id).bind(run_id).fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;
    for (emp_id, mut to_deduct) in ded_rows {
        let advs: Vec<(Uuid, Decimal)> = sqlx::query_as(
            "SELECT id, remaining_balance FROM employee_cash_advances \
             WHERE tenant_id = $1 AND employee_id = $2 AND status = 'DISBURSED' AND remaining_balance > 0 \
             ORDER BY disbursed_at ASC NULLS LAST, created_at ASC FOR UPDATE",
        )
        .bind(tenant_id).bind(emp_id).fetch_all(&mut **tx).await.map_err(map_hr_db_err)?;
        for (adv_id, rem) in advs {
            if to_deduct <= Decimal::ZERO {
                break;
            }
            let take = to_deduct.min(rem);
            let next_rem = rem - take;
            let next_status = if next_rem == Decimal::ZERO { "REPAID" } else { "DISBURSED" };
            sqlx::query(
                "UPDATE employee_cash_advances SET remaining_balance = $2, status = $3::cash_advance_status WHERE id = $1",
            )
            .bind(adv_id).bind(next_rem).bind(next_status)
            .execute(&mut **tx).await.map_err(map_hr_db_err)?;
            to_deduct -= take;
        }
    }

    sqlx::query("UPDATE payroll_runs SET status = 'PAID'::payroll_run_status, paid_at = NOW() WHERE id = $1")
        .bind(run_id).execute(&mut **tx).await.map_err(map_hr_db_err)?;

    if posting_mode == "CASH_LEDGER" && total_net > Decimal::ZERO {
        sqlx::query(
            "INSERT INTO cash_ledger_entries \
             (id, tenant_id, allocation, direction, entry_kind, amount, occurred_at, \
              ref_table, ref_id, notes, idempotency_key) \
             VALUES ($1,$2,'BISNIS'::expense_allocation,'OUT'::cash_direction, \
                     'PAYROLL_EXPENSE'::cash_entry_kind,$3,NOW(),'payroll_runs',$4,$5,$6) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(total_net).bind(run_id)
        .bind(format!("Pembayaran payroll periode {yr:04}-{mo:02}"))
        .bind(format!("hr-payroll-pay-{idem}"))
        .execute(&mut **tx).await.map_err(map_hr_db_err)?;
    } else if posting_mode == "DOUBLE_ENTRY_GL" && total_net > Decimal::ZERO {
        use crate::services::gl_journal_service::{post_mapped_event_journal_in_tx, MappedEventJournalInput};
        let today = Utc::now().date_naive();
        for (evt, tag) in [("payroll_accrual", "acc"), ("payroll_payment", "pay")] {
            let desc = format!("{} payroll {yr:04}-{mo:02}", if tag == "acc" { "Akrual" } else { "Pembayaran" });
            post_mapped_event_journal_in_tx(tx, tenant_id, MappedEventJournalInput {
                actor_user_id, event_type: evt, entry_date: today, amount: total_net,
                description: &desc, idempotency_key: &format!("hr-payroll-gl-{tag}-{idem}"),
            }).await?;
        }
    }

    Ok(get_payroll_run_detail_in_tx(tx, tenant_id, run_id).await?.run)
}

pub async fn create_adjustment_run_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    original_run_id: Uuid,
    req: &CreateAdjustmentRunRequest,
) -> AppResult<PayrollRunDto> {
    let orig: Option<(i32, i32, String)> = sqlx::query_as(
        "SELECT period_year, period_month, status::text FROM payroll_runs WHERE id = $1 AND tenant_id = $2",
    )
    .bind(original_run_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_hr_db_err)?;
    let (yr, mo, st) = orig.ok_or_else(|| AppError::NotFound("Payroll run acuan tidak ditemukan".to_owned()))?;
    if st != "PAID" {
        return Err(AppError::Conflict("Run penyesuaian (ADJUSTMENT) hanya dapat dibuat dari payroll PAID".to_owned()));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO payroll_runs \
         (id, tenant_id, period_year, period_month, run_kind, adjustment_of_run_id, \
          status, posting_mode_snapshot, notes, idempotency_key) \
         VALUES ($1,$2,$3,$4,'ADJUSTMENT'::payroll_run_kind,$5,'DRAFT'::payroll_run_status,'NONE'::payroll_posting_mode,$6,$7)",
    )
    .bind(id).bind(tenant_id).bind(yr).bind(mo).bind(original_run_id)
    .bind(req.notes.trim()).bind(req.idempotency_key.trim())
    .execute(&mut **tx).await.map_err(map_hr_db_err)?;
    Ok(get_payroll_run_detail_in_tx(tx, tenant_id, id).await?.run)
}

pub async fn build_payslip_pdf_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
) -> AppResult<(String, Vec<u8>)> {
    let r: PayslipDbRow = sqlx::query_as(
        "SELECT t.business_name AS tenant_name, pr.period_year, pr.period_month, pr.run_kind::text AS run_kind, \
                e.employee_code, e.full_name, d.name AS department_name, jp.name AS job_position_name, \
                e.ptkp_status, pi.tax_method, pi.gross_pay, pi.bpjs_company, pi.bpjs_employee, \
                pi.pph21_ter, pi.cash_advance_deduction, pi.other_deductions, pi.net_pay, pi.breakdown_json \
         FROM payroll_items pi \
         JOIN payroll_runs pr ON pr.id = pi.payroll_run_id \
         JOIN tenants t ON t.id = pi.tenant_id \
         JOIN employees e ON e.id = pi.employee_id \
         JOIN departments d ON d.id = e.department_id \
         JOIN job_positions jp ON jp.id = e.job_position_id \
         WHERE pi.id = $1 AND pi.tenant_id = $2",
    )
    .bind(item_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_hr_db_err)?
    .ok_or_else(|| AppError::NotFound("Item slip gaji tidak ditemukan".to_owned()))?;

    let mut lines = Vec::new();
    if let Some(arr) = r.breakdown_json.as_array() {
        for obj in arr {
            let code = obj.get("code").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            let amt = obj.get("amount").and_then(|v| v.as_str()).and_then(|s| s.parse().ok()).unwrap_or(Decimal::ZERO);
            lines.push((code, kind, amt));
        }
    }
    let period_label = format!("{:04}-{:02}", r.period_year, r.period_month);
    let filename = format!("payslip-{}-{period_label}.pdf", r.employee_code.to_ascii_lowercase());
    let pdf = render_payslip_pdf(&PayslipPdfData {
        tenant_name: r.tenant_name, period_label, run_kind: r.run_kind,
        employee_code: r.employee_code, employee_name: r.full_name,
        department_name: r.department_name, job_position_name: r.job_position_name,
        ptkp_status: r.ptkp_status, tax_method: r.tax_method,
        gross_pay: r.gross_pay, bpjs_company: r.bpjs_company, bpjs_employee: r.bpjs_employee,
        pph21_ter: r.pph21_ter, cash_advance_deduction: r.cash_advance_deduction,
        other_deductions: r.other_deductions, net_pay: r.net_pay, lines,
    });
    Ok((filename, pdf))
}
