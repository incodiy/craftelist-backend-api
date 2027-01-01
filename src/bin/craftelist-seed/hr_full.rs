use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::error::{AppError, AppResult};

struct CompSeed<'a> {
    code: &'a str,
    name: &'a str,
    kind: &'a str,
    taxable: bool,
    jht_jp: bool,
    rate: Option<&'a str>,
    fixed: Option<&'a str>,
    cap: Option<&'a str>,
}

/// Idempotent Wave C HR FULL demo seeder (`leave_types`, configurable BPJS/allowance components,
/// sample leave, overtime, and cash advance for `oven-ibu`). Zero hardcoded tax brackets (those live in `0033`).
pub async fn seed_hr_full_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tid: Uuid,
    owner_id: Uuid,
    outlet_id: Uuid,
    emp_baker: Uuid,
    emp_pastry: Uuid,
    today: NaiveDate,
) -> AppResult<()> {
    let eff = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();

    let lt_annual = upsert_leave_type(tx, tid, "ANNUAL", "Cuti Tahunan", true, 12).await?;
    let _lt_sick = upsert_leave_type(tx, tid, "SICK", "Cuti Sakit", true, 0).await?;
    let _lt_unpaid = upsert_leave_type(tx, tid, "UNPAID", "Izin Tanpa Gaji", false, 0).await?;

    let comps = [
        CompSeed { code: "BPJS_KES_COMP", name: "BPJS Kesehatan (Perusahaan)", kind: "COMPANY_CONTRIBUTION", taxable: false, jht_jp: false, rate: Some("4.0000"), fixed: None, cap: Some("12000000") },
        CompSeed { code: "BPJS_KES_EMP", name: "BPJS Kesehatan (Karyawan)", kind: "DEDUCTION", taxable: false, jht_jp: false, rate: Some("1.0000"), fixed: None, cap: Some("12000000") },
        CompSeed { code: "BPJS_JHT_COMP", name: "BPJS JHT (Perusahaan)", kind: "COMPANY_CONTRIBUTION", taxable: false, jht_jp: false, rate: Some("3.7000"), fixed: None, cap: None },
        CompSeed { code: "BPJS_JHT_EMP", name: "BPJS JHT (Karyawan)", kind: "DEDUCTION", taxable: false, jht_jp: true, rate: Some("2.0000"), fixed: None, cap: None },
        CompSeed { code: "BPJS_JP_COMP", name: "BPJS JP (Perusahaan)", kind: "COMPANY_CONTRIBUTION", taxable: false, jht_jp: false, rate: Some("2.0000"), fixed: None, cap: Some("10547400") },
        CompSeed { code: "BPJS_JP_EMP", name: "BPJS JP (Karyawan)", kind: "DEDUCTION", taxable: false, jht_jp: true, rate: Some("1.0000"), fixed: None, cap: Some("10547400") },
        CompSeed { code: "ALLOW_MEAL", name: "Tunjangan Makan Bulanan", kind: "EARNING", taxable: true, jht_jp: false, rate: None, fixed: Some("500000"), cap: None },
    ];
    for c in &comps {
        upsert_comp(tx, tid, c, eff).await?;
    }

    // Idempotent sample leave (APPROVED)
    let leave_exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM leave_requests WHERE tenant_id = $1 AND employee_id = $2 AND reason = 'Seed: Cuti keluarga tahunan' LIMIT 1",
    ).bind(tid).bind(emp_pastry).fetch_optional(&mut **tx).await?;
    if leave_exists.is_none() {
        sqlx::query(
            "INSERT INTO leave_requests (id, tenant_id, employee_id, leave_type_id, start_date, end_date, total_days, status, reason, approved_by_user_id, approved_at) \
             VALUES ($1,$2,$3,$4,$5,$5,1,'APPROVED'::leave_request_status,'Seed: Cuti keluarga tahunan',$6,NOW())",
        )
        .bind(Uuid::now_v7()).bind(tid).bind(emp_pastry).bind(lt_annual).bind(today).bind(owner_id)
        .execute(&mut **tx).await?;
    }

    // Idempotent sample overtime (APPROVED)
    let ot_exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM overtime_requests WHERE tenant_id = $1 AND employee_id = $2 AND notes = 'Seed: Produksi pesanan hampers' LIMIT 1",
    ).bind(tid).bind(emp_baker).fetch_optional(&mut **tx).await?;
    if ot_exists.is_none() {
        sqlx::query(
            "INSERT INTO overtime_requests (id, tenant_id, employee_id, work_date, hours, multiplier, status, notes, approved_by_user_id, approved_at) \
             VALUES ($1,$2,$3,$4,2.00,1.50,'APPROVED'::overtime_request_status,'Seed: Produksi pesanan hampers',$5,NOW())",
        )
        .bind(Uuid::now_v7()).bind(tid).bind(emp_baker).bind(today).bind(owner_id)
        .execute(&mut **tx).await?;
    }

    // Idempotent sample cash advance (DISBURSED)
    let ca_idem = "seed-hr-kasbon-emp001";
    let ca_existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM employee_cash_advances WHERE tenant_id = $1 AND idempotency_key = $2",
    ).bind(tid).bind(ca_idem).fetch_optional(&mut **tx).await?;
    if ca_existing.is_none() {
        let ca_id = Uuid::now_v7();
        let amt: Decimal = "1000000".parse().unwrap();
        let inst: Decimal = "250000".parse().unwrap();
        sqlx::query(
            "INSERT INTO employee_cash_advances (id, tenant_id, employee_id, outlet_id, amount, remaining_balance, installment_amount, disbursed_at, status, notes, idempotency_key) \
             VALUES ($1,$2,$3,$4,$5,$5,$6,$7,'DISBURSED'::cash_advance_status,'Seed: Kasbon awal operasional',$8)",
        )
        .bind(ca_id).bind(tid).bind(emp_baker).bind(outlet_id).bind(amt).bind(inst).bind(today).bind(ca_idem)
        .execute(&mut **tx).await?;

        sqlx::query(
            "INSERT INTO cash_ledger_entries (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, ref_table, ref_id, notes, idempotency_key, created_by_user_id) \
             VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,'EMPLOYEE_CASH_ADVANCE'::cash_entry_kind,$4,NOW(),'employee_cash_advances',$5,'Seed: Pencairan kasbon EMP-001 (piutang)',$6,$7) \
             ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7()).bind(tid).bind(outlet_id).bind(amt).bind(ca_id).bind("hr-kasbon-disb-seed-emp001").bind(owner_id)
        .execute(&mut **tx).await?;
    }

    sqlx::query(
        "INSERT INTO tenant_module_usage (tenant_id, module_code, tier_level, has_historical_data) \
         VALUES ($1, 'hr', 'FULL'::module_usage_tier, TRUE) \
         ON CONFLICT (tenant_id, module_code, tier_level) DO NOTHING",
    )
    .bind(tid).execute(&mut **tx).await?;

    Ok(())
}

async fn upsert_leave_type(
    tx: &mut Transaction<'_, Postgres>,
    tid: Uuid,
    code: &str,
    name: &str,
    is_paid: bool,
    quota: i32,
) -> AppResult<Uuid> {
    if let Some((id,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM leave_types WHERE tenant_id = $1 AND code = $2 AND deleted_at IS NULL",
    ).bind(tid).bind(code).fetch_optional(&mut **tx).await? {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO leave_types (id, tenant_id, code, name, is_paid, annual_quota_days, is_active) VALUES ($1,$2,$3,$4,$5,$6,TRUE)")
        .bind(id).bind(tid).bind(code).bind(name).bind(is_paid).bind(quota)
        .execute(&mut **tx).await?;
    Ok(id)
}

async fn upsert_comp(
    tx: &mut Transaction<'_, Postgres>,
    tid: Uuid,
    c: &CompSeed<'_>,
    eff: NaiveDate,
) -> AppResult<()> {
    let exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM payroll_components WHERE tenant_id = $1 AND code = $2 AND effective_from = $3 AND deleted_at IS NULL",
    ).bind(tid).bind(c.code).bind(eff).fetch_optional(&mut **tx).await?;
    if exists.is_some() {
        return Ok(());
    }
    let parse_opt = |s: Option<&str>| -> AppResult<Option<Decimal>> {
        match s {
            Some(v) => Ok(Some(v.parse().map_err(|e| AppError::Internal(format!("decimal seed: {e}")))?)),
            None => Ok(None),
        }
    };
    sqlx::query(
        "INSERT INTO payroll_components (id, tenant_id, code, name, component_type, is_taxable, is_jht_or_jp_deduction, rate_percent, fixed_amount, wage_cap_amount, effective_from, is_active) \
         VALUES ($1,$2,$3,$4,$5::payroll_component_type,$6,$7,$8,$9,$10,$11,TRUE)",
    )
    .bind(Uuid::now_v7()).bind(tid).bind(c.code).bind(c.name).bind(c.kind)
    .bind(c.taxable).bind(c.jht_jp)
    .bind(parse_opt(c.rate)?).bind(parse_opt(c.fixed)?).bind(parse_opt(c.cap)?)
    .bind(eff).execute(&mut **tx).await?;
    Ok(())
}
