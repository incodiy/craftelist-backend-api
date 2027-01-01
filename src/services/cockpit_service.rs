use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::alerts_service::InventoryAlertItemDto;
use crate::services::cockpit_analytics_service::{
    fetch_cash_out_breakdown_in_tx, fetch_channel_and_payment_mix_in_tx,
    fetch_lot_health_and_ops_in_tx, fetch_po_pipeline_in_tx, fetch_revenue_series_in_tx,
    resolve_cockpit_period, CashOutSegmentDto, ChannelMixItemDto, CockpitPeriodDto,
    LastCompletedOrderHintDto, LotHealthSegmentDto, NextPayableDueDto, PaymentMethodMixItemDto,
    PoPipelineStageDto, ProductionSummaryDto, RevenueSeriesPointDto,
};
use crate::services::cockpit_enterprise_service::{
    fetch_cashflow_forecast_30d_in_tx, fetch_enterprise_pulse_in_tx, month_start_of,
    CashflowForecast30dDto, CockpitEntitlementFlags, EnterprisePulseDto,
};
use crate::services::finance_service::{compute_pnl_filtered_in_tx, ProfitAndLossDto};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutletCockpitSummaryDto {
    pub outlet_id: Uuid,
    pub outlet_code: String,
    pub outlet_name: String,
    pub is_open: bool,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub today_revenue: Decimal,
    pub today_orders_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub period_revenue: Decimal,
    pub period_orders_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub po_receivables: Decimal,
    pub active_shifts_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TopSkuProfitDto {
    pub product_variant_id: Uuid,
    pub sku_code: String,
    pub product_name: String,
    pub variant_name: String,
    pub image_url: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub qty_sold: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub gross_revenue: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub allocated_discount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_revenue: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub direct_cogs: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub gross_profit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub margin_pct: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CockpitAlertsSummaryDto {
    pub total: i64,
    pub critical: i64,
    pub warn: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OwnerCockpitDto {
    pub as_of_date: NaiveDate,
    pub timezone: String,
    pub period: CockpitPeriodDto,
    pub active_channel: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub today_revenue: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub today_cash_in: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub po_receivables: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub po_deposit_liability: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub business_cash_out_month: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub personal_cash_out: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub period_personal_cash_out: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub supplier_payables_due: Decimal,
    pub active_alerts_count: i64,
    pub alerts_summary: CockpitAlertsSummaryDto,
    pub period_pnl: ProfitAndLossDto,
    pub previous_pnl: ProfitAndLossDto,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub period_cash_in: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub previous_cash_in: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub period_business_cash_out: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub previous_business_cash_out: Decimal,
    pub daily_series: Vec<RevenueSeriesPointDto>,
    pub previous_series: Vec<RevenueSeriesPointDto>,
    pub cash_out_breakdown: Vec<CashOutSegmentDto>,
    pub channel_mix: Vec<ChannelMixItemDto>,
    pub payment_method_mix: Vec<PaymentMethodMixItemDto>,
    pub po_pipeline: Vec<PoPipelineStageDto>,
    pub lot_health: Vec<LotHealthSegmentDto>,
    pub next_payable_due: Option<NextPayableDueDto>,
    pub production_summary: ProductionSummaryDto,
    pub cashflow_forecast_30d: CashflowForecast30dDto,
    pub enterprise_pulse: EnterprisePulseDto,
    pub last_completed_order_hint: Option<LastCompletedOrderHintDto>,
    pub outlets: Vec<OutletCockpitSummaryDto>,
    pub top_skus: Vec<TopSkuProfitDto>,
    pub urgent_alerts: Vec<InventoryAlertItemDto>,
}

pub struct CockpitParams<'a> {
    pub outlet_id: Option<Uuid>,
    pub preset: Option<&'a str>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub channel: Option<&'a str>,
    pub flags: CockpitEntitlementFlags,
    pub alerts_real_counts: Option<(i64, i64, i64)>,
}

async fn fetch_cash_totals_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    from: NaiveDate,
    to: NaiveDate,
    outlet_id: Option<Uuid>,
    channel: Option<&str>,
) -> AppResult<(Decimal, Decimal, Decimal)> {
    let (cash_in,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(op.amount), 0) \
         FROM order_payments op \
         JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id \
         JOIN tenants t ON t.id=op.tenant_id \
         WHERE op.tenant_id=$1 \
           AND op.payment_kind IN ('FULL'::order_payment_kind,'DEPOSIT_DP'::order_payment_kind,'BALANCE_SETTLEMENT'::order_payment_kind) \
           AND op.verification_status IN ('AUTO_VERIFIED'::payment_verification_status,'VERIFIED'::payment_verification_status) \
           AND ($4::uuid IS NULL OR o.outlet_id=$4) \
           AND ($5::text IS NULL OR o.channel::text=$5) \
           AND (op.paid_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id).bind(from).bind(to).bind(outlet_id).bind(channel)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (biz_out, personal_out): (Decimal, Decimal) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN c.allocation='BISNIS'::expense_allocation AND c.direction='OUT'::cash_direction THEN c.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN c.allocation='PRIBADI'::expense_allocation AND c.direction='OUT'::cash_direction THEN c.amount ELSE 0 END), 0) \
         FROM cash_ledger_entries c JOIN tenants t ON t.id = c.tenant_id \
         WHERE c.tenant_id=$1 AND ($4::uuid IS NULL OR c.outlet_id=$4) \
           AND (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id).bind(from).bind(to).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    Ok((
        round_scale4(cash_in),
        round_scale4(biz_out),
        round_scale4(personal_out),
    ))
}

/// Computes multi-outlet executive KPIs & cross-filtered analytics for `OWNER` (`PRD-F-21`, `ADR-016`).
pub async fn compute_owner_cockpit_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    params: CockpitParams<'_>,
    alerts: Vec<InventoryAlertItemDto>,
) -> AppResult<OwnerCockpitDto> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let (timezone,): (String,) = sqlx::query_as(
        "SELECT COALESCE(NULLIF(timezone,''),'Asia/Jakarta') FROM tenants WHERE id = $1",
    )
    .bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    let month_start = month_start_of(today);
    let period = resolve_cockpit_period(today, params.preset, params.date_from, params.date_to)?;
    let oid = params.outlet_id;
    let ch = params.channel;

    // Today headline snapshot
    let (today_gross,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(o.total_amount), 0) FROM orders o JOIN tenants t ON t.id=o.tenant_id \
         WHERE o.tenant_id=$1 AND o.status IN ('COMPLETED'::order_status,'REFUNDED'::order_status) \
           AND o.completed_at IS NOT NULL AND ($3::uuid IS NULL OR o.outlet_id=$3) \
           AND (o.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date = $2",
    )
    .bind(tenant_id).bind(today).bind(oid).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    let (today_refunds,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(op.amount), 0) FROM order_payments op \
         JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id JOIN tenants t ON t.id=op.tenant_id \
         WHERE op.tenant_id=$1 AND op.payment_kind='REFUND'::order_payment_kind \
           AND ($3::uuid IS NULL OR o.outlet_id=$3) \
           AND (op.paid_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date = $2",
    )
    .bind(tenant_id).bind(today).bind(oid).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    let (today_cash_in, _, _) = fetch_cash_totals_in_tx(tx, tenant_id, today, today, oid, None).await?;
    let (_, biz_out_month, personal_out_month) =
        fetch_cash_totals_in_tx(tx, tenant_id, month_start, today, oid, None).await?;

    // Period & previous-period metrics (reuses compute_pnl_filtered_in_tx for exact parity & channel filter)
    let period_pnl =
        compute_pnl_filtered_in_tx(tx, tenant_id, period.date_from, period.date_to, oid, ch).await?;
    let previous_pnl =
        compute_pnl_filtered_in_tx(tx, tenant_id, period.prev_date_from, period.prev_date_to, oid, ch).await?;
    let mtd_pnl = if period.date_from == month_start && period.date_to == today && ch.is_none() {
        period_pnl.clone()
    } else {
        compute_pnl_filtered_in_tx(tx, tenant_id, month_start, today, oid, None).await?
    };
    let (period_cash_in, period_biz_out, period_personal_out) =
        fetch_cash_totals_in_tx(tx, tenant_id, period.date_from, period.date_to, oid, ch).await?;
    let (prev_cash_in, prev_biz_out, _) =
        fetch_cash_totals_in_tx(tx, tenant_id, period.prev_date_from, period.prev_date_to, oid, ch).await?;

    let (po_receivables, po_deposit_liability): (Decimal, Decimal) = sqlx::query_as(
        "SELECT COALESCE(SUM(GREATEST(o.total_amount - o.paid_amount, 0)), 0), \
                COALESCE(SUM(o.deposit_liability_amount), 0) \
         FROM orders o WHERE o.tenant_id=$1 AND o.order_type='PRE_ORDER'::order_type \
           AND o.status IN ('CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status) \
           AND ($2::uuid IS NULL OR o.outlet_id=$2)",
    )
    .bind(tenant_id).bind(oid).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    let (payables_due,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(GREATEST(total_amount - paid_amount, 0)), 0) FROM purchase_orders \
         WHERE tenant_id=$1 AND deleted_at IS NULL AND status='RECEIVED'::purchase_order_status \
           AND payment_status IN ('TEMPO'::purchase_payment_status,'PARTIAL'::purchase_payment_status) \
           AND ($2::uuid IS NULL OR outlet_id=$2)",
    )
    .bind(tenant_id).bind(oid).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    // Grouped CTEs replace 6 correlated subqueries/outlet and subtract REFUND payments for exact parity.
    type OutletRow = (Uuid, String, String, bool, Decimal, i64, Decimal, i64, Decimal, i64);
    let outlet_rows: Vec<OutletRow> = sqlx::query_as(
        "WITH tz AS (SELECT COALESCE(NULLIF(timezone,''),'Asia/Jakarta') AS name FROM tenants WHERE id=$1), \
         ord_t AS ( \
           SELECT o.outlet_id, COALESCE(SUM(o.total_amount), 0) AS rev, COUNT(*) AS cnt \
           FROM orders o CROSS JOIN tz WHERE o.tenant_id=$1 AND o.status IN ('COMPLETED'::order_status,'REFUNDED'::order_status) \
             AND o.completed_at IS NOT NULL AND (o.completed_at AT TIME ZONE tz.name)::date = $2 GROUP BY o.outlet_id \
         ), \
         ref_t AS ( \
           SELECT o.outlet_id, COALESCE(SUM(op.amount), 0) AS amt FROM order_payments op \
           JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id CROSS JOIN tz \
           WHERE op.tenant_id=$1 AND op.payment_kind='REFUND'::order_payment_kind \
             AND (op.paid_at AT TIME ZONE tz.name)::date = $2 GROUP BY o.outlet_id \
         ), \
         ord_p AS ( \
           SELECT o.outlet_id, COALESCE(SUM(o.total_amount), 0) AS rev, COUNT(*) AS cnt \
           FROM orders o CROSS JOIN tz WHERE o.tenant_id=$1 AND o.status IN ('COMPLETED'::order_status,'REFUNDED'::order_status) \
             AND o.completed_at IS NOT NULL AND ($5::text IS NULL OR o.channel::text=$5) \
             AND (o.completed_at AT TIME ZONE tz.name)::date BETWEEN $3 AND $4 GROUP BY o.outlet_id \
         ), \
         ref_p AS ( \
           SELECT o.outlet_id, COALESCE(SUM(op.amount), 0) AS amt FROM order_payments op \
           JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id CROSS JOIN tz \
           WHERE op.tenant_id=$1 AND op.payment_kind='REFUND'::order_payment_kind \
             AND ($5::text IS NULL OR o.channel::text=$5) \
             AND (op.paid_at AT TIME ZONE tz.name)::date BETWEEN $3 AND $4 GROUP BY o.outlet_id \
         ), \
         po_rec AS ( \
           SELECT outlet_id, COALESCE(SUM(GREATEST(total_amount - paid_amount, 0)), 0) AS amt \
           FROM orders WHERE tenant_id=$1 AND order_type='PRE_ORDER'::order_type \
             AND status IN ('CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status) \
           GROUP BY outlet_id \
         ), \
         sh AS ( \
           SELECT outlet_id, COUNT(*) AS cnt FROM cashier_shifts \
           WHERE tenant_id=$1 AND status='OPEN'::cashier_shift_status GROUP BY outlet_id \
         ) \
         SELECT outl.id, outl.code, outl.name, outl.is_open, \
                COALESCE(ord_t.rev, 0) - COALESCE(ref_t.amt, 0), COALESCE(ord_t.cnt, 0), \
                COALESCE(ord_p.rev, 0) - COALESCE(ref_p.amt, 0), COALESCE(ord_p.cnt, 0), \
                COALESCE(po_rec.amt, 0), COALESCE(sh.cnt, 0) \
         FROM outlets outl \
         LEFT JOIN ord_t ON ord_t.outlet_id=outl.id LEFT JOIN ref_t ON ref_t.outlet_id=outl.id \
         LEFT JOIN ord_p ON ord_p.outlet_id=outl.id LEFT JOIN ref_p ON ref_p.outlet_id=outl.id \
         LEFT JOIN po_rec ON po_rec.outlet_id=outl.id LEFT JOIN sh ON sh.outlet_id=outl.id \
         WHERE outl.tenant_id=$1 AND outl.deleted_at IS NULL ORDER BY outl.created_at ASC",
    )
    .bind(tenant_id).bind(today).bind(period.date_from).bind(period.date_to).bind(ch)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    // Top 10 SKUs with explicit tenant JOINs, proportional invoice discount, & proportional refund deduction
    type TopSkuRow = (Uuid, String, String, String, Option<String>, Decimal, Decimal, Decimal, Decimal);
    let top_sku_rows: Vec<TopSkuRow> = sqlx::query_as(
        "WITH tz AS (SELECT COALESCE(NULLIF(timezone,''),'Asia/Jakarta') AS name FROM tenants WHERE id=$1), \
         ref_ord AS ( \
           SELECT op.order_id, COALESCE(SUM(op.amount), 0) AS refund_amt FROM order_payments op CROSS JOIN tz \
           WHERE op.tenant_id=$1 AND op.payment_kind='REFUND'::order_payment_kind \
             AND (op.paid_at AT TIME ZONE tz.name)::date BETWEEN $2 AND $3 GROUP BY op.order_id \
         ), \
         lines AS ( \
           SELECT oi.product_variant_id, oi.sku_snapshot, p.name AS product_name, oi.name_snapshot, \
                  COALESCE(pma.public_url, pma_item.public_url) AS image_url, \
                  oi.qty, oi.line_total, (oi.qty * oi.unit_direct_cogs_snapshot) AS line_cogs, \
                  o.discount_amount, COALESCE(ro.refund_amt, 0) AS refund_amt, \
                  COALESCE(SUM(oi.line_total) OVER (PARTITION BY o.id), 0) AS ord_lines_sum \
           FROM order_items oi \
           JOIN orders o ON o.id=oi.order_id AND o.tenant_id=oi.tenant_id \
           LEFT JOIN ref_ord ro ON ro.order_id=o.id \
           JOIN product_variants pv ON pv.id=oi.product_variant_id AND pv.tenant_id=oi.tenant_id \
           JOIN products p ON p.id=pv.product_id AND p.tenant_id=pv.tenant_id \
           LEFT JOIN public_media_assets pma ON pma.id=p.image_asset_id AND pma.tenant_id=p.tenant_id \
           LEFT JOIN inventory_items ii ON ii.id=pv.linked_inventory_item_id AND ii.tenant_id=pv.tenant_id \
           LEFT JOIN public_media_assets pma_item ON pma_item.id=ii.image_asset_id AND pma_item.tenant_id=ii.tenant_id \
           CROSS JOIN tz \
           WHERE oi.tenant_id=$1 AND o.status IN ('COMPLETED'::order_status,'REFUNDED'::order_status) AND o.completed_at IS NOT NULL \
             AND ($4::uuid IS NULL OR o.outlet_id=$4) AND ($5::text IS NULL OR o.channel::text=$5) \
             AND (o.completed_at AT TIME ZONE tz.name)::date BETWEEN $2 AND $3 \
         ) \
         SELECT product_variant_id, sku_snapshot, product_name, name_snapshot, image_url, \
                COALESCE(SUM(qty), 0), COALESCE(SUM(line_total), 0), \
                COALESCE(SUM(CASE WHEN ord_lines_sum > 0 THEN (discount_amount + refund_amt) * (line_total / ord_lines_sum) ELSE 0 END), 0), \
                COALESCE(SUM(line_cogs), 0) \
         FROM lines \
         GROUP BY product_variant_id, sku_snapshot, product_name, name_snapshot, image_url \
         ORDER BY (COALESCE(SUM(line_total), 0) \
                   - COALESCE(SUM(CASE WHEN ord_lines_sum > 0 THEN (discount_amount + refund_amt) * (line_total / ord_lines_sum) ELSE 0 END), 0) \
                   - COALESCE(SUM(line_cogs), 0)) DESC \
         LIMIT 10",
    )
    .bind(tenant_id).bind(period.date_from).bind(period.date_to).bind(oid).bind(ch)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let prev_period = CockpitPeriodDto {
        preset: period.preset.clone(),
        date_from: period.prev_date_from,
        date_to: period.prev_date_to,
        prev_date_from: period.prev_date_from,
        prev_date_to: period.prev_date_to,
        granularity: period.granularity.clone(),
        days_count: period.days_count,
    };
    let daily_series = fetch_revenue_series_in_tx(tx, tenant_id, &period, oid, ch).await?;
    let previous_series = fetch_revenue_series_in_tx(tx, tenant_id, &prev_period, oid, ch).await?;
    let cash_out_breakdown =
        fetch_cash_out_breakdown_in_tx(tx, tenant_id, period.date_from, period.date_to, oid).await?;
    let (channel_mix, payment_method_mix) =
        fetch_channel_and_payment_mix_in_tx(tx, tenant_id, period.date_from, period.date_to, oid)
            .await?;
    let po_pipeline = fetch_po_pipeline_in_tx(tx, tenant_id, today, oid).await?;
    let (lot_health, next_payable_due, production_summary, last_completed_order_hint) =
        fetch_lot_health_and_ops_in_tx(tx, tenant_id, &period, today, oid).await?;

    let (active_alerts_count, critical_cnt, warn_cnt) = match params.alerts_real_counts {
        Some((tot, crit, warn)) => (tot, crit, warn),
        None => {
            let c = alerts.iter().filter(|a| a.severity == "CRITICAL").count() as i64;
            let w = alerts.iter().filter(|a| a.severity != "CRITICAL").count() as i64;
            (alerts.len() as i64, c, w)
        }
    };
    let margin_eroded_cnt = alerts.iter().filter(|a| a.category == "MARGIN_EROSION").count() as i64;
    let (enterprise_pulse, monthly_fixed_burn) = fetch_enterprise_pulse_in_tx(
        tx, tenant_id, oid, params.flags, margin_eroded_cnt, mtd_pnl.gross_profit,
    ).await?;
    let cashflow_forecast_30d = fetch_cashflow_forecast_30d_in_tx(
        tx, tenant_id, today, oid, enterprise_pulse.fixed_cost_bep.recurring_available, monthly_fixed_burn,
    ).await?;

    Ok(OwnerCockpitDto {
        as_of_date: today,
        timezone,
        period,
        active_channel: ch.map(str::to_owned),
        today_revenue: round_scale4(today_gross - today_refunds),
        today_cash_in,
        po_receivables: round_scale4(po_receivables),
        po_deposit_liability: round_scale4(po_deposit_liability),
        business_cash_out_month: biz_out_month,
        personal_cash_out: personal_out_month,
        period_personal_cash_out: period_personal_out,
        supplier_payables_due: round_scale4(payables_due),
        active_alerts_count,
        alerts_summary: CockpitAlertsSummaryDto {
            total: active_alerts_count,
            critical: critical_cnt,
            warn: warn_cnt,
        },
        period_pnl,
        previous_pnl,
        period_cash_in,
        previous_cash_in: prev_cash_in,
        period_business_cash_out: period_biz_out,
        previous_business_cash_out: prev_biz_out,
        daily_series,
        previous_series,
        cash_out_breakdown,
        channel_mix,
        payment_method_mix,
        po_pipeline,
        lot_health,
        next_payable_due,
        production_summary,
        cashflow_forecast_30d,
        enterprise_pulse,
        last_completed_order_hint,
        outlets: outlet_rows
            .into_iter()
            .map(|r| OutletCockpitSummaryDto {
                outlet_id: r.0,
                outlet_code: r.1,
                outlet_name: r.2,
                is_open: r.3,
                today_revenue: round_scale4(r.4),
                today_orders_count: r.5,
                period_revenue: round_scale4(r.6),
                period_orders_count: r.7,
                po_receivables: round_scale4(r.8),
                active_shifts_count: r.9,
            })
            .collect(),
        top_skus: top_sku_rows
            .into_iter()
            .map(|r| {
                let gross = round_scale4(r.6);
                let disc = round_scale4(r.7);
                let net = round_scale4((gross - disc).max(Decimal::ZERO));
                let cogs = round_scale4(r.8);
                let gp = round_scale4(net - cogs);
                let margin = if net > Decimal::ZERO {
                    ((gp / net) * Decimal::from(100)).round_dp(2)
                } else {
                    Decimal::ZERO
                };
                TopSkuProfitDto {
                    product_variant_id: r.0,
                    sku_code: r.1,
                    product_name: r.2,
                    variant_name: r.3,
                    image_url: r.4,
                    qty_sold: round_scale4(r.5),
                    gross_revenue: gross,
                    allocated_discount: disc,
                    net_revenue: net,
                    direct_cogs: cogs,
                    gross_profit: gp,
                    margin_pct: margin,
                }
            })
            .collect(),
        urgent_alerts: alerts,
    })
}
