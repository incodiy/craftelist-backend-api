use chrono::NaiveDate;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::gl_journal_service::{
    get_inventory_gl_reconciliation_in_tx, get_trial_balance_in_tx,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::report_export_service::{ReportExportFilter, MAX_REPORT_ROWS};

pub async fn fetch_hr_attendance_payroll_rows(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: &ReportExportFilter,
) -> AppResult<Vec<Vec<String>>> {
    let lim = (MAX_REPORT_ROWS + 1) as i64;
    type HrAttPayrollRow = (
        NaiveDate,
        String,
        String,
        Option<String>,
        String,
        i32,
        i32,
        bool,
        Option<Decimal>,
    );
    let rows: Vec<HrAttPayrollRow> = sqlx::query_as(
        "SELECT al.shift_work_date, e.employee_code, e.full_name, o.code, \
                CASE WHEN al.late_minutes > 0 THEN 'LATE' WHEN al.clock_in_at IS NOT NULL THEN 'PRESENT' ELSE 'ABSENT' END, \
                al.late_minutes, \
                COALESCE((SELECT ROUND(SUM(ot.hours) * 60)::int FROM overtime_requests ot \
                          WHERE ot.tenant_id = al.tenant_id AND ot.employee_id = al.employee_id \
                            AND ot.work_date = al.shift_work_date AND ot.status = 'APPROVED'), 0), \
                al.missing_clockout, \
                (SELECT pi.net_pay FROM payroll_items pi \
                 JOIN payroll_runs pr ON pr.id = pi.payroll_run_id \
                 WHERE pi.tenant_id = al.tenant_id AND pi.employee_id = al.employee_id \
                   AND pr.period_year = EXTRACT(YEAR FROM al.shift_work_date)::int \
                   AND pr.period_month = EXTRACT(MONTH FROM al.shift_work_date)::int \
                 ORDER BY pr.created_at DESC LIMIT 1) \
         FROM attendance_logs al \
         JOIN employees e ON e.id = al.employee_id AND e.tenant_id = al.tenant_id \
         LEFT JOIN outlets o ON o.id = al.scheduled_outlet_id AND o.tenant_id = al.tenant_id \
         WHERE al.tenant_id = $1 \
           AND ($4::uuid IS NULL OR al.scheduled_outlet_id = $4) \
           AND al.shift_work_date BETWEEN $2 AND $3 \
         ORDER BY al.shift_work_date DESC, e.employee_code ASC LIMIT $5",
    )
    .bind(tenant_id)
    .bind(f.date_from)
    .bind(f.date_to)
    .bind(f.outlet_id)
    .bind(lim)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            vec![
                r.0.to_string(),
                r.1,
                r.2,
                r.3.unwrap_or_else(|| "HQ".to_owned()),
                r.4,
                r.5.to_string(),
                r.6.to_string(),
                if r.7 { "YA" } else { "TIDAK" }.to_owned(),
                r.8.map(|d| d.normalize().to_string()).unwrap_or_default(),
            ]
        })
        .collect())
}

pub async fn fetch_gl_trial_balance_rows(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<Vec<String>>> {
    let (tb, _summary) = get_trial_balance_in_tx(tx, tenant_id, None, None, None).await?;
    Ok(tb
        .into_iter()
        .map(|r| {
            vec![
                r.code,
                r.name,
                r.account_type,
                r.total_debit.normalize().to_string(),
                r.total_credit.normalize().to_string(),
                r.ending_balance.normalize().to_string(),
            ]
        })
        .collect())
}

pub async fn fetch_gateway_inv_recon_rows(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: &ReportExportFilter,
) -> AppResult<Vec<Vec<String>>> {
    let inv = get_inventory_gl_reconciliation_in_tx(tx, tenant_id, f.outlet_id).await?;
    let mut out = vec![
        vec![
            "INVENTORY_RECON".to_owned(),
            "Nilai Persediaan FEFO vs Saldo GL Persediaan".to_owned(),
            inv.inventory_lots_value.normalize().to_string(),
            inv.gl_inventory_balance.normalize().to_string(),
            inv.variance.normalize().to_string(),
            f.date_to.to_string(),
        ],
    ];
    let settlements: Vec<(String, NaiveDate, String, Decimal, Decimal, Decimal, Decimal)> =
        sqlx::query_as(
            "SELECT provider::text, payout_date, bank_reference, gross_amount, total_mdr_fee, total_ppn_fee, variance_amount \
             FROM gateway_settlements \
             WHERE tenant_id = $1 AND payout_date BETWEEN $2 AND $3 \
             ORDER BY payout_date DESC LIMIT 1000",
        )
        .bind(tenant_id)
        .bind(f.date_from)
        .bind(f.date_to)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;

    for s in settlements {
        out.push(vec![
            format!("GATEWAY_{}", s.0),
            s.2,
            s.3.normalize().to_string(),
            (s.4 + s.5).normalize().to_string(),
            s.6.normalize().to_string(),
            s.1.to_string(),
        ]);
    }
    Ok(out)
}
