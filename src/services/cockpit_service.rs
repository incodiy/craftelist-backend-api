use chrono::{Datelike, NaiveDate};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::AppResult;
use crate::services::alerts_service::InventoryAlertItemDto;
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
    pub po_receivables: Decimal,
    pub active_shifts_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TopSkuProfitDto {
    pub product_variant_id: Uuid,
    pub sku_code: String,
    pub variant_name: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub qty_sold: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub gross_revenue: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub direct_cogs: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub gross_profit: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OwnerCockpitDto {
    pub as_of_date: NaiveDate,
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
    pub supplier_payables_due: Decimal,
    pub active_alerts_count: i64,
    pub outlets: Vec<OutletCockpitSummaryDto>,
    pub top_skus: Vec<TopSkuProfitDto>,
    pub urgent_alerts: Vec<InventoryAlertItemDto>,
}

type OutletRow = (Uuid, String, String, bool, Decimal, i64, Decimal, i64);
type TopSkuRow = (Uuid, String, String, Decimal, Decimal, Decimal);

/// Computes multi-outlet executive KPIs for `OWNER` (`PRD-F-21`, `ADR-016`).
pub async fn compute_owner_cockpit_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    alerts: Vec<InventoryAlertItemDto>,
) -> AppResult<OwnerCockpitDto> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let month_start = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);

    let (today_gross,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(o.total_amount), 0) \
         FROM orders o JOIN tenants t ON t.id = o.tenant_id \
         WHERE o.tenant_id=$1 \
           AND o.status IN ('COMPLETED'::order_status, 'REFUNDED'::order_status) \
           AND o.completed_at IS NOT NULL \
           AND ($3::uuid IS NULL OR o.outlet_id=$3) \
           AND (o.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date = $2",
    )
    .bind(tenant_id)
    .bind(today)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (today_refunds, today_order_cash): (Decimal, Decimal) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN op.payment_kind='REFUND'::order_payment_kind THEN op.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN op.payment_kind IN ('FULL'::order_payment_kind,'DEPOSIT_DP'::order_payment_kind,'BALANCE_SETTLEMENT'::order_payment_kind) \
                                   AND op.verification_status IN ('AUTO_VERIFIED'::payment_verification_status,'VERIFIED'::payment_verification_status) \
                                  THEN op.amount ELSE 0 END), 0) \
         FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN tenants t ON t.id = op.tenant_id \
         WHERE op.tenant_id=$1 \
           AND ($3::uuid IS NULL OR o.outlet_id=$3) \
           AND (op.paid_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date = $2",
    )
    .bind(tenant_id)
    .bind(today)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (po_receivables, po_deposit_liability): (Decimal, Decimal) = sqlx::query_as(
        "SELECT COALESCE(SUM(GREATEST(o.total_amount - o.paid_amount, 0)), 0), \
                COALESCE(SUM(o.deposit_liability_amount), 0) \
         FROM orders o \
         WHERE o.tenant_id=$1 \
           AND o.order_type='PRE_ORDER'::order_type \
           AND o.status IN ('CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status) \
           AND ($2::uuid IS NULL OR o.outlet_id=$2)",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (biz_out_month, personal_out_month): (Decimal, Decimal) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN c.allocation='BISNIS'::expense_allocation AND c.direction='OUT'::cash_direction THEN c.amount ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN c.allocation='PRIBADI'::expense_allocation AND c.direction='OUT'::cash_direction THEN c.amount ELSE 0 END), 0) \
         FROM cash_ledger_entries c \
         JOIN tenants t ON t.id = c.tenant_id \
         WHERE c.tenant_id=$1 \
           AND ($4::uuid IS NULL OR c.outlet_id=$4) \
           AND (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id)
    .bind(month_start)
    .bind(today)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (payables_due,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(GREATEST(total_amount - paid_amount, 0)), 0) \
         FROM purchase_orders \
         WHERE tenant_id=$1 AND status='RECEIVED'::purchase_order_status \
           AND payment_status IN ('TEMPO'::purchase_payment_status,'PARTIAL'::purchase_payment_status) \
           AND ($2::uuid IS NULL OR outlet_id=$2)",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let outlet_rows: Vec<OutletRow> = sqlx::query_as(
        "SELECT outl.id, outl.code, outl.name, outl.is_open, \
                COALESCE((SELECT SUM(o.total_amount) FROM orders o JOIN tenants t ON t.id=o.tenant_id \
                          WHERE o.tenant_id=outl.tenant_id AND o.outlet_id=outl.id \
                            AND o.status IN ('COMPLETED'::order_status,'REFUNDED'::order_status) \
                            AND o.completed_at IS NOT NULL \
                            AND (o.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date = $2), 0), \
                COALESCE((SELECT COUNT(*) FROM orders o JOIN tenants t ON t.id=o.tenant_id \
                          WHERE o.tenant_id=outl.tenant_id AND o.outlet_id=outl.id \
                            AND o.status IN ('COMPLETED'::order_status,'REFUNDED'::order_status) \
                            AND o.completed_at IS NOT NULL \
                            AND (o.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date = $2), 0), \
                COALESCE((SELECT SUM(GREATEST(o.total_amount - o.paid_amount, 0)) FROM orders o \
                          WHERE o.tenant_id=outl.tenant_id AND o.outlet_id=outl.id \
                            AND o.order_type='PRE_ORDER'::order_type \
                            AND o.status IN ('CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status)), 0), \
                COALESCE((SELECT COUNT(*) FROM cashier_shifts cs \
                          WHERE cs.tenant_id=outl.tenant_id AND cs.outlet_id=outl.id \
                            AND cs.status='OPEN'::cashier_shift_status), 0) \
         FROM outlets outl \
         WHERE outl.tenant_id=$1 AND outl.deleted_at IS NULL \
           AND ($3::uuid IS NULL OR outl.id=$3) \
         ORDER BY outl.created_at ASC",
    )
    .bind(tenant_id)
    .bind(today)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let top_sku_rows: Vec<TopSkuRow> = sqlx::query_as(
        "SELECT oi.product_variant_id, oi.sku_snapshot, oi.name_snapshot, \
                COALESCE(SUM(oi.qty), 0) AS qty_sold, \
                COALESCE(SUM(oi.line_total), 0) AS gross_rev, \
                COALESCE(SUM(oi.qty * oi.unit_direct_cogs_snapshot), 0) AS direct_cogs \
         FROM order_items oi \
         JOIN orders o ON o.id = oi.order_id AND o.tenant_id = oi.tenant_id \
         JOIN tenants t ON t.id = o.tenant_id \
         WHERE oi.tenant_id=$1 \
           AND o.status='COMPLETED'::order_status \
           AND o.completed_at IS NOT NULL \
           AND ($3::uuid IS NULL OR o.outlet_id=$3) \
           AND (o.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date >= ($2::date - INTERVAL '30 days')::date \
         GROUP BY oi.product_variant_id, oi.sku_snapshot, oi.name_snapshot \
         ORDER BY (COALESCE(SUM(oi.line_total), 0) - COALESCE(SUM(oi.qty * oi.unit_direct_cogs_snapshot), 0)) DESC \
         LIMIT 5",
    )
    .bind(tenant_id)
    .bind(today)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let active_alerts_count = alerts.len() as i64;
    let urgent_alerts = alerts.into_iter().take(8).collect();

    Ok(OwnerCockpitDto {
        as_of_date: today,
        today_revenue: round_scale4(today_gross - today_refunds),
        today_cash_in: round_scale4(today_order_cash),
        po_receivables: round_scale4(po_receivables),
        po_deposit_liability: round_scale4(po_deposit_liability),
        business_cash_out_month: round_scale4(biz_out_month),
        personal_cash_out: round_scale4(personal_out_month),
        supplier_payables_due: round_scale4(payables_due),
        active_alerts_count,
        outlets: outlet_rows
            .into_iter()
            .map(|r| OutletCockpitSummaryDto {
                outlet_id: r.0,
                outlet_code: r.1,
                outlet_name: r.2,
                is_open: r.3,
                today_revenue: round_scale4(r.4),
                today_orders_count: r.5,
                po_receivables: round_scale4(r.6),
                active_shifts_count: r.7,
            })
            .collect(),
        top_skus: top_sku_rows
            .into_iter()
            .map(|r| {
                let rev = round_scale4(r.4);
                let cogs = round_scale4(r.5);
                TopSkuProfitDto {
                    product_variant_id: r.0,
                    sku_code: r.1,
                    variant_name: r.2,
                    qty_sold: round_scale4(r.3),
                    gross_revenue: rev,
                    direct_cogs: cogs,
                    gross_profit: round_scale4(rev - cogs),
                }
            })
            .collect(),
        urgent_alerts,
    })
}
