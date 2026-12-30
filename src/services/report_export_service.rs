use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::report_export::{render_report_pdf, render_xlsx_bytes};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_HR_ADMIN, ROLE_OWNER};
use crate::services::finance_service::compute_pnl_in_tx;
use crate::services::import_parser::format_csv_document;
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::report_enterprise_fetch::{
    fetch_gateway_inv_recon_rows, fetch_gl_trial_balance_rows, fetch_hr_attendance_payroll_rows,
};

pub const MAX_REPORT_DAYS_LITE: i64 = 90;
pub const MAX_REPORT_DAYS_FULL: i64 = 366;
pub const MAX_REPORT_ROWS: usize = 10_000;

pub const VALID_REPORT_TYPES: &[&str] = &[
    "SALES_SUMMARY",
    "BATCH_HPP",
    "FEFO_MOVEMENTS",
    "CASHIER_SHIFTS",
    "PROFIT_AND_LOSS",
    "HR_ATTENDANCE_PAYROLL",
    "GL_TRIAL_BALANCE",
    "GATEWAY_INV_RECON",
];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReportExportFilter {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReportExportJobDto {
    pub id: Uuid,
    pub report_type: String,
    pub export_format: String,
    pub status: String,
    pub row_count: i32,
    pub filter_params: ReportExportFilter,
    pub error_summary: Option<String>,
    pub has_output_asset: bool,
    pub completed_at: Option<String>,
    pub created_at: String,
}

pub struct RenderedReportBytes {
    pub filename: String,
    pub content_type: &'static str,
    pub bytes: Vec<u8>,
    pub row_count: usize,
}

pub struct RenderedReportDataset {
    pub slug: &'static str,
    pub title: &'static str,
    pub headers: &'static [&'static str],
    pub rows: Vec<Vec<String>>,
}

pub fn validate_report_type(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "SALES_SUMMARY" => Ok("SALES_SUMMARY"),
        "BATCH_HPP" => Ok("BATCH_HPP"),
        "FEFO_MOVEMENTS" => Ok("FEFO_MOVEMENTS"),
        "CASHIER_SHIFTS" => Ok("CASHIER_SHIFTS"),
        "PROFIT_AND_LOSS" => Ok("PROFIT_AND_LOSS"),
        "HR_ATTENDANCE_PAYROLL" => Ok("HR_ATTENDANCE_PAYROLL"),
        "GL_TRIAL_BALANCE" => Ok("GL_TRIAL_BALANCE"),
        "GATEWAY_INV_RECON" => Ok("GATEWAY_INV_RECON"),
        _ => Err(AppError::validation("report_type", "Jenis laporan tidak dikenali")),
    }
}

pub fn validate_export_format(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "CSV" => Ok("CSV"),
        "XLSX" => Ok("XLSX"),
        "PDF" => Ok("PDF"),
        _ => Err(AppError::validation("export_format", "Format ekspor harus CSV, XLSX, atau PDF")),
    }
}

pub fn is_enterprise_report(report_type: &str) -> bool {
    matches!(
        report_type,
        "HR_ATTENDANCE_PAYROLL" | "GL_TRIAL_BALANCE" | "GATEWAY_INV_RECON"
    )
}

pub fn is_owner_only_report(report_type: &str) -> bool {
    matches!(report_type, "BATCH_HPP" | "PROFIT_AND_LOSS")
}

pub fn guard_report_rbac(role: &str, report_type: &str) -> AppResult<()> {
    match report_type {
        "HR_ATTENDANCE_PAYROLL" => {
            if !matches!(role, ROLE_OWNER | ROLE_HR_ADMIN) {
                return Err(AppError::Forbidden("Laporan SDM & Payroll hanya untuk Owner atau Admin HR".to_owned()));
            }
        }
        "GL_TRIAL_BALANCE" | "GATEWAY_INV_RECON" => {
            if !matches!(role, ROLE_OWNER | ROLE_FINANCE_ADMIN) {
                return Err(AppError::Forbidden("Laporan GL & Rekonsiliasi hanya untuk Owner atau Admin Keuangan".to_owned()));
            }
        }
        "PROFIT_AND_LOSS" | "BATCH_HPP" => {
            if role != ROLE_OWNER && !(report_type == "PROFIT_AND_LOSS" && role == ROLE_FINANCE_ADMIN) {
                return Err(AppError::Forbidden("Laporan HPP Batch dan Laba Rugi terbatas untuk Owner/Admin Keuangan".to_owned()));
            }
        }
        _ => {
            if !matches!(role, ROLE_OWNER | ROLE_ADMIN | ROLE_FINANCE_ADMIN | ROLE_HR_ADMIN) {
                return Err(AppError::Forbidden("Peran Anda tidak diizinkan mengekspor laporan ini".to_owned()));
            }
        }
    }
    Ok(())
}

pub fn validate_date_range_for_tier(date_from: NaiveDate, date_to: NaiveDate, is_full: bool) -> AppResult<()> {
    if date_to < date_from {
        return Err(AppError::validation("date_to", "Tanggal akhir tidak boleh lebih awal dari tanggal awal"));
    }
    let span = (date_to - date_from).num_days() + 1;
    let max_days = if is_full { MAX_REPORT_DAYS_FULL } else { MAX_REPORT_DAYS_LITE };
    if span > max_days {
        return Err(AppError::validation(
            "date_to",
            format!("Rentang laporan paket Anda maksimal {max_days} hari (upgrade Reporting FULL untuk hingga 366 hari)"),
        ));
    }
    Ok(())
}

fn ensure_row_limit(len: usize) -> AppResult<()> {
    if len > MAX_REPORT_ROWS {
        return Err(AppError::validation(
            "export",
            format!("Jumlah baris melebihi batas {MAX_REPORT_ROWS}; persempit rentang tanggal atau outlet"),
        ));
    }
    Ok(())
}

pub async fn insert_export_audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    action: &str,
    job_id: Uuid,
    report_type: &str,
    row_count: usize,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1, $2, $3, $4, 'data_export_jobs', $5, 'ALLOW'::audit_result, $6)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(action).bind(job_id)
    .bind(json!({ "report_type": report_type, "row_count": row_count }))
    .execute(&mut **tx).await.map_err(map_db_err)?;
    Ok(())
}

pub async fn fetch_report_dataset_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    report_type: &str,
    filter: &ReportExportFilter,
) -> AppResult<RenderedReportDataset> {
    if let Some(oid) = filter.outlet_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(oid).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if ok.is_none() {
            return Err(AppError::validation("outlet_id", "Outlet tidak ditemukan"));
        }
    }

    let (slug, title, headers, rows): (&str, &str, &[&str], Vec<Vec<String>>) = match report_type {
        "SALES_SUMMARY" => (
            "penjualan_po",
            "Rekap Penjualan & PO",
            &[
                "order_no", "outlet_code", "channel", "order_type", "fulfillment_type", "status",
                "pickup_date", "subtotal_amount", "discount_amount", "tax_amount",
                "service_charge_amount", "delivery_fee_amount", "total_amount",
                "deposit_liability_amount", "paid_amount", "void_reason_kind", "completed_at", "created_at",
            ],
            fetch_sales_rows(tx, tenant_id, filter).await?,
        ),
        "BATCH_HPP" => (
            "hpp_batch",
            "HPP per Batch Produksi",
            &[
                "batch_code", "outlet_code", "recipe_name", "status", "multiplier",
                "expected_yield_qty", "actual_yield_qty", "total_actual_material_cost",
                "unit_direct_cogs", "waste_spoilage_expense", "completed_at",
            ],
            fetch_batch_hpp_rows(tx, tenant_id, filter).await?,
        ),
        "FEFO_MOVEMENTS" => (
            "mutasi_fefo",
            "Mutasi & Saldo FEFO",
            &[
                "created_at", "outlet_code", "sku_code", "item_name", "lot_code",
                "expiry_date", "movement_type", "qty_delta", "value_delta", "ref_table",
            ],
            fetch_fefo_rows(tx, tenant_id, filter).await?,
        ),
        "CASHIER_SHIFTS" => (
            "shift_kasir",
            "Laporan Register & Shift Kas",
            &[
                "outlet_code", "cashier_user_id", "device_id", "status", "opened_at", "closed_at",
                "opening_cash", "expected_cash", "actual_counted_cash", "cash_variance", "variance_reason",
            ],
            fetch_shift_rows(tx, tenant_id, filter).await?,
        ),
        "PROFIT_AND_LOSS" => (
            "laba_rugi",
            "Laporan Laba Rugi (Dual-Costing)",
            &["metric", "amount_idr", "date_from", "date_to", "outlet_id"],
            fetch_pnl_rows(tx, tenant_id, filter).await?,
        ),
        "HR_ATTENDANCE_PAYROLL" => (
            "sdm_absensi_payroll",
            "Rekap Absensi & Payroll SDM",
            &[
                "work_date", "employee_code", "full_name", "outlet_code", "status",
                "late_minutes", "overtime_minutes", "missing_clockout", "monthly_net_pay",
            ],
            fetch_hr_attendance_payroll_rows(tx, tenant_id, filter).await?,
        ),
        "GL_TRIAL_BALANCE" => (
            "neraca_saldo_gl",
            "Neraca Saldo (Trial Balance GL)",
            &["account_code", "account_name", "account_type", "total_debit", "total_credit", "ending_balance"],
            fetch_gl_trial_balance_rows(tx, tenant_id).await?,
        ),
        "GATEWAY_INV_RECON" => (
            "rekonsiliasi_gateway_persediaan",
            "Rekonsiliasi Gateway & Persediaan GL",
            &["category", "reference", "gross_or_subledger", "fee_or_gl", "variance", "date"],
            fetch_gateway_inv_recon_rows(tx, tenant_id, filter).await?,
        ),
        _ => return Err(AppError::validation("report_type", "Jenis laporan tidak dikenali")),
    };
    ensure_row_limit(rows.len())?;
    Ok(RenderedReportDataset { slug, title, headers, rows })
}

pub async fn render_report_format_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    report_type: &str,
    export_format: &str,
    filter: &ReportExportFilter,
) -> AppResult<RenderedReportBytes> {
    let ds = fetch_report_dataset_in_tx(tx, tenant_id, report_type, filter).await?;
    let stem = format!(
        "laporan_{}_{}_{}",
        ds.slug,
        filter.date_from.format("%Y%m%d"),
        filter.date_to.format("%Y%m%d")
    );
    match export_format {
        "XLSX" => {
            let bytes = render_xlsx_bytes(ds.title, ds.headers, &ds.rows);
            Ok(RenderedReportBytes {
                filename: format!("{stem}.xlsx"),
                content_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                bytes,
                row_count: ds.rows.len(),
            })
        }
        "PDF" => {
            let sub = format!("Periode {} s.d. {}", filter.date_from, filter.date_to);
            let bytes = render_report_pdf(ds.title, &sub, ds.headers, &ds.rows);
            Ok(RenderedReportBytes {
                filename: format!("{stem}.pdf"),
                content_type: "application/pdf",
                bytes,
                row_count: ds.rows.len(),
            })
        }
        _ => {
            let csv = format_csv_document(ds.headers, &ds.rows);
            Ok(RenderedReportBytes {
                filename: format!("{stem}.csv"),
                content_type: "text/csv; charset=utf-8",
                bytes: csv.into_bytes(),
                row_count: ds.rows.len(),
            })
        }
    }
}

#[derive(sqlx::FromRow)]
struct SalesExportRow {
    order_no: String, outlet_code: String, channel: String, order_type: String,
    fulfillment_type: String, status: String, pickup_date: Option<NaiveDate>,
    subtotal_amount: Decimal, discount_amount: Decimal, tax_amount: Decimal,
    service_charge_amount: Decimal, delivery_fee_amount: Decimal, total_amount: Decimal,
    deposit_liability_amount: Decimal, paid_amount: Decimal, void_reason_kind: Option<String>,
    completed_at: Option<DateTime<Utc>>, created_at: DateTime<Utc>,
}

async fn fetch_sales_rows(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, f: &ReportExportFilter) -> AppResult<Vec<Vec<String>>> {
    let lim = (MAX_REPORT_ROWS + 1) as i64;
    let rows: Vec<SalesExportRow> = sqlx::query_as(
        "SELECT o.order_no, ot.code AS outlet_code, o.channel::text AS channel, o.order_type::text AS order_type, \
                o.fulfillment_type::text AS fulfillment_type, o.status::text AS status, o.pickup_date, \
                o.subtotal_amount, o.discount_amount, o.tax_amount, o.service_charge_amount, \
                o.delivery_fee_amount, o.total_amount, o.deposit_liability_amount, o.paid_amount, \
                o.void_reason_kind::text AS void_reason_kind, o.completed_at, o.created_at \
         FROM orders o JOIN outlets ot ON ot.id = o.outlet_id AND ot.tenant_id = o.tenant_id \
         JOIN tenants t ON t.id = o.tenant_id \
         WHERE o.tenant_id = $1 AND ($4::uuid IS NULL OR o.outlet_id = $4) \
           AND (o.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         ORDER BY o.created_at DESC LIMIT $5",
    )
    .bind(tenant_id).bind(f.date_from).bind(f.date_to).bind(f.outlet_id).bind(lim)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok(rows.into_iter().map(|r| vec![
        r.order_no, r.outlet_code, r.channel, r.order_type, r.fulfillment_type, r.status,
        r.pickup_date.map(|d| d.to_string()).unwrap_or_default(),
        r.subtotal_amount.normalize().to_string(), r.discount_amount.normalize().to_string(),
        r.tax_amount.normalize().to_string(), r.service_charge_amount.normalize().to_string(),
        r.delivery_fee_amount.normalize().to_string(), r.total_amount.normalize().to_string(),
        r.deposit_liability_amount.normalize().to_string(), r.paid_amount.normalize().to_string(),
        r.void_reason_kind.unwrap_or_default(),
        r.completed_at.map(|dt| dt.to_rfc3339()).unwrap_or_default(), r.created_at.to_rfc3339(),
    ]).collect())
}

async fn fetch_batch_hpp_rows(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, f: &ReportExportFilter) -> AppResult<Vec<Vec<String>>> {
    let lim = (MAX_REPORT_ROWS + 1) as i64;
    type BatchHppExportRow = (String, String, String, String, Decimal, Decimal, Option<Decimal>, Decimal, Option<Decimal>, Decimal, Option<DateTime<Utc>>);
    let rows: Vec<BatchHppExportRow> = sqlx::query_as(
        "SELECT pb.batch_code, ot.code, r.name, pb.status::text, pb.multiplier, pb.expected_yield_qty, \
                pb.actual_yield_qty, pb.total_actual_material_cost, pb.unit_direct_cogs, pb.waste_spoilage_expense, pb.completed_at \
         FROM production_batches pb JOIN outlets ot ON ot.id = pb.outlet_id AND ot.tenant_id = pb.tenant_id \
         JOIN recipes r ON r.id = pb.recipe_id AND r.tenant_id = pb.tenant_id JOIN tenants t ON t.id = pb.tenant_id \
         WHERE pb.tenant_id = $1 AND pb.deleted_at IS NULL AND ($4::uuid IS NULL OR pb.outlet_id = $4) \
           AND (pb.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         ORDER BY pb.created_at DESC LIMIT $5",
    )
    .bind(tenant_id).bind(f.date_from).bind(f.date_to).bind(f.outlet_id).bind(lim)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok(rows.into_iter().map(|r| vec![
        r.0, r.1, r.2, r.3, r.4.normalize().to_string(), r.5.normalize().to_string(),
        r.6.map(|d| d.normalize().to_string()).unwrap_or_default(), r.7.normalize().to_string(),
        r.8.map(|d| d.normalize().to_string()).unwrap_or_default(), r.9.normalize().to_string(),
        r.10.map(|dt| dt.to_rfc3339()).unwrap_or_default(),
    ]).collect())
}

async fn fetch_fefo_rows(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, f: &ReportExportFilter) -> AppResult<Vec<Vec<String>>> {
    let lim = (MAX_REPORT_ROWS + 1) as i64;
    type FefoExportRow = (DateTime<Utc>, String, String, String, String, Option<NaiveDate>, String, Decimal, Decimal, Option<String>);
    let rows: Vec<FefoExportRow> = sqlx::query_as(
        "SELECT sm.created_at, ot.code, ii.sku_code, ii.name, l.lot_code, l.expiry_date, \
                sm.movement_type::text, sm.qty_delta, sm.value_delta, sm.ref_table \
         FROM stock_movements sm JOIN outlets ot ON ot.id = sm.outlet_id AND ot.tenant_id = sm.tenant_id \
         JOIN inventory_lots l ON l.id = sm.inventory_lot_id AND l.tenant_id = sm.tenant_id \
         JOIN inventory_items ii ON ii.id = sm.inventory_item_id AND ii.tenant_id = sm.tenant_id \
         JOIN tenants t ON t.id = sm.tenant_id \
         WHERE sm.tenant_id = $1 AND ($4::uuid IS NULL OR sm.outlet_id = $4) \
           AND (sm.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         ORDER BY sm.created_at DESC LIMIT $5",
    )
    .bind(tenant_id).bind(f.date_from).bind(f.date_to).bind(f.outlet_id).bind(lim)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok(rows.into_iter().map(|r| vec![
        r.0.to_rfc3339(), r.1, r.2, r.3, r.4, r.5.map(|d| d.to_string()).unwrap_or_default(),
        r.6, r.7.normalize().to_string(), r.8.normalize().to_string(), r.9.unwrap_or_default(),
    ]).collect())
}

async fn fetch_shift_rows(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, f: &ReportExportFilter) -> AppResult<Vec<Vec<String>>> {
    let lim = (MAX_REPORT_ROWS + 1) as i64;
    type ShiftExportRow = (String, Uuid, Option<String>, String, DateTime<Utc>, Option<DateTime<Utc>>, Decimal, Option<Decimal>, Option<Decimal>, Option<Decimal>, Option<String>);
    let rows: Vec<ShiftExportRow> = sqlx::query_as(
        "SELECT ot.code, cs.cashier_user_id, cs.device_id, cs.status::text, cs.opened_at, cs.closed_at, \
                cs.opening_cash, cs.expected_cash, cs.actual_counted_cash, cs.cash_variance, cs.variance_reason \
         FROM cashier_shifts cs JOIN outlets ot ON ot.id = cs.outlet_id AND ot.tenant_id = cs.tenant_id \
         JOIN tenants t ON t.id = cs.tenant_id \
         WHERE cs.tenant_id = $1 AND ($4::uuid IS NULL OR cs.outlet_id = $4) \
           AND (cs.opened_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         ORDER BY cs.opened_at DESC LIMIT $5",
    )
    .bind(tenant_id).bind(f.date_from).bind(f.date_to).bind(f.outlet_id).bind(lim)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok(rows.into_iter().map(|r| vec![
        r.0, r.1.to_string(), r.2.unwrap_or_default(), r.3, r.4.to_rfc3339(),
        r.5.map(|dt| dt.to_rfc3339()).unwrap_or_default(), r.6.normalize().to_string(),
        r.7.map(|d| d.normalize().to_string()).unwrap_or_default(),
        r.8.map(|d| d.normalize().to_string()).unwrap_or_default(),
        r.9.map(|d| d.normalize().to_string()).unwrap_or_default(),
        r.10.unwrap_or_default(),
    ]).collect())
}

async fn fetch_pnl_rows(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, f: &ReportExportFilter) -> AppResult<Vec<Vec<String>>> {
    let pnl = compute_pnl_in_tx(tx, tenant_id, f.date_from, f.date_to, f.outlet_id).await?;
    let df = f.date_from.to_string();
    let dt = f.date_to.to_string();
    let oid = f.outlet_id.map(|id| id.to_string()).unwrap_or_default();
    let metrics = [
        ("GROSS_REVENUE_COMPLETED", pnl.gross_revenue_completed),
        ("REFUND_CONTRA_REVENUE", pnl.refund_contra_revenue),
        ("NET_REVENUE", pnl.net_revenue),
        ("DIRECT_COGS_ACTUAL", pnl.direct_cogs_actual),
        ("GROSS_PROFIT", pnl.gross_profit),
        ("BUSINESS_OPERATIONAL_EXPENSE", pnl.business_operational_expense),
        ("PAYROLL_EXPENSE", pnl.payroll_expense),
        ("WASTE_SPOILAGE_EXPENSE", pnl.waste_spoilage_expense),
        ("DP_FORFEIT_OTHER_INCOME", pnl.dp_forfeit_other_income),
        ("NET_BUSINESS_PROFIT", pnl.net_business_profit),
        ("PERSONAL_CASH_OUT_EXCLUDED", pnl.personal_cash_out),
        ("PO_DEPOSIT_LIABILITY_BALANCE", pnl.po_deposit_liability_balance),
    ];
    Ok(metrics.into_iter().map(|(k, v)| vec![k.to_owned(), v.normalize().to_string(), df.clone(), dt.clone(), oid.clone()]).collect())
}
