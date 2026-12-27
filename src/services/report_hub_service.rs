use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::report_export_service::{validate_export_format, validate_report_type};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SalesReportPointDto {
    pub metric_date: NaiveDate,
    pub orders_count: i32,
    #[schema(value_type = String)]
    pub gross_revenue: Decimal,
    #[schema(value_type = String)]
    pub net_revenue: Decimal,
    #[schema(value_type = String)]
    pub direct_cogs: Decimal,
    #[schema(value_type = String)]
    pub waste_expense: Decimal,
    #[schema(value_type = String)]
    pub gateway_fee: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SalesChannelBreakdownDto {
    pub channel: String,
    pub orders_count: i64,
    #[schema(value_type = String)]
    pub revenue: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SalesTopSkuDto {
    pub sku_name: String,
    #[schema(value_type = String)]
    pub qty_sold: Decimal,
    #[schema(value_type = String)]
    pub revenue: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SalesReportDto {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub total_orders: i64,
    #[schema(value_type = String)]
    pub gross_revenue: Decimal,
    #[schema(value_type = String)]
    pub net_revenue: Decimal,
    #[schema(value_type = String)]
    pub direct_cogs: Decimal,
    #[schema(value_type = String)]
    pub total_gateway_fee: Decimal,
    pub channels: Vec<SalesChannelBreakdownDto>,
    pub top_skus: Vec<SalesTopSkuDto>,
    pub daily_rollups: Vec<SalesReportPointDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InventoryExpiringLotDto {
    pub lot_code: String,
    pub item_name: String,
    pub outlet_code: String,
    pub expiry_date: Option<NaiveDate>,
    #[schema(value_type = String)]
    pub qty_remaining: Decimal,
    #[schema(value_type = String)]
    pub remaining_value: Decimal,
    pub status_tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InventoryReportDto {
    pub active_lots_count: i64,
    #[schema(value_type = String)]
    pub total_stock_value: Decimal,
    pub expiring_soon_count: i64,
    pub expired_pending_count: i64,
    #[schema(value_type = String)]
    pub waste_writeoff_total: Decimal,
    pub lots_attention: Vec<InventoryExpiringLotDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HrReportRowDto {
    pub employee_code: String,
    pub full_name: String,
    pub outlet_label: String,
    pub present_days: i64,
    pub late_days: i64,
    pub overtime_minutes: i64,
    pub missing_clockouts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct HrReportDto {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub active_employees: i64,
    pub total_attendance_logs: i64,
    pub total_overtime_minutes: i64,
    #[schema(value_type = String)]
    pub active_cash_advances: Decimal,
    #[schema(value_type = String)]
    pub latest_payroll_net: Option<Decimal>,
    pub payroll_included: bool,
    pub rows: Vec<HrReportRowDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReportScheduleDto {
    pub id: Uuid,
    pub report_type: String,
    pub export_format: String,
    pub cadence: String,
    pub channel: String,
    pub recipient_target: String,
    pub filter_params: Value,
    pub last_run_at: Option<DateTime<Utc>>,
    pub next_run_at: Option<DateTime<Utc>>,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateReportScheduleRequest {
    pub report_type: String,
    pub export_format: String,
    pub cadence: String,
    pub channel: String,
    pub recipient_target: String,
    pub filter_params: Option<Value>,
}

/// Idempotently refreshes `daily_metric_rollups` directly from live transactional tables.
pub async fn refresh_daily_metric_rollups_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
) -> AppResult<u64> {
    let tz: String = sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(timezone, ''), 'Asia/Jakarta') FROM tenants WHERE id = $1",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut days: u64 = 0;
    let mut cur = date_from;
    while cur <= date_to {
        // Compute tenant-wide rollup (outlet_id = NULL) from real orders, cash ledger & waste
        let (orders_cnt, gross_rev, net_rev, direct_cogs, gw_fee): (i64, Decimal, Decimal, Decimal, Decimal) = sqlx::query_as(
            "SELECT COUNT(*) FILTER (WHERE status IN ('COMPLETED','REFUNDED')), \
                    COALESCE(SUM(total_amount) FILTER (WHERE status IN ('COMPLETED','REFUNDED')), 0), \
                    COALESCE(SUM(total_amount) FILTER (WHERE status = 'COMPLETED'), 0), \
                    COALESCE((SELECT SUM(oi.unit_direct_cogs_snapshot * oi.qty) FROM order_items oi \
                              JOIN orders o2 ON o2.id = oi.order_id \
                              WHERE o2.tenant_id = $1 AND o2.status IN ('COMPLETED','REFUNDED') \
                                AND (o2.created_at AT TIME ZONE $3)::date = $2), 0), \
                    COALESCE((SELECT SUM(op.gateway_fee_amount) FROM order_payments op \
                              WHERE op.tenant_id = $1 AND op.verification_status IN ('AUTO_VERIFIED','VERIFIED') \
                                AND (op.paid_at AT TIME ZONE $3)::date = $2), 0) \
             FROM orders WHERE tenant_id = $1 AND (created_at AT TIME ZONE $3)::date = $2",
        )
        .bind(tenant_id).bind(cur).bind(&tz).fetch_one(&mut **tx).await.map_err(map_db_err)?;

        let waste_exp: Decimal = sqlx::query_scalar(
            "SELECT COALESCE(SUM(value_written_off), 0) FROM lot_write_offs \
             WHERE tenant_id = $1 AND (created_at AT TIME ZONE $3)::date = $2",
        )
        .bind(tenant_id).bind(cur).bind(&tz).fetch_one(&mut **tx).await.map_err(map_db_err)?;

        let bus_exp: Decimal = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount), 0) FROM cash_ledger_entries \
             WHERE tenant_id = $1 AND allocation = 'BISNIS' AND direction = 'OUT' \
               AND entry_kind = 'OPERATIONAL_EXPENSE' AND (occurred_at AT TIME ZONE $3)::date = $2",
        )
        .bind(tenant_id).bind(cur).bind(&tz).fetch_one(&mut **tx).await.map_err(map_db_err)?;

        let pay_exp: Decimal = sqlx::query_scalar(
            "SELECT COALESCE(SUM(total_gross), 0) FROM payroll_runs \
             WHERE tenant_id = $1 AND status = 'PAID' AND approved_at IS NOT NULL \
               AND (approved_at AT TIME ZONE $3)::date = $2",
        )
        .bind(tenant_id).bind(cur).bind(&tz).fetch_one(&mut **tx).await.map_err(map_db_err)?;

        sqlx::query(
            "INSERT INTO daily_metric_rollups \
                (id, tenant_id, outlet_id, metric_date, orders_count, gross_revenue, net_revenue, \
                 direct_cogs, waste_expense, business_expense, gateway_fee, payroll_expense) \
             VALUES ($1,$2,NULL,$3,$4,$5,$6,$7,$8,$9,$10,$11) \
             ON CONFLICT (tenant_id, outlet_id, metric_date) DO UPDATE SET \
                orders_count = EXCLUDED.orders_count, gross_revenue = EXCLUDED.gross_revenue, \
                net_revenue = EXCLUDED.net_revenue, direct_cogs = EXCLUDED.direct_cogs, \
                waste_expense = EXCLUDED.waste_expense, business_expense = EXCLUDED.business_expense, \
                gateway_fee = EXCLUDED.gateway_fee, payroll_expense = EXCLUDED.payroll_expense, \
                updated_at = NOW()",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(cur).bind(orders_cnt as i32)
        .bind(gross_rev).bind(net_rev).bind(direct_cogs).bind(waste_exp)
        .bind(bus_exp).bind(gw_fee).bind(pay_exp)
        .execute(&mut **tx).await.map_err(map_db_err)?;

        days += 1;
        cur = cur.succ_opt().unwrap_or(cur);
        if days > 366 { break; }
    }
    Ok(days)
}

pub async fn get_sales_report_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
    outlet_id: Option<Uuid>,
) -> AppResult<SalesReportDto> {
    let ch_rows: Vec<(String, i64, Decimal)> = sqlx::query_as(
        "SELECT o.channel::text, COUNT(*), COALESCE(SUM(o.total_amount), 0) \
         FROM orders o JOIN tenants t ON t.id = o.tenant_id \
         WHERE o.tenant_id = $1 AND o.status IN ('COMPLETED','REFUNDED') \
           AND ($4::uuid IS NULL OR o.outlet_id = $4) \
           AND (o.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         GROUP BY o.channel ORDER BY SUM(o.total_amount) DESC",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let sku_rows: Vec<(String, Decimal, Decimal)> = sqlx::query_as(
        "SELECT oi.name_snapshot, COALESCE(SUM(oi.qty), 0), COALESCE(SUM(oi.line_total), 0) \
         FROM order_items oi JOIN orders o ON o.id = oi.order_id JOIN tenants t ON t.id = o.tenant_id \
         WHERE o.tenant_id = $1 AND o.status = 'COMPLETED' \
           AND ($4::uuid IS NULL OR o.outlet_id = $4) \
           AND (o.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         GROUP BY oi.name_snapshot ORDER BY SUM(oi.line_total) DESC LIMIT 15",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let roll_rows: Vec<(NaiveDate, i32, Decimal, Decimal, Decimal, Decimal, Decimal)> = sqlx::query_as(
        "SELECT metric_date, orders_count, gross_revenue, net_revenue, direct_cogs, waste_expense, gateway_fee \
         FROM daily_metric_rollups \
         WHERE tenant_id = $1 AND outlet_id IS NULL AND metric_date BETWEEN $2 AND $3 \
         ORDER BY metric_date ASC",
    )
    .bind(tenant_id).bind(date_from).bind(date_to)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let total_orders: i64 = ch_rows.iter().map(|r| r.1).sum();
    let gross_revenue: Decimal = ch_rows.iter().map(|r| r.2).sum();
    let net_revenue: Decimal = roll_rows.iter().map(|r| r.3).sum();
    let direct_cogs: Decimal = roll_rows.iter().map(|r| r.4).sum();
    let total_gateway_fee: Decimal = roll_rows.iter().map(|r| r.6).sum();

    Ok(SalesReportDto {
        date_from,
        date_to,
        total_orders,
        gross_revenue,
        net_revenue,
        direct_cogs,
        total_gateway_fee,
        channels: ch_rows.into_iter().map(|(channel, orders_count, revenue)| SalesChannelBreakdownDto { channel, orders_count, revenue }).collect(),
        top_skus: sku_rows.into_iter().map(|(sku_name, qty_sold, revenue)| SalesTopSkuDto { sku_name, qty_sold, revenue }).collect(),
        daily_rollups: roll_rows.into_iter().map(|r| SalesReportPointDto {
            metric_date: r.0, orders_count: r.1, gross_revenue: r.2, net_revenue: r.3,
            direct_cogs: r.4, waste_expense: r.5, gateway_fee: r.6,
        }).collect(),
    })
}

pub async fn get_inventory_report_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<InventoryReportDto> {
    let (active_cnt, total_val, exp_soon, expired_cnt): (i64, Decimal, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(l.remaining_value), 0), \
                COUNT(*) FILTER (WHERE l.expiry_date IS NOT NULL AND l.expiry_date >= CURRENT_DATE AND l.expiry_date <= CURRENT_DATE + 7), \
                COUNT(*) FILTER (WHERE l.expiry_date IS NOT NULL AND l.expiry_date < CURRENT_DATE) \
         FROM inventory_lots l \
         WHERE l.tenant_id = $1 AND l.deleted_at IS NULL AND l.qty_remaining > 0 \
           AND ($2::uuid IS NULL OR l.outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let waste_total: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(value_written_off), 0) FROM lot_write_offs \
         WHERE tenant_id = $1 AND ($2::uuid IS NULL OR outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    type LotAttRow = (String, String, String, Option<NaiveDate>, Decimal, Decimal, String);
    let lots: Vec<LotAttRow> = sqlx::query_as(
        "SELECT l.lot_code, ii.name, o.code, l.expiry_date, l.qty_remaining, l.remaining_value, \
                CASE WHEN l.expiry_date IS NOT NULL AND l.expiry_date < CURRENT_DATE THEN 'EXPIRED' \
                     WHEN l.expiry_date IS NOT NULL AND l.expiry_date <= CURRENT_DATE + 7 THEN 'EXPIRING_SOON' \
                     ELSE 'HEALTHY' END \
         FROM inventory_lots l \
         JOIN inventory_items ii ON ii.id = l.inventory_item_id AND ii.tenant_id = l.tenant_id \
         JOIN outlets o ON o.id = l.outlet_id AND o.tenant_id = l.tenant_id \
         WHERE l.tenant_id = $1 AND l.deleted_at IS NULL AND l.qty_remaining > 0 \
           AND ($2::uuid IS NULL OR l.outlet_id = $2) \
         ORDER BY l.expiry_date ASC NULLS LAST LIMIT 50",
    )
    .bind(tenant_id).bind(outlet_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok(InventoryReportDto {
        active_lots_count: active_cnt,
        total_stock_value: total_val,
        expiring_soon_count: exp_soon,
        expired_pending_count: expired_cnt,
        waste_writeoff_total: waste_total,
        lots_attention: lots.into_iter().map(|r| InventoryExpiringLotDto {
            lot_code: r.0, item_name: r.1, outlet_code: r.2, expiry_date: r.3,
            qty_remaining: r.4, remaining_value: r.5, status_tag: r.6,
        }).collect(),
    })
}

pub async fn get_hr_report_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
    outlet_id: Option<Uuid>,
    include_payroll: bool,
) -> AppResult<HrReportDto> {
    let active_employees: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM employees WHERE tenant_id = $1 AND deleted_at IS NULL AND employment_status = 'ACTIVE' \
           AND ($2::uuid IS NULL OR home_outlet_id = $2)",
    )
    .bind(tenant_id).bind(outlet_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    type HrSummaryRow = (String, String, Option<String>, i64, i64, i64, i64);
    let rows_raw: Vec<HrSummaryRow> = sqlx::query_as(
        "SELECT e.employee_code, e.full_name, o.code, \
                COUNT(al.id) FILTER (WHERE al.clock_in_at IS NOT NULL), \
                COUNT(al.id) FILTER (WHERE al.late_minutes > 0), \
                COALESCE((SELECT ROUND(SUM(ot.hours) * 60)::bigint FROM overtime_requests ot \
                          WHERE ot.tenant_id = e.tenant_id AND ot.employee_id = e.id \
                            AND ot.status = 'APPROVED' AND ot.work_date BETWEEN $2 AND $3), 0), \
                COUNT(al.id) FILTER (WHERE al.missing_clockout = TRUE) \
         FROM employees e \
         LEFT JOIN outlets o ON o.id = e.cost_center_outlet_id AND o.tenant_id = e.tenant_id \
         LEFT JOIN attendance_logs al ON al.employee_id = e.id AND al.tenant_id = e.tenant_id \
           AND al.shift_work_date BETWEEN $2 AND $3 \
         WHERE e.tenant_id = $1 AND e.deleted_at IS NULL AND ($4::uuid IS NULL OR e.home_outlet_id = $4) \
         GROUP BY e.id, e.tenant_id, e.employee_code, e.full_name, o.code ORDER BY e.employee_code ASC LIMIT 100",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let active_cash_advances: Decimal = if include_payroll {
        sqlx::query_scalar(
            "SELECT COALESCE(SUM(remaining_balance), 0) FROM employee_cash_advances WHERE tenant_id = $1 AND status = 'DISBURSED'",
        ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?
    } else {
        Decimal::ZERO
    };
    let latest_payroll_net: Option<Decimal> = if include_payroll {
        sqlx::query_scalar(
            "SELECT total_net_pay FROM payroll_runs WHERE tenant_id = $1 ORDER BY period_year DESC, period_month DESC, created_at DESC LIMIT 1",
        ).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?
    } else {
        None
    };

    let total_attendance_logs: i64 = rows_raw.iter().map(|r| r.3).sum();
    let total_overtime_minutes: i64 = rows_raw.iter().map(|r| r.5).sum();

    Ok(HrReportDto {
        date_from,
        date_to,
        active_employees,
        total_attendance_logs,
        total_overtime_minutes,
        active_cash_advances,
        latest_payroll_net,
        payroll_included: include_payroll,
        rows: rows_raw.into_iter().map(|r| HrReportRowDto {
            employee_code: r.0, full_name: r.1, outlet_label: r.2.unwrap_or_else(|| "Alokasi HQ".to_owned()),
            present_days: r.3, late_days: r.4, overtime_minutes: r.5, missing_clockouts: r.6,
        }).collect(),
    })
}

pub async fn list_report_schedules_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<ReportScheduleDto>> {
    type ScheduleDbRow = (Uuid, String, String, String, String, String, Value, Option<DateTime<Utc>>, Option<DateTime<Utc>>, bool, DateTime<Utc>);
    let rows: Vec<ScheduleDbRow> = sqlx::query_as(
        "SELECT id, report_type, export_format::text, cadence::text, channel::text, recipient_target, \
                filter_params_json, last_run_at, next_run_at, is_active, created_at \
         FROM report_schedules WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT 50",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok(rows.into_iter().map(|r| ReportScheduleDto {
        id: r.0, report_type: r.1, export_format: r.2, cadence: r.3, channel: r.4,
        recipient_target: r.5, filter_params: r.6, last_run_at: r.7, next_run_at: r.8,
        is_active: r.9, created_at: r.10,
    }).collect())
}

pub async fn create_report_schedule_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreateReportScheduleRequest,
) -> AppResult<Uuid> {
    let rt = validate_report_type(&req.report_type)?;
    let fmt = validate_export_format(&req.export_format)?;
    let cadence = match req.cadence.trim().to_ascii_uppercase().as_str() {
        "DAILY" => "DAILY",
        "WEEKLY" => "WEEKLY",
        "MONTHLY" => "MONTHLY",
        _ => return Err(AppError::validation("cadence", "Frekuensi harus DAILY, WEEKLY, atau MONTHLY")),
    };
    let channel = match req.channel.trim().to_ascii_uppercase().as_str() {
        "EMAIL" => "EMAIL",
        "WHATSAPP" => "WHATSAPP",
        _ => return Err(AppError::validation("channel", "Kanal harus EMAIL atau WHATSAPP")),
    };
    let target = req.recipient_target.trim();
    if target.len() < 4 || target.len() > 250 {
        return Err(AppError::validation("recipient_target", "Tujuan email/WhatsApp tidak valid"));
    }
    let id = Uuid::now_v7();
    let filter = req.filter_params.clone().unwrap_or_else(|| serde_json::json!({}));
    let next_run = match cadence {
        "DAILY" => Utc::now() + chrono::Duration::days(1),
        "MONTHLY" => Utc::now() + chrono::Duration::days(30),
        _ => Utc::now() + chrono::Duration::days(7),
    };
    sqlx::query(
        "INSERT INTO report_schedules \
            (id, tenant_id, created_by_user_id, report_type, export_format, cadence, channel, \
             recipient_target, filter_params_json, next_run_at, is_active) \
         VALUES ($1,$2,$3,$4,$5::export_file_format,$6::report_schedule_cadence,$7::report_schedule_channel,$8,$9,$10,TRUE)",
    )
    .bind(id).bind(tenant_id).bind(actor_user_id).bind(rt).bind(fmt)
    .bind(cadence).bind(channel).bind(target).bind(filter).bind(next_run)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    Ok(id)
}
