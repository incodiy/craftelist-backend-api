//! Supplier Payables (`PRD-F-31`, `Enh-27`) query, summary, aging, and running-balance history service.

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::{
    classify_aging_bucket, compute_days_overdue, compute_installment_snapshots, round_scale4,
    AgingBucket, InstallmentLedgerPoint,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::purchase_detail_routes::{fetch_po_previews_batch, PurchaseItemPreviewDto};
use crate::services::finance_ledger_types::escape_ilike;
use crate::services::order_service::tenant_local_now_in_tx;
pub use crate::services::payable_ops_service::record_supplier_payment_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgingBucketDto {
    pub bucket: String,
    pub label: String,
    pub count: i64,
    pub amount: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TopCounterpartyDto {
    pub id: Uuid,
    pub name: String,
    pub count: i64,
    pub amount: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SupplierPayableDto {
    pub purchase_order_id: Uuid,
    pub po_number: String,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub supplier_id: Uuid,
    pub supplier_code: String,
    pub supplier_name: String,
    pub supplier_contact_name: Option<String>,
    pub supplier_phone: Option<String>,
    pub supplier_address: Option<String>,
    pub supplier_terms_days: i32,
    pub purchase_date: NaiveDate,
    pub due_date: Option<NaiveDate>,
    pub payment_status: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub paid_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub balance_due: Decimal,
    pub is_overdue: bool,
    pub days_overdue: i64,
    pub aging_bucket: String,
    pub item_count: i64,
    pub items_preview: Vec<PurchaseItemPreviewDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SupplierPayablesSummaryDto {
    pub unpaid_count: i64,
    pub overdue_count: i64,
    pub partial_count: i64,
    pub tempo_count: i64,
    pub total_balance_due: String,
    pub overdue_balance_due: String,
    pub nearest_due_date: Option<NaiveDate>,
    pub aging_buckets: Vec<AgingBucketDto>,
    pub top_suppliers: Vec<TopCounterpartyDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SupplierPaymentDto {
    pub id: Uuid,
    pub purchase_order_id: Uuid,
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
    pub resulting_payment_status: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub remaining_balance: Decimal,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RecordSupplierPaymentRequest {
    pub payment_method_id: Uuid,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub paid_at: Option<DateTime<Utc>>,
    pub proof_asset_id: Option<Uuid>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ReversePaymentRequest {
    pub reason: String,
}

pub struct PayableListFilter<'a> {
    pub enforce_outlet_scope: bool,
    pub allowed_outlets: &'a [Uuid],
    pub supplier_id: Option<Uuid>,
    pub search_pat: Option<&'a str>,
    pub overdue_only: bool,
    pub include_settled: bool,
    pub aging_bucket: Option<&'a str>,
    pub due_from: Option<NaiveDate>,
    pub due_to: Option<NaiveDate>,
    pub page: i64,
    pub per_page: i64,
}

type PayableRow = (
    Uuid, String, Uuid, String, Uuid, String, String,
    Option<String>, Option<String>, Option<String>, i32,
    NaiveDate, Option<NaiveDate>, String, Decimal, Decimal,
);

type RawPaymentRow = (
    Uuid, Uuid, Uuid, Option<String>, Decimal, DateTime<Utc>,
    Option<Uuid>, Option<String>, String, Option<Uuid>, Option<Uuid>,
    Option<String>, Option<Uuid>,
);

pub(crate) fn init_aging_map() -> HashMap<&'static str, (i64, Decimal)> {
    AgingBucket::ALL.into_iter().map(|b| (b.key(), (0i64, Decimal::ZERO))).collect()
}

pub(crate) fn finalize_aging_buckets(map: &HashMap<&'static str, (i64, Decimal)>) -> Vec<AgingBucketDto> {
    AgingBucket::ALL
        .into_iter()
        .map(|b| {
            let (cnt, amt) = map.get(b.key()).copied().unwrap_or((0, Decimal::ZERO));
            AgingBucketDto {
                bucket: b.key().to_owned(),
                label: b.label_id().to_owned(),
                count: cnt,
                amount: round_scale4(amt).to_string(),
            }
        })
        .collect()
}

pub(crate) fn aging_date_bounds(bucket: Option<&str>, today: NaiveDate) -> (Option<NaiveDate>, Option<NaiveDate>, bool) {
    match bucket.map(str::trim).filter(|s| !s.is_empty()) {
        Some("not_due") => (Some(today), None, true),
        Some("d1_7") => (Some(today - chrono::Duration::days(7)), Some(today - chrono::Duration::days(1)), false),
        Some("d8_14") => (Some(today - chrono::Duration::days(14)), Some(today - chrono::Duration::days(8)), false),
        Some("d15_30") => (Some(today - chrono::Duration::days(30)), Some(today - chrono::Duration::days(15)), false),
        Some("gt_30") => (None, Some(today - chrono::Duration::days(31)), false),
        _ => (None, None, false),
    }
}

pub async fn get_payables_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    enforce_outlet_scope: bool,
    allowed_outlets: &[Uuid],
) -> AppResult<SupplierPayablesSummaryDto> {
    if enforce_outlet_scope && allowed_outlets.is_empty() {
        return Ok(SupplierPayablesSummaryDto {
            unpaid_count: 0, overdue_count: 0, partial_count: 0, tempo_count: 0,
            total_balance_due: "0".to_owned(), overdue_balance_due: "0".to_owned(),
            nearest_due_date: None, aging_buckets: finalize_aging_buckets(&init_aging_map()),
            top_suppliers: Vec::new(),
        });
    }
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let open_rows: Vec<(Uuid, String, Option<NaiveDate>, String, Decimal)> = sqlx::query_as(
        "SELECT po.supplier_id, s.name, po.due_date, po.payment_status::text, \
                GREATEST(po.total_amount - po.paid_amount, 0) \
         FROM purchase_orders po \
         JOIN suppliers s ON s.id = po.supplier_id AND s.tenant_id = po.tenant_id \
         WHERE po.tenant_id=$1 AND po.deleted_at IS NULL AND po.status='RECEIVED'::purchase_order_status \
           AND po.payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status) \
           AND (NOT $2::bool OR po.outlet_id = ANY($3::uuid[]))",
    )
    .bind(tenant_id).bind(enforce_outlet_scope).bind(allowed_outlets)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let mut aging = init_aging_map();
    let mut sup_map: HashMap<Uuid, (String, i64, Decimal)> = HashMap::new();
    let (mut unpaid_cnt, mut overdue_cnt, mut partial_cnt, mut tempo_cnt) = (0i64, 0i64, 0i64, 0i64);
    let (mut total_due, mut overdue_due) = (Decimal::ZERO, Decimal::ZERO);
    let mut nearest: Option<NaiveDate> = None;

    for (sid, sname, due, status, bal) in open_rows {
        unpaid_cnt += 1;
        total_due += bal;
        if status == "PARTIAL" { partial_cnt += 1; } else { tempo_cnt += 1; }
        if let Some(d) = due {
            nearest = Some(nearest.map_or(d, |cur| cur.min(d)));
            if d < today { overdue_cnt += 1; overdue_due += bal; }
        }
        let b = aging.entry(classify_aging_bucket(due, today).key()).or_insert((0, Decimal::ZERO));
        b.0 += 1;
        b.1 += bal;
        let s = sup_map.entry(sid).or_insert((sname, 0, Decimal::ZERO));
        s.1 += 1;
        s.2 += bal;
    }

    let mut top_suppliers: Vec<TopCounterpartyDto> = sup_map
        .into_iter()
        .map(|(id, (name, count, amount))| TopCounterpartyDto {
            id, name, count, amount: round_scale4(amount).to_string(),
        })
        .collect();
    top_suppliers.sort_by(|a, b| {
        b.amount.parse::<Decimal>().unwrap_or(Decimal::ZERO)
            .cmp(&a.amount.parse::<Decimal>().unwrap_or(Decimal::ZERO))
    });
    top_suppliers.truncate(6);

    Ok(SupplierPayablesSummaryDto {
        unpaid_count: unpaid_cnt,
        overdue_count: overdue_cnt,
        partial_count: partial_cnt,
        tempo_count: tempo_cnt,
        total_balance_due: round_scale4(total_due).to_string(),
        overdue_balance_due: round_scale4(overdue_due).to_string(),
        nearest_due_date: nearest,
        aging_buckets: finalize_aging_buckets(&aging),
        top_suppliers,
    })
}

pub async fn list_payables_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: PayableListFilter<'_>,
) -> AppResult<(Vec<SupplierPayableDto>, i64)> {
    if f.enforce_outlet_scope && f.allowed_outlets.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let limit = f.per_page.clamp(1, 100);
    let offset = (f.page.max(1) - 1) * limit;
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let search_escaped = f.search_pat.filter(|s| !s.trim().is_empty()).map(escape_ilike);
    let (b_from, b_to, include_null_due) = aging_date_bounds(f.aging_bucket, today);
    let bucket_active = f.aging_bucket.is_some_and(|b| !b.trim().is_empty());

    let where_sql = "\
        po.tenant_id=$1 AND po.deleted_at IS NULL AND po.status='RECEIVED'::purchase_order_status \
        AND (NOT $2::bool OR po.outlet_id = ANY($3::uuid[])) \
        AND ($4::bool OR po.payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status)) \
        AND (NOT $5::bool OR (po.payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status) AND po.due_date IS NOT NULL AND po.due_date < $8)) \
        AND ($6::uuid IS NULL OR po.supplier_id = $6) \
        AND ($7::text IS NULL OR po.po_number ILIKE $7 ESCAPE '\\' OR s.name ILIKE $7 ESCAPE '\\' OR s.code ILIKE $7 ESCAPE '\\') \
        AND ($9::date IS NULL OR po.due_date >= $9) \
        AND ($10::date IS NULL OR po.due_date <= $10) \
        AND (NOT $11::bool OR (po.payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status) \
             AND (($12::bool AND po.due_date IS NULL) OR ($13::date IS NULL OR po.due_date >= $13) AND ($14::date IS NULL OR po.due_date <= $14) AND (NOT $12::bool OR po.due_date IS NULL OR po.due_date >= $13))))";

    let count_q = format!("SELECT COUNT(*) FROM purchase_orders po JOIN suppliers s ON s.id = po.supplier_id WHERE {where_sql}");
    let (total,): (i64,) = sqlx::query_as(&count_q)
        .bind(tenant_id).bind(f.enforce_outlet_scope).bind(f.allowed_outlets)
        .bind(f.include_settled).bind(f.overdue_only).bind(f.supplier_id)
        .bind(search_escaped.as_deref()).bind(today).bind(f.due_from).bind(f.due_to)
        .bind(bucket_active).bind(include_null_due).bind(b_from).bind(b_to)
        .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let list_q = format!(
        "SELECT po.id, po.po_number, po.outlet_id, o.name, po.supplier_id, s.code, s.name, \
                s.contact_name, s.phone, s.address, s.default_payment_terms_days, \
                po.purchase_date, po.due_date, po.payment_status::text, \
                po.total_amount, po.paid_amount \
         FROM purchase_orders po \
         JOIN outlets o ON o.id = po.outlet_id \
         JOIN suppliers s ON s.id = po.supplier_id \
         WHERE {where_sql} \
         ORDER BY po.due_date ASC NULLS LAST, po.purchase_date DESC \
         LIMIT $15 OFFSET $16"
    );
    let rows: Vec<PayableRow> = sqlx::query_as(&list_q)
        .bind(tenant_id).bind(f.enforce_outlet_scope).bind(f.allowed_outlets)
        .bind(f.include_settled).bind(f.overdue_only).bind(f.supplier_id)
        .bind(search_escaped.as_deref()).bind(today).bind(f.due_from).bind(f.due_to)
        .bind(bucket_active).bind(include_null_due).bind(b_from).bind(b_to)
        .bind(limit).bind(offset)
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let po_ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    let (mut counts, mut previews) = fetch_po_previews_batch(tx, tenant_id, &po_ids).await?;

    let items = rows
        .into_iter()
        .map(|r| {
            let balance_due = round_scale4((r.14 - r.15).max(Decimal::ZERO));
            let days_overdue = if balance_due > Decimal::ZERO { compute_days_overdue(r.12, today) } else { 0 };
            let is_overdue = days_overdue > 0;
            let aging_bucket = classify_aging_bucket(r.12, today).key().to_owned();
            let cnt = counts.remove(&r.0).unwrap_or(0);
            let prev = previews.remove(&r.0).unwrap_or_default();
            SupplierPayableDto {
                purchase_order_id: r.0, po_number: r.1, outlet_id: r.2, outlet_name: r.3,
                supplier_id: r.4, supplier_code: r.5, supplier_name: r.6,
                supplier_contact_name: r.7, supplier_phone: r.8, supplier_address: r.9,
                supplier_terms_days: r.10, purchase_date: r.11, due_date: r.12,
                payment_status: r.13, total_amount: r.14, paid_amount: r.15,
                balance_due, is_overdue, days_overdue, aging_bucket,
                item_count: cnt, items_preview: prev,
            }
        })
        .collect();

    Ok((items, total))
}

pub async fn list_supplier_payments_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    purchase_id: Uuid,
) -> AppResult<Vec<SupplierPaymentDto>> {
    let po: Option<(Decimal,)> = sqlx::query_as(
        "SELECT total_amount FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(purchase_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((tot,)) = po else {
        return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
    };

    let rows: Vec<RawPaymentRow> = sqlx::query_as(
        "SELECT sp.id, sp.purchase_order_id, sp.payment_method_id, pm.name, sp.amount, sp.paid_at, \
                sp.proof_asset_id, sp.notes, sp.idempotency_key, sp.reversal_of_id, \
                rev.id AS reversed_by_id, sp.reversal_reason, sp.created_by_user_id \
         FROM supplier_payments sp \
         LEFT JOIN payment_methods pm ON pm.id = sp.payment_method_id \
         LEFT JOIN supplier_payments rev ON rev.reversal_of_id = sp.id AND rev.tenant_id = sp.tenant_id \
         WHERE sp.tenant_id=$1 AND sp.purchase_order_id=$2 \
         ORDER BY sp.paid_at ASC, sp.created_at ASC",
    )
    .bind(tenant_id).bind(purchase_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let points: Vec<InstallmentLedgerPoint> = rows
        .iter()
        .map(|r| InstallmentLedgerPoint {
            signed_amount: r.4,
            paid_at: r.5,
            is_reversal: r.9.is_some(),
        })
        .collect();
    let snaps = compute_installment_snapshots(tot, &points, "TEMPO", "PARTIAL", "LUNAS");

    let mut items: Vec<SupplierPaymentDto> = rows
        .into_iter()
        .zip(snaps)
        .map(|(r, s)| SupplierPaymentDto {
            id: r.0, purchase_order_id: r.1, payment_method_id: r.2,
            payment_method_name: r.3, amount: r.4, paid_at: r.5,
            proof_asset_id: r.6, notes: r.7, idempotency_key: r.8,
            is_reversal: r.9.is_some(), reversal_of_id: r.9, reversed_by_id: r.10,
            reversal_reason: r.11, created_by_user_id: r.12, created_by_name: None,
            cumulative_paid_after: s.cumulative_paid_after,
            resulting_payment_status: s.status_after.to_owned(),
            remaining_balance: s.remaining_after,
        })
        .collect();
    items.reverse(); // newest first for UI timeline
    Ok(items)
}
