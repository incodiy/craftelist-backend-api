//! B2B Receivables (`customer_receivables`) & unified AP/AR overview queries (`Enh-27`).

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::{
    classify_aging_bucket, compute_days_overdue, compute_installment_snapshots,
    derive_receivable_effective_status, round_scale4, InstallmentLedgerPoint,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::finance_ledger_types::escape_ilike;
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::payable_service::{
    aging_date_bounds, finalize_aging_buckets, get_payables_summary_in_tx, init_aging_map,
    AgingBucketDto, SupplierPayablesSummaryDto, TopCounterpartyDto,
};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReceivablePaymentDto {
    pub id: Uuid,
    pub receivable_id: Uuid,
    pub payment_method_id: Uuid,
    pub payment_method_name: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub paid_at: DateTime<Utc>,
    pub proof_asset_id: Option<Uuid>,
    pub notes: Option<String>,
    pub idempotency_key: String,
    pub is_reversal: bool,
    pub reversal_of_id: Option<Uuid>,
    pub reversed_by_id: Option<Uuid>,
    pub reversal_reason: Option<String>,
    pub created_by_user_id: Option<Uuid>,
    pub created_by_name: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub cumulative_paid_after: Decimal,
    pub resulting_status: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub remaining_balance: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReceivableItemDto {
    pub id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub outlet_name: Option<String>,
    pub customer_id: Uuid,
    pub customer_name: String,
    pub order_id: Option<Uuid>,
    pub order_no: Option<String>,
    pub invoice_no: String,
    pub due_date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub paid_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub balance_due: Decimal,
    pub status: String,
    pub effective_status: String,
    pub is_overdue: bool,
    pub days_overdue: i64,
    pub aging_bucket: String,
    pub notes: Option<String>,
    pub created_by_user_id: Option<Uuid>,
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReceivableDetailDto {
    pub receivable: ReceivableItemDto,
    pub payments: Vec<ReceivablePaymentDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReceivablesSummaryDto {
    pub open_count: i64,
    pub overdue_count: i64,
    pub total_balance_due: String,
    pub overdue_balance_due: String,
    pub nearest_due_date: Option<NaiveDate>,
    pub aging_buckets: Vec<AgingBucketDto>,
    pub top_customers: Vec<TopCounterpartyDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PoReceivableItemDto {
    pub order_id: Uuid,
    pub order_no: String,
    pub outlet_name: String,
    pub customer_name: String,
    pub status: String,
    pub pickup_date: Option<NaiveDate>,
    pub total_amount: String,
    pub paid_amount: String,
    pub balance_due: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct KasbonReceivableItemDto {
    pub id: Uuid,
    pub employee_name: String,
    pub outlet_name: Option<String>,
    pub amount: String,
    pub remaining_balance: String,
    pub installment_amount: String,
    pub disbursed_at: Option<NaiveDate>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PayablesArOverviewDto {
    pub can_view_payables: bool,
    pub can_view_receivables: bool,
    pub can_view_kasbon: bool,
    pub payables_summary: Option<SupplierPayablesSummaryDto>,
    pub receivables_summary: Option<ReceivablesSummaryDto>,
    pub po_receivables_total: String,
    pub po_receivables_count: i64,
    pub po_receivables: Vec<PoReceivableItemDto>,
    pub kasbon_total: String,
    pub kasbon_count: i64,
    pub kasbon_items: Vec<KasbonReceivableItemDto>,
    pub net_position: String,
}

pub struct ReceivableListFilter<'a> {
    pub enforce_outlet_scope: bool,
    pub allowed_outlets: &'a [Uuid],
    pub search: Option<&'a str>,
    pub overdue_only: bool,
    pub include_settled: bool,
    pub aging_bucket: Option<&'a str>,
    pub due_from: Option<NaiveDate>,
    pub due_to: Option<NaiveDate>,
    pub page: i64,
    pub per_page: i64,
}

type RecRow = (
    Uuid, Option<Uuid>, Option<String>, Uuid, String, Option<Uuid>, Option<String>,
    String, NaiveDate, Decimal, Decimal, String, Option<String>, Option<Uuid>, DateTime<Utc>,
);

fn map_rec_row(r: RecRow, today: NaiveDate) -> ReceivableItemDto {
    let bal = round_scale4((r.9 - r.10).max(Decimal::ZERO));
    let eff = derive_receivable_effective_status(&r.11, r.8, bal, today);
    let days = if matches!(r.11.as_str(), "PAID" | "WRITTEN_OFF") || bal <= Decimal::ZERO {
        0
    } else {
        compute_days_overdue(Some(r.8), today)
    };
    let bucket = classify_aging_bucket(Some(r.8), today).key().to_owned();
    ReceivableItemDto {
        id: r.0, outlet_id: r.1, outlet_name: r.2, customer_id: r.3, customer_name: r.4,
        order_id: r.5, order_no: r.6, invoice_no: r.7, due_date: r.8,
        total_amount: r.9, paid_amount: r.10, balance_due: bal, status: r.11,
        effective_status: eff.to_owned(), is_overdue: days > 0, days_overdue: days,
        aging_bucket: bucket, notes: r.12, created_by_user_id: r.13,
        created_by_name: None, created_at: r.14,
    }
}

pub async fn get_receivables_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    enforce_outlet_scope: bool,
    allowed_outlets: &[Uuid],
) -> AppResult<ReceivablesSummaryDto> {
    if enforce_outlet_scope && allowed_outlets.is_empty() {
        return Ok(ReceivablesSummaryDto {
            open_count: 0, overdue_count: 0, total_balance_due: "0".to_owned(),
            overdue_balance_due: "0".to_owned(), nearest_due_date: None,
            aging_buckets: finalize_aging_buckets(&init_aging_map()), top_customers: Vec::new(),
        });
    }
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let rows: Vec<(Uuid, String, NaiveDate, Decimal)> = sqlx::query_as(
        "SELECT r.customer_id, c.display_name, r.due_date, GREATEST(r.total_amount - r.paid_amount, 0) \
         FROM customer_receivables r \
         JOIN tenant_customers c ON c.id = r.customer_id AND c.tenant_id = r.tenant_id \
         WHERE r.tenant_id=$1 AND r.deleted_at IS NULL \
           AND r.status NOT IN ('PAID'::receivable_status, 'WRITTEN_OFF'::receivable_status) \
           AND (NOT $2::bool OR (r.outlet_id IS NOT NULL AND r.outlet_id = ANY($3::uuid[])))",
    )
    .bind(tenant_id).bind(enforce_outlet_scope).bind(allowed_outlets)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let mut aging = init_aging_map();
    let mut cmap: HashMap<Uuid, (String, i64, Decimal)> = HashMap::new();
    let (mut open_cnt, mut ov_cnt) = (0i64, 0i64);
    let (mut tot_due, mut ov_due) = (Decimal::ZERO, Decimal::ZERO);
    let mut nearest: Option<NaiveDate> = None;

    for (cid, cname, due, bal) in rows {
        open_cnt += 1;
        tot_due += bal;
        nearest = Some(nearest.map_or(due, |x| x.min(due)));
        if due < today { ov_cnt += 1; ov_due += bal; }
        let b = aging.entry(classify_aging_bucket(Some(due), today).key()).or_insert((0, Decimal::ZERO));
        b.0 += 1;
        b.1 += bal;
        let c = cmap.entry(cid).or_insert((cname, 0, Decimal::ZERO));
        c.1 += 1;
        c.2 += bal;
    }

    let mut top_customers: Vec<TopCounterpartyDto> = cmap
        .into_iter()
        .map(|(id, (name, count, amount))| TopCounterpartyDto {
            id, name, count, amount: round_scale4(amount).to_string(),
        })
        .collect();
    top_customers.sort_by(|a, b| {
        b.amount.parse::<Decimal>().unwrap_or(Decimal::ZERO)
            .cmp(&a.amount.parse::<Decimal>().unwrap_or(Decimal::ZERO))
    });
    top_customers.truncate(6);

    Ok(ReceivablesSummaryDto {
        open_count: open_cnt, overdue_count: ov_cnt,
        total_balance_due: round_scale4(tot_due).to_string(),
        overdue_balance_due: round_scale4(ov_due).to_string(),
        nearest_due_date: nearest, aging_buckets: finalize_aging_buckets(&aging), top_customers,
    })
}

pub async fn list_receivables_paginated_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: ReceivableListFilter<'_>,
) -> AppResult<(Vec<ReceivableItemDto>, i64)> {
    if f.enforce_outlet_scope && f.allowed_outlets.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let limit = f.per_page.clamp(1, 100);
    let offset = (f.page.max(1) - 1) * limit;
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let pat = f.search.filter(|s| !s.trim().is_empty()).map(escape_ilike);
    let (b_from, b_to, _) = aging_date_bounds(f.aging_bucket, today);
    let bucket_active = f.aging_bucket.is_some_and(|b| !b.trim().is_empty());

    let where_sql = "\
        r.tenant_id=$1 AND r.deleted_at IS NULL \
        AND (NOT $2::bool OR (r.outlet_id IS NOT NULL AND r.outlet_id = ANY($3::uuid[]))) \
        AND ($4::bool OR r.status NOT IN ('PAID'::receivable_status, 'WRITTEN_OFF'::receivable_status)) \
        AND (NOT $5::bool OR (r.status NOT IN ('PAID'::receivable_status, 'WRITTEN_OFF'::receivable_status) AND r.due_date < $7)) \
        AND ($6::text IS NULL OR r.invoice_no ILIKE $6 ESCAPE '\\' OR c.display_name ILIKE $6 ESCAPE '\\' OR COALESCE(r.notes,'') ILIKE $6 ESCAPE '\\') \
        AND ($8::date IS NULL OR r.due_date >= $8) \
        AND ($9::date IS NULL OR r.due_date <= $9) \
        AND (NOT $10::bool OR (r.status NOT IN ('PAID'::receivable_status, 'WRITTEN_OFF'::receivable_status) \
             AND ($11::date IS NULL OR r.due_date >= $11) AND ($12::date IS NULL OR r.due_date <= $12)))";

    let count_q = format!(
        "SELECT COUNT(*) FROM customer_receivables r JOIN tenant_customers c ON c.id=r.customer_id AND c.tenant_id=r.tenant_id WHERE {where_sql}"
    );
    let (total,): (i64,) = sqlx::query_as(&count_q)
        .bind(tenant_id).bind(f.enforce_outlet_scope).bind(f.allowed_outlets)
        .bind(f.include_settled).bind(f.overdue_only).bind(pat.as_deref())
        .bind(today).bind(f.due_from).bind(f.due_to)
        .bind(bucket_active).bind(b_from).bind(b_to)
        .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let list_q = format!(
        "SELECT r.id, r.outlet_id, outl.name, r.customer_id, c.display_name, r.order_id, o.order_no, \
                r.invoice_no, r.due_date, r.total_amount, r.paid_amount, r.status::text, \
                r.notes, r.created_by_user_id, r.created_at \
         FROM customer_receivables r \
         JOIN tenant_customers c ON c.id=r.customer_id AND c.tenant_id=r.tenant_id \
         LEFT JOIN outlets outl ON outl.id=r.outlet_id AND outl.tenant_id=r.tenant_id \
         LEFT JOIN orders o ON o.id=r.order_id AND o.tenant_id=r.tenant_id \
         WHERE {where_sql} ORDER BY r.due_date ASC, r.created_at DESC LIMIT $13 OFFSET $14"
    );
    let rows: Vec<RecRow> = sqlx::query_as(&list_q)
        .bind(tenant_id).bind(f.enforce_outlet_scope).bind(f.allowed_outlets)
        .bind(f.include_settled).bind(f.overdue_only).bind(pat.as_deref())
        .bind(today).bind(f.due_from).bind(f.due_to)
        .bind(bucket_active).bind(b_from).bind(b_to)
        .bind(limit).bind(offset)
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok((rows.into_iter().map(|r| map_rec_row(r, today)).collect(), total))
}

pub async fn get_receivable_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    receivable_id: Uuid,
) -> AppResult<ReceivableDetailDto> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let row: Option<RecRow> = sqlx::query_as(
        "SELECT r.id, r.outlet_id, outl.name, r.customer_id, c.display_name, r.order_id, o.order_no, \
                r.invoice_no, r.due_date, r.total_amount, r.paid_amount, r.status::text, \
                r.notes, r.created_by_user_id, r.created_at \
         FROM customer_receivables r \
         JOIN tenant_customers c ON c.id=r.customer_id AND c.tenant_id=r.tenant_id \
         LEFT JOIN outlets outl ON outl.id=r.outlet_id AND outl.tenant_id=r.tenant_id \
         LEFT JOIN orders o ON o.id=r.order_id AND o.tenant_id=r.tenant_id \
         WHERE r.id=$1 AND r.tenant_id=$2 AND r.deleted_at IS NULL",
    )
    .bind(receivable_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let rec = row.map(|r| map_rec_row(r, today))
        .ok_or_else(|| AppError::NotFound("Invoice piutang B2B tidak ditemukan".to_owned()))?;

    type PayRow = (Uuid, Uuid, Uuid, Option<String>, Decimal, DateTime<Utc>, Option<Uuid>, Option<String>, String, Option<Uuid>, Option<Uuid>, Option<String>, Option<Uuid>);
    let pay_rows: Vec<PayRow> = sqlx::query_as(
        "SELECT rp.id, rp.receivable_id, rp.payment_method_id, pm.name, rp.amount, rp.paid_at, \
                rp.proof_asset_id, rp.notes, rp.idempotency_key, rp.reversal_of_id, rev.id, \
                rp.reversal_reason, rp.created_by_user_id \
         FROM receivable_payments rp \
         LEFT JOIN payment_methods pm ON pm.id=rp.payment_method_id \
         LEFT JOIN receivable_payments rev ON rev.reversal_of_id=rp.id AND rev.tenant_id=rp.tenant_id \
         WHERE rp.tenant_id=$1 AND rp.receivable_id=$2 ORDER BY rp.paid_at ASC, rp.created_at ASC",
    )
    .bind(tenant_id).bind(receivable_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let pts: Vec<InstallmentLedgerPoint> = pay_rows.iter().map(|r| InstallmentLedgerPoint {
        signed_amount: r.4, paid_at: r.5, is_reversal: r.9.is_some(),
    }).collect();
    let snaps = compute_installment_snapshots(rec.total_amount, &pts, "OPEN", "PARTIAL", "PAID");
    let mut payments: Vec<ReceivablePaymentDto> = pay_rows.into_iter().zip(snaps).map(|(r, s)| ReceivablePaymentDto {
        id: r.0, receivable_id: r.1, payment_method_id: r.2, payment_method_name: r.3,
        amount: r.4, paid_at: r.5, proof_asset_id: r.6, notes: r.7, idempotency_key: r.8,
        is_reversal: r.9.is_some(), reversal_of_id: r.9, reversed_by_id: r.10,
        reversal_reason: r.11, created_by_user_id: r.12, created_by_name: None,
        cumulative_paid_after: s.cumulative_paid_after,
        resulting_status: s.status_after.to_owned(), remaining_balance: s.remaining_after,
    }).collect();
    payments.reverse();

    Ok(ReceivableDetailDto { receivable: rec, payments })
}

pub async fn get_payables_ar_overview_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    enforce_outlet_scope: bool,
    allowed_outlets: &[Uuid],
    can_view_payables: bool,
    can_view_receivables: bool,
    can_view_kasbon: bool,
) -> AppResult<PayablesArOverviewDto> {
    let payables_summary = if can_view_payables {
        Some(get_payables_summary_in_tx(tx, tenant_id, enforce_outlet_scope, allowed_outlets).await?)
    } else {
        None
    };
    let receivables_summary = if can_view_receivables {
        Some(get_receivables_summary_in_tx(tx, tenant_id, enforce_outlet_scope, allowed_outlets).await?)
    } else {
        None
    };

    type PoRecRow = (Uuid, String, String, String, String, Option<NaiveDate>, Decimal, Decimal);
    let po_rows: Vec<PoRecRow> =
        if enforce_outlet_scope && allowed_outlets.is_empty() {
            Vec::new()
        } else {
            sqlx::query_as(
                "SELECT o.id, o.order_no, outl.name, COALESCE(c.display_name, 'Pelanggan Umum'), \
                        o.status::text, o.pickup_date, o.total_amount, o.paid_amount \
                 FROM orders o \
                 JOIN outlets outl ON outl.id=o.outlet_id AND outl.tenant_id=o.tenant_id \
                 LEFT JOIN tenant_customers c ON c.id=o.customer_id AND c.tenant_id=o.tenant_id \
                 WHERE o.tenant_id=$1 AND o.order_type='PRE_ORDER'::order_type \
                   AND o.status IN ('AWAITING_VERIFICATION'::order_status,'CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status) \
                   AND (o.total_amount - o.paid_amount) > 0 \
                   AND (NOT $2::bool OR o.outlet_id = ANY($3::uuid[])) \
                 ORDER BY o.pickup_date ASC NULLS LAST LIMIT 50",
            )
            .bind(tenant_id).bind(enforce_outlet_scope).bind(allowed_outlets)
            .fetch_all(&mut **tx).await.map_err(map_db_err)?
        };
    let mut po_total = Decimal::ZERO;
    let po_receivables: Vec<PoReceivableItemDto> = po_rows.into_iter().map(|r| {
        let bal = round_scale4((r.6 - r.7).max(Decimal::ZERO));
        po_total += bal;
        PoReceivableItemDto {
            order_id: r.0, order_no: r.1, outlet_name: r.2, customer_name: r.3,
            status: r.4, pickup_date: r.5,
            total_amount: round_scale4(r.6).to_string(),
            paid_amount: round_scale4(r.7).to_string(),
            balance_due: bal.to_string(),
        }
    }).collect();

    let (kasbon_total, kasbon_items) = if can_view_kasbon && (!enforce_outlet_scope || !allowed_outlets.is_empty()) {
        type KasbonRow = (Uuid, String, Option<String>, Decimal, Decimal, Decimal, Option<NaiveDate>);
        let krows: Vec<KasbonRow> = sqlx::query_as(
            "SELECT ca.id, e.full_name, outl.name, ca.amount, ca.remaining_balance, ca.installment_amount, ca.disbursed_at \
             FROM employee_cash_advances ca \
             JOIN employees e ON e.id=ca.employee_id AND e.tenant_id=ca.tenant_id \
             LEFT JOIN outlets outl ON outl.id=ca.outlet_id AND outl.tenant_id=ca.tenant_id \
             WHERE ca.tenant_id=$1 AND ca.status='DISBURSED'::cash_advance_status AND ca.remaining_balance > 0 \
               AND (NOT $2::bool OR (ca.outlet_id IS NOT NULL AND ca.outlet_id = ANY($3::uuid[]))) \
             ORDER BY ca.disbursed_at ASC NULLS LAST LIMIT 50",
        )
        .bind(tenant_id).bind(enforce_outlet_scope).bind(allowed_outlets)
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;
        let mut sum = Decimal::ZERO;
        let list = krows.into_iter().map(|r| {
            sum += r.4;
            KasbonReceivableItemDto {
                id: r.0, employee_name: r.1, outlet_name: r.2,
                amount: round_scale4(r.3).to_string(),
                remaining_balance: round_scale4(r.4).to_string(),
                installment_amount: round_scale4(r.5).to_string(),
                disbursed_at: r.6,
            }
        }).collect();
        (sum, list)
    } else {
        (Decimal::ZERO, Vec::new())
    };

    let ap_tot = payables_summary.as_ref()
        .and_then(|s| s.total_balance_due.parse::<Decimal>().ok()).unwrap_or(Decimal::ZERO);
    let ar_tot = receivables_summary.as_ref()
        .and_then(|s| s.total_balance_due.parse::<Decimal>().ok()).unwrap_or(Decimal::ZERO);
    let net_pos = round_scale4((ar_tot + po_total + kasbon_total) - ap_tot);

    Ok(PayablesArOverviewDto {
        can_view_payables,
        can_view_receivables,
        can_view_kasbon,
        payables_summary,
        receivables_summary,
        po_receivables_total: round_scale4(po_total).to_string(),
        po_receivables_count: po_receivables.len() as i64,
        po_receivables,
        kasbon_total: round_scale4(kasbon_total).to_string(),
        kasbon_count: kasbon_items.len() as i64,
        kasbon_items,
        net_position: net_pos.to_string(),
    })
}
