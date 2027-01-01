use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;
pub use crate::services::cockpit_analytics_types::{
    resolve_cockpit_period, validate_optional_channel, CashOutSegmentDto, ChannelMixItemDto,
    CockpitPeriodDto, LastCompletedOrderHintDto, LotHealthSegmentDto, NextPayableDueDto,
    PaymentMethodMixItemDto, PoPipelineStageDto, ProductionSummaryDto, RevenueSeriesPointDto,
};
use crate::services::cockpit_analytics_types::format_bucket_label;
use crate::services::recipe_hpp_types::map_db_err;

pub async fn fetch_revenue_series_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    period: &CockpitPeriodDto,
    outlet_id: Option<Uuid>,
    channel: Option<&str>,
) -> AppResult<Vec<RevenueSeriesPointDto>> {
    type SeriesRow = (NaiveDate, NaiveDate, Decimal, Decimal, Decimal, Decimal, i64);
    let (trunc_unit, step) = match period.granularity.as_str() {
        "WEEKLY" => ("week", "7 days"),
        "MONTHLY" => ("month", "1 month"),
        _ => ("day", "1 day"),
    };
    let rows: Vec<SeriesRow> = sqlx::query_as(
        "WITH tz AS (SELECT COALESCE(NULLIF(timezone,''),'Asia/Jakarta') AS name FROM tenants WHERE id=$1), \
         raw_buckets AS ( \
           SELECT gs::date AS b_raw FROM generate_series( \
             date_trunc($6, $2::timestamp)::date, date_trunc($6, $3::timestamp)::date, $7::interval \
           ) AS gs \
         ), \
         ord_agg AS ( \
           SELECT date_trunc($6, (o.completed_at AT TIME ZONE tz.name))::date AS b_key, \
                  COALESCE(SUM(o.total_amount), 0) AS gross_rev, \
                  COALESCE(SUM(o.total_direct_cogs_snapshot), 0) AS cogs, COUNT(*) AS cnt \
           FROM orders o CROSS JOIN tz \
           WHERE o.tenant_id=$1 AND o.status IN ('COMPLETED'::order_status,'REFUNDED'::order_status) \
             AND o.completed_at IS NOT NULL AND ($4::uuid IS NULL OR o.outlet_id=$4) \
             AND ($5::text IS NULL OR o.channel::text=$5) \
             AND (o.completed_at AT TIME ZONE tz.name)::date BETWEEN $2 AND $3 \
           GROUP BY 1 \
         ), \
         pay_agg AS ( \
           SELECT date_trunc($6, (op.paid_at AT TIME ZONE tz.name))::date AS b_key, \
                  COALESCE(SUM(CASE WHEN op.payment_kind='REFUND'::order_payment_kind THEN op.amount ELSE 0 END), 0) AS refunds, \
                  COALESCE(SUM(CASE WHEN op.payment_kind IN ('FULL'::order_payment_kind,'DEPOSIT_DP'::order_payment_kind,'BALANCE_SETTLEMENT'::order_payment_kind) \
                                     AND op.verification_status IN ('AUTO_VERIFIED'::payment_verification_status,'VERIFIED'::payment_verification_status) \
                                    THEN op.amount ELSE 0 END), 0) AS cash_in \
           FROM order_payments op JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id CROSS JOIN tz \
           WHERE op.tenant_id=$1 AND ($4::uuid IS NULL OR o.outlet_id=$4) \
             AND ($5::text IS NULL OR o.channel::text=$5) \
             AND (op.paid_at AT TIME ZONE tz.name)::date BETWEEN $2 AND $3 \
           GROUP BY 1 \
         ) \
         SELECT GREATEST(rb.b_raw, $2::date), \
                LEAST((rb.b_raw + $7::interval - INTERVAL '1 day')::date, $3::date), \
                COALESCE(oa.gross_rev, 0) - COALESCE(pa.refunds, 0), \
                COALESCE(pa.cash_in, 0), COALESCE(oa.cogs, 0), COALESCE(pa.refunds, 0), COALESCE(oa.cnt, 0) \
         FROM raw_buckets rb \
         LEFT JOIN ord_agg oa ON oa.b_key = rb.b_raw \
         LEFT JOIN pay_agg pa ON pa.b_key = rb.b_raw \
         ORDER BY 1 ASC",
    )
    .bind(tenant_id).bind(period.date_from).bind(period.date_to)
    .bind(outlet_id).bind(channel).bind(trunc_unit).bind(step)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|(bs, be, net_rev, cash_in, cogs, refunds, cnt)| RevenueSeriesPointDto {
            bucket_start: bs,
            bucket_end: be,
            label: format_bucket_label(bs, be, &period.granularity),
            net_revenue: round_scale4(net_rev),
            cash_in: round_scale4(cash_in),
            direct_cogs: round_scale4(cogs),
            gross_profit: round_scale4(net_rev - cogs),
            refund_amount: round_scale4(refunds),
            orders_count: cnt,
        })
        .collect())
}

pub async fn fetch_cash_out_breakdown_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
    outlet_id: Option<Uuid>,
) -> AppResult<Vec<CashOutSegmentDto>> {
    let rows: Vec<(String, String, Decimal, i64)> = sqlx::query_as(
        "SELECT CASE \
                  WHEN c.allocation='PRIBADI'::expense_allocation THEN 'OWNER_DRAW' \
                  WHEN c.entry_kind IN (\
                    'OPERATIONAL_EXPENSE'::cash_entry_kind,\
                    'SUPPLIER_PAYMENT'::cash_entry_kind,\
                    'CAPEX_OUT'::cash_entry_kind,\
                    'PAYROLL_EXPENSE'::cash_entry_kind,\
                    'EMPLOYEE_CASH_ADVANCE'::cash_entry_kind,\
                    'REFUND_OUT'::cash_entry_kind\
                  ) THEN c.entry_kind::text ELSE 'OTHER_OUT' \
                END, \
                CASE WHEN c.allocation='PRIBADI'::expense_allocation THEN 'PRIBADI' ELSE 'BISNIS' END, \
                COALESCE(SUM(c.amount), 0), COUNT(*) \
         FROM cash_ledger_entries c JOIN tenants t ON t.id = c.tenant_id \
         WHERE c.tenant_id=$1 AND c.direction='OUT'::cash_direction \
           AND ($4::uuid IS NULL OR c.outlet_id=$4) \
           AND (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         GROUP BY 1, 2 ORDER BY 3 DESC",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|(k, a, amt, cnt)| CashOutSegmentDto {
            segment_key: k,
            allocation: a,
            amount: round_scale4(amt),
            tx_count: cnt,
        })
        .collect())
}

pub async fn fetch_channel_and_payment_mix_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
    outlet_id: Option<Uuid>,
) -> AppResult<(Vec<ChannelMixItemDto>, Vec<PaymentMethodMixItemDto>)> {
    let ch_rows: Vec<(String, Decimal, i64)> = sqlx::query_as(
        "WITH tz AS (SELECT COALESCE(NULLIF(timezone,''),'Asia/Jakarta') AS name FROM tenants WHERE id=$1), \
         ord AS ( \
           SELECT o.channel::text AS ch, COALESCE(SUM(o.total_amount), 0) AS gross, COUNT(*) AS cnt \
           FROM orders o CROSS JOIN tz \
           WHERE o.tenant_id=$1 AND o.status IN ('COMPLETED'::order_status,'REFUNDED'::order_status) \
             AND o.completed_at IS NOT NULL AND ($4::uuid IS NULL OR o.outlet_id=$4) \
             AND (o.completed_at AT TIME ZONE tz.name)::date BETWEEN $2 AND $3 \
           GROUP BY o.channel \
         ), \
         ref AS ( \
           SELECT o.channel::text AS ch, COALESCE(SUM(op.amount), 0) AS refund_amt \
           FROM order_payments op \
           JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id \
           CROSS JOIN tz \
           WHERE op.tenant_id=$1 AND op.payment_kind='REFUND'::order_payment_kind \
             AND ($4::uuid IS NULL OR o.outlet_id=$4) \
             AND (op.paid_at AT TIME ZONE tz.name)::date BETWEEN $2 AND $3 \
           GROUP BY o.channel \
         ) \
         SELECT COALESCE(ord.ch, ref.ch), COALESCE(ord.gross, 0) - COALESCE(ref.refund_amt, 0), COALESCE(ord.cnt, 0) \
         FROM ord FULL OUTER JOIN ref ON ref.ch = ord.ch \
         ORDER BY 2 DESC",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let pm_rows: Vec<(Uuid, String, String, Decimal, i64)> = sqlx::query_as(
        "SELECT pm.id, pm.code, pm.name, COALESCE(SUM(op.amount), 0), COUNT(*) \
         FROM order_payments op \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN tenants t ON t.id = op.tenant_id \
         WHERE op.tenant_id=$1 \
           AND op.payment_kind IN ('FULL'::order_payment_kind,'DEPOSIT_DP'::order_payment_kind,'BALANCE_SETTLEMENT'::order_payment_kind) \
           AND op.verification_status IN ('AUTO_VERIFIED'::payment_verification_status,'VERIFIED'::payment_verification_status) \
           AND ($4::uuid IS NULL OR o.outlet_id=$4) \
           AND (op.paid_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         GROUP BY pm.id, pm.code, pm.name ORDER BY 4 DESC",
    )
    .bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok((
        ch_rows
            .into_iter()
            .map(|(ch, rev, cnt)| ChannelMixItemDto {
                channel: ch,
                revenue: round_scale4(rev),
                orders_count: cnt,
            })
            .collect(),
        pm_rows
            .into_iter()
            .map(|(id, code, name, amt, cnt)| PaymentMethodMixItemDto {
                payment_method_id: id,
                code,
                name,
                amount: round_scale4(amt),
                tx_count: cnt,
            })
            .collect(),
    ))
}

pub async fn fetch_po_pipeline_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    today: NaiveDate,
    outlet_id: Option<Uuid>,
) -> AppResult<Vec<PoPipelineStageDto>> {
    type Row = (String, i64, Decimal, Decimal, Decimal, i64);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT o.status::text, COUNT(*), COALESCE(SUM(o.total_amount), 0), \
                COALESCE(SUM(o.paid_amount), 0), \
                COALESCE(SUM(GREATEST(o.total_amount - o.paid_amount, 0)), 0), \
                COUNT(*) FILTER (WHERE o.pickup_date IS NOT NULL AND o.pickup_date < $2) \
         FROM orders o \
         WHERE o.tenant_id=$1 AND o.order_type='PRE_ORDER'::order_type \
           AND o.status IN ('PENDING_PAYMENT'::order_status,'AWAITING_VERIFICATION'::order_status,'CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status) \
           AND ($3::uuid IS NULL OR o.outlet_id=$3) \
         GROUP BY o.status",
    )
    .bind(tenant_id).bind(today).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok([
        "PENDING_PAYMENT",
        "AWAITING_VERIFICATION",
        "CONFIRMED",
        "IN_PRODUCTION",
        "READY",
    ]
    .into_iter()
    .map(|st| {
        rows.iter()
            .find(|x| x.0 == st)
            .map(|r| PoPipelineStageDto {
                status: st.to_owned(),
                orders_count: r.1,
                total_amount: round_scale4(r.2),
                paid_amount: round_scale4(r.3),
                receivable_amount: round_scale4(r.4),
                overdue_pickup_count: r.5,
            })
            .unwrap_or(PoPipelineStageDto {
                status: st.to_owned(),
                orders_count: 0,
                total_amount: Decimal::ZERO,
                paid_amount: Decimal::ZERO,
                receivable_amount: Decimal::ZERO,
                overdue_pickup_count: 0,
            })
    })
    .collect())
}

pub async fn fetch_lot_health_and_ops_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    period: &CockpitPeriodDto,
    today: NaiveDate,
    outlet_id: Option<Uuid>,
) -> AppResult<(
    Vec<LotHealthSegmentDto>,
    Option<NextPayableDueDto>,
    ProductionSummaryDto,
    Option<LastCompletedOrderHintDto>,
)> {
    let lot_rows: Vec<(String, i64, Decimal)> = sqlx::query_as(
        "SELECT CASE \
                  WHEN l.has_negative_conflict = TRUE OR l.qty_remaining < 0 THEN 'CONFLICT' \
                  WHEN l.expiry_date IS NOT NULL AND l.expiry_date < $2 THEN 'EXPIRED' \
                  WHEN l.expiry_date IS NOT NULL AND l.expiry_date <= ($2::date + 7) THEN 'EXPIRING_7D' \
                  ELSE 'HEALTHY' \
                END, COUNT(*), COALESCE(SUM(GREATEST(l.qty_remaining, 0) * l.actual_unit_cost), 0) \
         FROM inventory_lots l \
         WHERE l.tenant_id=$1 AND l.deleted_at IS NULL AND (l.qty_remaining <> 0 OR l.has_negative_conflict = TRUE) \
           AND ($3::uuid IS NULL OR l.outlet_id=$3) GROUP BY 1",
    )
    .bind(tenant_id).bind(today).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let lot_health = ["HEALTHY", "EXPIRING_7D", "EXPIRED", "CONFLICT"]
        .into_iter()
        .map(|st| {
            lot_rows
                .iter()
                .find(|x| x.0 == st)
                .map(|r| LotHealthSegmentDto {
                    status: st.to_owned(),
                    lots_count: r.1,
                    stock_value: round_scale4(r.2),
                })
                .unwrap_or(LotHealthSegmentDto {
                    status: st.to_owned(),
                    lots_count: 0,
                    stock_value: Decimal::ZERO,
                })
        })
        .collect();

    let (unpaid_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM purchase_orders \
         WHERE tenant_id=$1 AND deleted_at IS NULL AND status='RECEIVED'::purchase_order_status \
           AND payment_status IN ('TEMPO'::purchase_payment_status,'PARTIAL'::purchase_payment_status) \
           AND ($2::uuid IS NULL OR outlet_id=$2)",
    )
    .bind(tenant_id).bind(outlet_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    type PayDueRow = (Uuid, String, String, Option<NaiveDate>, Decimal);
    let next_due_row: Option<PayDueRow> = sqlx::query_as(
        "SELECT po.id, po.po_number, s.name, po.due_date, GREATEST(po.total_amount - po.paid_amount, 0) \
         FROM purchase_orders po JOIN suppliers s ON s.id = po.supplier_id AND s.tenant_id = po.tenant_id \
         WHERE po.tenant_id=$1 AND po.deleted_at IS NULL AND po.status='RECEIVED'::purchase_order_status \
           AND po.payment_status IN ('TEMPO'::purchase_payment_status,'PARTIAL'::purchase_payment_status) \
           AND ($2::uuid IS NULL OR po.outlet_id=$2) \
         ORDER BY po.due_date ASC NULLS LAST, po.purchase_date ASC LIMIT 1",
    )
    .bind(tenant_id).bind(outlet_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let next_payable_due = next_due_row.map(|(id, num, sname, due, amt)| NextPayableDueDto {
        purchase_order_id: id,
        po_number: num,
        supplier_name: sname,
        due_date: due,
        amount_due: round_scale4(amt),
        is_overdue: due.is_some_and(|d| d < today),
        unpaid_count: unpaid_cnt,
    });

    let (planned, in_prog, done_period, waste_period): (i64, i64, i64, Decimal) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE pb.status='PLANNED'::production_batch_status), \
                COUNT(*) FILTER (WHERE pb.status='IN_PROGRESS'::production_batch_status), \
                COUNT(*) FILTER (WHERE pb.status IN ('COMPLETED'::production_batch_status,'FAILED_WRITTEN_OFF'::production_batch_status) \
                                  AND pb.completed_at IS NOT NULL \
                                  AND (pb.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3), \
                COALESCE(SUM(CASE WHEN pb.completed_at IS NOT NULL \
                                   AND (pb.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
                                  THEN pb.waste_spoilage_expense ELSE 0 END), 0) \
         FROM production_batches pb JOIN tenants t ON t.id = pb.tenant_id \
         WHERE pb.tenant_id=$1 AND pb.deleted_at IS NULL AND ($4::uuid IS NULL OR pb.outlet_id=$4)",
    )
    .bind(tenant_id).bind(period.date_from).bind(period.date_to).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let (batch_waste_period,): (Decimal,) = (waste_period,);
    let (lot_waste_period,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(lw.value_written_off), 0) FROM lot_write_offs lw \
         JOIN tenants t ON t.id = lw.tenant_id \
         WHERE lw.tenant_id=$1 AND ($4::uuid IS NULL OR lw.outlet_id=$4) \
           AND (lw.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id).bind(period.date_from).bind(period.date_to).bind(outlet_id)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let hint_row: Option<(String, NaiveDate, Decimal)> = sqlx::query_as(
        "SELECT o.order_no, (o.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date, o.total_amount \
         FROM orders o JOIN tenants t ON t.id = o.tenant_id \
         WHERE o.tenant_id=$1 AND o.status='COMPLETED'::order_status AND o.completed_at IS NOT NULL \
           AND ($2::uuid IS NULL OR o.outlet_id=$2) ORDER BY o.completed_at DESC LIMIT 1",
    )
    .bind(tenant_id).bind(outlet_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;

    Ok((
        lot_health,
        next_payable_due,
        ProductionSummaryDto {
            planned_count: planned,
            in_progress_count: in_prog,
            completed_period_count: done_period,
            batch_waste_period: round_scale4(batch_waste_period),
            lot_write_off_waste_period: round_scale4(lot_waste_period),
            waste_spoilage_period: round_scale4(batch_waste_period + lot_waste_period),
        },
        hint_row.map(|(no, dt, amt)| LastCompletedOrderHintDto {
            order_no: no,
            completed_date: dt,
            total_amount: round_scale4(amt),
        }),
    ))
}
