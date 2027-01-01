use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::purchase_detail_routes::{fetch_po_previews_batch, PurchaseItemPreviewDto};
use crate::services::inventory_common::{
    assert_active_payment_method_in_tx, assert_private_asset_owned_in_tx, clean_optional_note,
};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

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
    pub item_count: i64,
    pub items_preview: Vec<PurchaseItemPreviewDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SupplierPayablesSummaryDto {
    pub unpaid_count: i64,
    pub overdue_count: i64,
    pub total_balance_due: String,
    pub overdue_balance_due: String,
    pub nearest_due_date: Option<NaiveDate>,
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

type PayableRow = (
    Uuid, String, Uuid, String, Uuid, String, String,
    Option<String>, Option<String>, Option<String>, i32,
    NaiveDate, Option<NaiveDate>, String, Decimal, Decimal,
);

type SupplierPaymentRow = (
    Uuid, Uuid, Uuid, Option<String>, Decimal, DateTime<Utc>,
    Option<Uuid>, Option<String>, String,
);

pub struct PayableListFilter<'a> {
    pub allowed_outlets: &'a [Uuid],
    pub supplier_id: Option<Uuid>,
    pub search_pat: Option<&'a str>,
    pub overdue_only: bool,
    pub include_settled: bool,
    pub page: i64,
    pub per_page: i64,
}

pub async fn get_payables_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    allowed_outlets: &[Uuid],
) -> AppResult<SupplierPayablesSummaryDto> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let r: (i64, i64, Decimal, Decimal, Option<NaiveDate>) = sqlx::query_as(
        "SELECT \
           COUNT(*), \
           COUNT(*) FILTER (WHERE due_date IS NOT NULL AND due_date < $3), \
           COALESCE(SUM(GREATEST(total_amount - paid_amount, 0)), 0), \
           COALESCE(SUM(GREATEST(total_amount - paid_amount, 0)) FILTER (WHERE due_date IS NOT NULL AND due_date < $3), 0), \
           MIN(due_date) FILTER (WHERE due_date IS NOT NULL) \
         FROM purchase_orders \
         WHERE tenant_id=$1 AND deleted_at IS NULL \
           AND payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status) \
           AND (cardinality($2::uuid[]) = 0 OR outlet_id = ANY($2::uuid[]))",
    )
    .bind(tenant_id)
    .bind(allowed_outlets)
    .bind(today)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(SupplierPayablesSummaryDto {
        unpaid_count: r.0,
        overdue_count: r.1,
        total_balance_due: round_scale4(r.2).to_string(),
        overdue_balance_due: round_scale4(r.3).to_string(),
        nearest_due_date: r.4,
    })
}

pub async fn list_payables_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: PayableListFilter<'_>,
) -> AppResult<(Vec<SupplierPayableDto>, i64)> {
    let limit = f.per_page.clamp(1, 100);
    let offset = (f.page.max(1) - 1) * limit;
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM purchase_orders po \
         JOIN suppliers s ON s.id = po.supplier_id \
         WHERE po.tenant_id=$1 AND po.deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR po.outlet_id = ANY($2::uuid[])) \
           AND ($3::bool OR po.payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status)) \
           AND (NOT $4::bool OR (po.payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status) AND po.due_date IS NOT NULL AND po.due_date < $7)) \
           AND ($5::uuid IS NULL OR po.supplier_id = $5) \
           AND ($6::text IS NULL OR po.po_number ILIKE $6 OR s.name ILIKE $6 OR s.code ILIKE $6)",
    )
    .bind(tenant_id).bind(f.allowed_outlets).bind(f.include_settled).bind(f.overdue_only)
    .bind(f.supplier_id).bind(f.search_pat).bind(today)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let rows: Vec<PayableRow> = sqlx::query_as(
        "SELECT po.id, po.po_number, po.outlet_id, o.name, po.supplier_id, s.code, s.name, \
                s.contact_name, s.phone, s.address, s.default_payment_terms_days, \
                po.purchase_date, po.due_date, po.payment_status::text, \
                po.total_amount, po.paid_amount \
         FROM purchase_orders po \
         JOIN outlets o ON o.id = po.outlet_id \
         JOIN suppliers s ON s.id = po.supplier_id \
         WHERE po.tenant_id=$1 AND po.deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR po.outlet_id = ANY($2::uuid[])) \
           AND ($3::bool OR po.payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status)) \
           AND (NOT $4::bool OR (po.payment_status IN ('TEMPO'::purchase_payment_status, 'PARTIAL'::purchase_payment_status) AND po.due_date IS NOT NULL AND po.due_date < $7)) \
           AND ($5::uuid IS NULL OR po.supplier_id = $5) \
           AND ($6::text IS NULL OR po.po_number ILIKE $6 OR s.name ILIKE $6 OR s.code ILIKE $6) \
         ORDER BY po.due_date ASC NULLS LAST, po.purchase_date DESC \
         LIMIT $8 OFFSET $9",
    )
    .bind(tenant_id).bind(f.allowed_outlets).bind(f.include_settled).bind(f.overdue_only)
    .bind(f.supplier_id).bind(f.search_pat).bind(today).bind(limit).bind(offset)
    .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let po_ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    let (mut counts, mut previews) = fetch_po_previews_batch(tx, tenant_id, &po_ids).await?;

    let items = rows
        .into_iter()
        .map(|r| {
            let balance_due = round_scale4((r.14 - r.15).max(Decimal::ZERO));
            let is_overdue = balance_due > Decimal::ZERO && r.12.is_some_and(|d| d < today);
            let cnt = counts.remove(&r.0).unwrap_or(0);
            let prev = previews.remove(&r.0).unwrap_or_default();
            SupplierPayableDto {
                purchase_order_id: r.0, po_number: r.1, outlet_id: r.2, outlet_name: r.3,
                supplier_id: r.4, supplier_code: r.5, supplier_name: r.6,
                supplier_contact_name: r.7, supplier_phone: r.8, supplier_address: r.9,
                supplier_terms_days: r.10, purchase_date: r.11, due_date: r.12,
                payment_status: r.13, total_amount: r.14, paid_amount: r.15,
                balance_due, is_overdue, item_count: cnt, items_preview: prev,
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
    let po: Option<(Decimal, Decimal, String)> = sqlx::query_as(
        "SELECT total_amount, paid_amount, payment_status::text \
         FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(purchase_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((tot, paid, pstatus)) = po else {
        return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
    };
    let rem = round_scale4((tot - paid).max(Decimal::ZERO));

    let rows: Vec<SupplierPaymentRow> = sqlx::query_as(
        "SELECT sp.id, sp.purchase_order_id, sp.payment_method_id, pm.name, sp.amount, sp.paid_at, sp.proof_asset_id, sp.notes, sp.idempotency_key \
         FROM supplier_payments sp \
         LEFT JOIN payment_methods pm ON pm.id = sp.payment_method_id \
         WHERE sp.tenant_id=$1 AND sp.purchase_order_id=$2 \
         ORDER BY sp.paid_at DESC, sp.created_at DESC",
    )
    .bind(tenant_id).bind(purchase_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| SupplierPaymentDto {
            id: r.0, purchase_order_id: r.1, payment_method_id: r.2,
            payment_method_name: r.3, amount: r.4, paid_at: r.5,
            proof_asset_id: r.6, notes: r.7, idempotency_key: r.8,
            resulting_payment_status: pstatus.clone(), remaining_balance: rem,
        })
        .collect())
}

/// Records an idempotent supplier payment (`PRD-F-31`), locks `purchase_orders` (`FOR UPDATE`),
/// validates active payment method and `private_assets` ownership, blocks overpayment,
/// and posts `BISNIS`/`OUT`/`SUPPLIER_PAYMENT` to `cash_ledger_entries`.
pub async fn record_supplier_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    purchase_id: Uuid,
    idem_key: &str,
    req: &RecordSupplierPaymentRequest,
) -> AppResult<(SupplierPaymentDto, bool)> {
    if req.amount <= Decimal::ZERO {
        return Err(AppError::validation(
            "amount",
            "Nominal pembayaran hutang supplier harus lebih besar dari 0",
        ));
    }

    let existing: Option<SupplierPaymentRow> = sqlx::query_as(
        "SELECT sp.id, sp.purchase_order_id, sp.payment_method_id, pm.name, sp.amount, sp.paid_at, sp.proof_asset_id, sp.notes, sp.idempotency_key \
         FROM supplier_payments sp \
         LEFT JOIN payment_methods pm ON pm.id = sp.payment_method_id \
         WHERE sp.tenant_id=$1 AND sp.idempotency_key=$2 LIMIT 1",
    )
    .bind(tenant_id).bind(idem_key).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if let Some(ex) = existing {
        let (tot, paid, pstatus): (Decimal, Decimal, String) = sqlx::query_as(
            "SELECT total_amount, paid_amount, payment_status::text FROM purchase_orders WHERE id=$1 AND tenant_id=$2",
        )
        .bind(ex.1).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
        return Ok((
            SupplierPaymentDto {
                id: ex.0, purchase_order_id: ex.1, payment_method_id: ex.2,
                payment_method_name: ex.3, amount: ex.4, paid_at: ex.5,
                proof_asset_id: ex.6, notes: ex.7, idempotency_key: ex.8,
                resulting_payment_status: pstatus,
                remaining_balance: round_scale4((tot - paid).max(Decimal::ZERO)),
            },
            false,
        ));
    }

    let po: Option<(Uuid, String, Decimal, Decimal, String)> = sqlx::query_as(
        "SELECT outlet_id, po_number, total_amount, paid_amount, payment_status::text \
         FROM purchase_orders WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(purchase_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((outlet_id, po_number, total_amount, paid_amount, cur_status)) = po else {
        return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
    };
    if cur_status == "LUNAS" {
        return Err(AppError::Conflict("Pembelian sudah berstatus LUNAS".to_owned()));
    }

    let pm_name = assert_active_payment_method_in_tx(tx, tenant_id, req.payment_method_id).await?;
    if let Some(asset_id) = req.proof_asset_id {
        assert_private_asset_owned_in_tx(tx, tenant_id, asset_id).await?;
    }

    let balance_due = round_scale4(total_amount - paid_amount);
    let pay_amt = round_scale4(req.amount);
    if pay_amt > balance_due {
        return Err(AppError::validation(
            "amount",
            "Nominal pembayaran melebihi sisa hutang supplier",
        ));
    }

    let new_paid = round_scale4(paid_amount + pay_amt);
    let new_rem = round_scale4((total_amount - new_paid).max(Decimal::ZERO));
    let next_status = if new_rem == Decimal::ZERO { "LUNAS" } else { "PARTIAL" };
    let paid_at = req.paid_at.unwrap_or_else(Utc::now);
    let pay_id = Uuid::now_v7();
    let clean_notes = clean_optional_note(req.notes.as_deref());
    let ledger_notes = clean_notes
        .clone()
        .unwrap_or_else(|| format!("Pembayaran hutang supplier {po_number}"));

    sqlx::query(
        "INSERT INTO supplier_payments \
            (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, idempotency_key, proof_asset_id, notes, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(pay_id).bind(tenant_id).bind(purchase_id).bind(req.payment_method_id)
    .bind(pay_amt).bind(paid_at).bind(idem_key).bind(req.proof_asset_id)
    .bind(&clean_notes).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "UPDATE purchase_orders SET paid_amount=$3, payment_status=$4::purchase_payment_status, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(purchase_id).bind(tenant_id).bind(new_paid).bind(next_status)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO cash_ledger_entries \
            (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, \
             occurred_at, ref_table, ref_id, notes, idempotency_key) \
         VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,\
                 'SUPPLIER_PAYMENT'::cash_entry_kind,$4,$5,'supplier_payments',$6,$7,$8) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(outlet_id).bind(pay_amt).bind(paid_at)
    .bind(pay_id).bind(ledger_notes).bind(format!("{idem_key}:cash"))
    .execute(&mut **tx).await.map_err(map_db_err)?;

    Ok((
        SupplierPaymentDto {
            id: pay_id, purchase_order_id: purchase_id, payment_method_id: req.payment_method_id,
            payment_method_name: Some(pm_name), amount: pay_amt, paid_at,
            proof_asset_id: req.proof_asset_id, notes: clean_notes,
            idempotency_key: idem_key.to_owned(),
            resulting_payment_status: next_status.to_owned(),
            remaining_balance: new_rem,
        },
        true,
    ))
}
