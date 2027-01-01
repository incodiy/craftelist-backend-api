//! Transactional AR B2B write operations (`Enh-27`): create invoice, record idempotent
//! `AR_PAYMENT` with `cash_ledger_entries` + optional GL auto-post, append-only reversal,
//! write-off, unique invoice check, and signed proof URL lookup.

use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::{round_scale4, validate_reversal_reason, validate_settlement_amount};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::gl_journal_service::{post_mapped_event_journal_in_tx, MappedEventJournalInput};
use crate::services::inventory_common::{
    advisory_xact_lock_idem, assert_active_payment_method_in_tx,
    assert_private_asset_owned_kind_in_tx, clean_optional_note,
};
use crate::services::payable_ops_service::{
    compute_payment_payload_hash, fetch_actor_names, tenant_has_finance_full_gl_in_tx,
    validate_payment_date_in_tx,
};
use crate::services::receivable_service::{ReceivableDetailDto, ReceivablePaymentDto};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateArInvoiceRequest {
    pub customer_id: Uuid,
    pub outlet_id: Option<Uuid>,
    pub order_id: Option<Uuid>,
    pub invoice_no: String,
    pub due_date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RecordReceivablePaymentRequest {
    pub payment_method_id: Uuid,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub paid_at: Option<DateTime<Utc>>,
    pub proof_asset_id: Option<Uuid>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct WriteOffReceivableRequest {
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct InvoiceNoCheckDto {
    pub invoice_no: String,
    pub is_available: bool,
    pub suggested_invoice_no: String,
}

pub async fn enrich_receivable_detail_actors(
    pool: &sqlx::PgPool,
    detail: &mut ReceivableDetailDto,
) -> AppResult<()> {
    let mut set: HashSet<Uuid> = detail.payments.iter().filter_map(|p| p.created_by_user_id).collect();
    if let Some(uid) = detail.receivable.created_by_user_id {
        set.insert(uid);
    }
    let names = fetch_actor_names(pool, set.into_iter().collect()).await?;
    if let Some(uid) = detail.receivable.created_by_user_id {
        detail.receivable.created_by_name = names.get(&uid).cloned();
    }
    for p in &mut detail.payments {
        if let Some(uid) = p.created_by_user_id {
            p.created_by_name = names.get(&uid).cloned();
        }
    }
    Ok(())
}

pub async fn check_receivable_invoice_no_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    raw_no: &str,
    today: NaiveDate,
) -> AppResult<InvoiceNoCheckDto> {
    let candidate = raw_no.trim().to_ascii_uppercase();
    let is_available = if candidate.is_empty() {
        false
    } else {
        !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM customer_receivables WHERE tenant_id=$1 AND UPPER(invoice_no)=UPPER($2))",
        )
        .bind(tenant_id).bind(&candidate).fetch_one(&mut **tx).await.map_err(map_db_err)?
    };
    let prefix = format!("INV-B2B-{}-", today.format("%Y%m"));
    let seq: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) + 1 FROM customer_receivables WHERE tenant_id=$1 AND invoice_no LIKE $2",
    )
    .bind(tenant_id).bind(format!("{prefix}%")).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    let suggested = format!("{prefix}{:03}", seq.0.max(1));
    Ok(InvoiceNoCheckDto {
        invoice_no: candidate,
        is_available,
        suggested_invoice_no: suggested,
    })
}

pub async fn create_ar_invoice_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreateArInvoiceRequest,
) -> AppResult<Uuid> {
    let inv_no = req.invoice_no.trim().to_ascii_uppercase();
    if inv_no.is_empty() || inv_no.len() > 80 {
        return Err(AppError::validation("invoice_no", "Nomor invoice wajib 1–80 karakter"));
    }
    if req.total_amount <= Decimal::ZERO {
        return Err(AppError::validation("total_amount", "Nominal piutang wajib lebih besar dari 0"));
    }
    let cust_ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM tenant_customers WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(req.customer_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if cust_ok.is_none() {
        return Err(AppError::NotFound("Pelanggan B2B tidak ditemukan pada tenant ini".to_owned()));
    }
    if let Some(oid) = req.outlet_id {
        let out_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(oid).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if out_ok.is_none() {
            return Err(AppError::NotFound("Cabang tidak ditemukan pada tenant ini".to_owned()));
        }
    }
    if let Some(ord_id) = req.order_id {
        let ord_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM orders WHERE id=$1 AND tenant_id=$2",
        )
        .bind(ord_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if ord_ok.is_none() {
            return Err(AppError::NotFound("Pesanan referensi tidak ditemukan".to_owned()));
        }
    }
    let clean_notes = clean_optional_note(req.notes.as_deref());
    let amt = round_scale4(req.total_amount);
    let id = Uuid::now_v7();

    sqlx::query(
        "INSERT INTO customer_receivables \
            (id, tenant_id, outlet_id, customer_id, order_id, invoice_no, due_date, total_amount, paid_amount, status, notes, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,0,'OPEN'::receivable_status,$9,$10)",
    )
    .bind(id).bind(tenant_id).bind(req.outlet_id).bind(req.customer_id).bind(req.order_id)
    .bind(&inv_no).bind(req.due_date).bind(amt).bind(&clean_notes).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    if tenant_has_finance_full_gl_in_tx(tx, tenant_id).await? {
        let _ = post_mapped_event_journal_in_tx(
            tx,
            tenant_id,
            MappedEventJournalInput {
                actor_user_id,
                event_type: "ar_invoice",
                entry_date: Utc::now().date_naive(),
                amount: amt,
                description: &format!("Piutang B2B {inv_no}"),
                idempotency_key: &format!("ar-inv-je-{id}"),
            },
        ).await?;
    }

    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'AR_INVOICE_CREATE','customer_receivables',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(id)
    .bind(json!({ "invoice_no": inv_no, "total_amount": amt.to_string(), "due_date": req.due_date.to_string() }))
    .execute(&mut **tx).await.map_err(map_db_err)?;

    Ok(id)
}

pub async fn record_receivable_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    receivable_id: Uuid,
    idem_key: &str,
    req: &RecordReceivablePaymentRequest,
) -> AppResult<(ReceivablePaymentDto, bool)> {
    if req.amount <= Decimal::ZERO {
        return Err(AppError::validation("amount", "Nominal pembayaran piutang harus > 0"));
    }
    advisory_xact_lock_idem(tx, tenant_id, "ar_pay", idem_key).await?;

    let clean_notes = clean_optional_note(req.notes.as_deref());
    let amt_norm = round_scale4(req.amount);
    let payload_hash = compute_payment_payload_hash(&[
        &receivable_id.to_string(),
        &req.payment_method_id.to_string(),
        &amt_norm.to_string(),
        req.proof_asset_id.map(|u| u.to_string()).as_deref().unwrap_or(""),
        clean_notes.as_deref().unwrap_or(""),
    ]);

    type ExRow = (Uuid, Uuid, Uuid, Option<String>, Decimal, DateTime<Utc>, Option<Uuid>, Option<String>, String, Option<String>, Option<Uuid>);
    let existing: Option<ExRow> = sqlx::query_as(
        "SELECT rp.id, rp.receivable_id, rp.payment_method_id, pm.name, rp.amount, rp.paid_at, \
                rp.proof_asset_id, rp.notes, rp.idempotency_key, rp.payload_hash, rp.created_by_user_id \
         FROM receivable_payments rp \
         LEFT JOIN payment_methods pm ON pm.id=rp.payment_method_id \
         WHERE rp.tenant_id=$1 AND rp.idempotency_key=$2 LIMIT 1",
    )
    .bind(tenant_id).bind(idem_key).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if let Some(ex) = existing {
        if let Some(ref saved) = ex.9 {
            if saved != &payload_hash {
                return Err(AppError::Conflict("Idempotency-Key sudah dipakai untuk payload pembayaran berbeda".to_owned()));
            }
        }
        let (tot, paid, st): (Decimal, Decimal, String) = sqlx::query_as(
            "SELECT total_amount, paid_amount, status::text FROM customer_receivables WHERE id=$1 AND tenant_id=$2",
        )
        .bind(ex.1).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
        return Ok((ReceivablePaymentDto {
            id: ex.0, receivable_id: ex.1, payment_method_id: ex.2, payment_method_name: ex.3,
            amount: ex.4, paid_at: ex.5, proof_asset_id: ex.6, notes: ex.7, idempotency_key: ex.8,
            is_reversal: false, reversal_of_id: None, reversed_by_id: None, reversal_reason: None,
            created_by_user_id: ex.10, created_by_name: None, cumulative_paid_after: paid,
            resulting_status: st, remaining_balance: round_scale4((tot - paid).max(Decimal::ZERO)),
        }, false));
    }

    let row: Option<(Option<Uuid>, String, Decimal, Decimal, String)> = sqlx::query_as(
        "SELECT outlet_id, invoice_no, total_amount, paid_amount, status::text \
         FROM customer_receivables WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(receivable_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((outlet_id, invoice_no, total, paid, status)) = row else {
        return Err(AppError::NotFound("Piutang tidak ditemukan".to_owned()));
    };
    if status == "PAID" || status == "WRITTEN_OFF" {
        return Err(AppError::Conflict(format!("Piutang berstatus {status} tidak dapat dibayar")));
    }

    let pm_name = assert_active_payment_method_in_tx(tx, tenant_id, req.payment_method_id).await?;
    if let Some(aid) = req.proof_asset_id {
        assert_private_asset_owned_kind_in_tx(tx, tenant_id, aid, "PAYMENT_PROOF").await?;
    }
    let rem_before = round_scale4(total - paid);
    let pay_amt = validate_settlement_amount(req.amount, rem_before)
        .map_err(|e| AppError::validation("amount", e.to_string()))?;
    let paid_at = validate_payment_date_in_tx(tx, tenant_id, req.paid_at).await?;
    let pay_id = Uuid::now_v7();
    let ledger_notes = clean_notes.clone().unwrap_or_else(|| format!("Pelunasan piutang B2B {invoice_no}"));

    sqlx::query(
        "INSERT INTO receivable_payments \
            (id, tenant_id, receivable_id, payment_method_id, amount, paid_at, proof_asset_id, notes, idempotency_key, payload_hash, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(pay_id).bind(tenant_id).bind(receivable_id).bind(req.payment_method_id)
    .bind(pay_amt).bind(paid_at).bind(req.proof_asset_id).bind(&clean_notes)
    .bind(idem_key).bind(&payload_hash).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    let new_paid = round_scale4(paid + pay_amt);
    let new_rem = round_scale4((total - new_paid).max(Decimal::ZERO));
    let next_status = if new_rem == Decimal::ZERO { "PAID" } else { "PARTIAL" };

    sqlx::query(
        "UPDATE customer_receivables SET paid_amount=$3, status=$4::receivable_status, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(receivable_id).bind(tenant_id).bind(new_paid).bind(next_status)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO cash_ledger_entries \
            (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, \
             occurred_at, ref_table, ref_id, notes, idempotency_key, created_by_user_id) \
         VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'IN'::cash_direction,\
                 'AR_PAYMENT'::cash_entry_kind,$4,$5,'receivable_payments',$6,$7,$8,$9)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(outlet_id).bind(pay_amt).bind(paid_at)
    .bind(pay_id).bind(&ledger_notes).bind(format!("{idem_key}:cash")).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    if tenant_has_finance_full_gl_in_tx(tx, tenant_id).await? {
        let _ = post_mapped_event_journal_in_tx(
            tx, tenant_id,
            MappedEventJournalInput {
                actor_user_id, event_type: "ar_payment", entry_date: paid_at.date_naive(),
                amount: pay_amt, description: &ledger_notes, idempotency_key: &format!("ar-pay-je-{idem_key}"),
            },
        ).await?;
    }

    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'AR_PAYMENT_CREATE','receivable_payments',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(pay_id)
    .bind(json!({ "invoice_no": invoice_no, "amount": pay_amt.to_string(), "next_status": next_status }))
    .execute(&mut **tx).await.map_err(map_db_err)?;

    Ok((ReceivablePaymentDto {
        id: pay_id, receivable_id, payment_method_id: req.payment_method_id,
        payment_method_name: Some(pm_name), amount: pay_amt, paid_at,
        proof_asset_id: req.proof_asset_id, notes: clean_notes,
        idempotency_key: idem_key.to_owned(), is_reversal: false,
        reversal_of_id: None, reversed_by_id: None, reversal_reason: None,
        created_by_user_id: Some(actor_user_id), created_by_name: None,
        cumulative_paid_after: new_paid, resulting_status: next_status.to_owned(),
        remaining_balance: new_rem,
    }, true))
}

pub async fn reverse_receivable_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    receivable_id: Uuid,
    payment_id: Uuid,
    raw_reason: &str,
) -> AppResult<ReceivablePaymentDto> {
    let reason = validate_reversal_reason(raw_reason).map_err(|e| AppError::validation("reason", e.to_string()))?;
    let clean_reason = ammonia::clean(&reason);
    advisory_xact_lock_idem(tx, tenant_id, "ar_pay_rev", &payment_id.to_string()).await?;

    let rec: Option<(Option<Uuid>, String, Decimal, Decimal, String)> = sqlx::query_as(
        "SELECT outlet_id, invoice_no, total_amount, paid_amount, status::text FROM customer_receivables \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(receivable_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((outlet_id, invoice_no, total, cur_paid, cur_status)) = rec else {
        return Err(AppError::NotFound("Piutang tidak ditemukan".to_owned()));
    };
    if cur_status == "WRITTEN_OFF" {
        return Err(AppError::Conflict("Piutang yang sudah dihapusbukukan tidak dapat dibalik pembayarannya".to_owned()));
    }

    type OrigRow = (Uuid, Uuid, Option<String>, Decimal, Option<Uuid>, Option<Uuid>);
    let orig: Option<OrigRow> = sqlx::query_as(
        "SELECT rp.id, rp.payment_method_id, pm.name, rp.amount, rp.reversal_of_id, rev.id \
         FROM receivable_payments rp \
         LEFT JOIN payment_methods pm ON pm.id=rp.payment_method_id \
         LEFT JOIN receivable_payments rev ON rev.reversal_of_id=rp.id AND rev.tenant_id=rp.tenant_id \
         WHERE rp.id=$1 AND rp.receivable_id=$2 AND rp.tenant_id=$3",
    )
    .bind(payment_id).bind(receivable_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((_, pm_id, pm_name, orig_amt, orig_rev_of, already_rev_by)) = orig else {
        return Err(AppError::NotFound("Riwayat pembayaran piutang tidak ditemukan".to_owned()));
    };
    if orig_rev_of.is_some() { return Err(AppError::Conflict("Entri pembalik tidak dapat dibalik ulang".to_owned())); }
    if already_rev_by.is_some() { return Err(AppError::Conflict("Pembayaran ini sudah pernah dibalik".to_owned())); }

    let rev_amt = -round_scale4(orig_amt);
    let rev_id = Uuid::now_v7();
    let now = Utc::now();
    let rev_idem = format!("ar-rev-{payment_id}");
    let notes = format!("Pembalikan pelunasan piutang {invoice_no}: {clean_reason}");

    sqlx::query(
        "INSERT INTO receivable_payments (id, tenant_id, receivable_id, payment_method_id, amount, paid_at, idempotency_key, notes, reversal_of_id, reversal_reason, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(rev_id).bind(tenant_id).bind(receivable_id).bind(pm_id).bind(rev_amt)
    .bind(now).bind(&rev_idem).bind(&notes).bind(payment_id).bind(&clean_reason).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    let orig_cash_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM cash_ledger_entries WHERE tenant_id=$1 AND ref_table='receivable_payments' AND ref_id=$2 AND reversal_of_id IS NULL LIMIT 1",
    )
    .bind(tenant_id).bind(payment_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO cash_ledger_entries (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, ref_table, ref_id, notes, idempotency_key, reversal_of_id, reversal_reason, created_by_user_id) \
         VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,'AR_PAYMENT'::cash_entry_kind,$4,$5,'receivable_payments',$6,$7,$8,$9,$10,$11)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(outlet_id).bind(orig_amt).bind(now)
    .bind(rev_id).bind(&notes).bind(format!("{rev_idem}:cash"))
    .bind(orig_cash_id).bind(&clean_reason).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    let new_paid = round_scale4((cur_paid - orig_amt).max(Decimal::ZERO));
    let new_rem = round_scale4((total - new_paid).max(Decimal::ZERO));
    let next_status = if new_paid == Decimal::ZERO { "OPEN" } else if new_rem == Decimal::ZERO { "PAID" } else { "PARTIAL" };
    sqlx::query("UPDATE customer_receivables SET paid_amount=$3, status=$4::receivable_status, updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
        .bind(receivable_id).bind(tenant_id).bind(new_paid).bind(next_status)
        .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'AR_PAYMENT_REVERSE','receivable_payments',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(rev_id)
    .bind(json!({ "invoice_no": invoice_no, "reversed_id": payment_id, "reason": clean_reason }))
    .execute(&mut **tx).await.map_err(map_db_err)?;

    Ok(ReceivablePaymentDto {
        id: rev_id, receivable_id, payment_method_id: pm_id, payment_method_name: pm_name,
        amount: rev_amt, paid_at: now, proof_asset_id: None, notes: Some(notes),
        idempotency_key: rev_idem, is_reversal: true, reversal_of_id: Some(payment_id),
        reversed_by_id: None, reversal_reason: Some(clean_reason),
        created_by_user_id: Some(actor_user_id), created_by_name: None,
        cumulative_paid_after: new_paid, resulting_status: next_status.to_owned(),
        remaining_balance: new_rem,
    })
}

pub async fn write_off_receivable_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    receivable_id: Uuid,
    raw_reason: &str,
) -> AppResult<()> {
    let reason = validate_reversal_reason(raw_reason).map_err(|e| AppError::validation("reason", e.to_string()))?;
    let clean_reason = ammonia::clean(&reason);
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT status::text, notes FROM customer_receivables WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(receivable_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((status, old_notes)) = row else {
        return Err(AppError::NotFound("Piutang tidak ditemukan".to_owned()));
    };
    if status == "PAID" || status == "WRITTEN_OFF" {
        return Err(AppError::Conflict(format!("Piutang berstatus {status} tidak dapat dihapusbukukan")));
    }
    let appended = match old_notes.filter(|s| !s.trim().is_empty()) {
        Some(prev) => format!("{prev}\n[HAPUS BUKU]: {clean_reason}"),
        None => format!("[HAPUS BUKU]: {clean_reason}"),
    };
    sqlx::query("UPDATE customer_receivables SET status='WRITTEN_OFF'::receivable_status, notes=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
        .bind(receivable_id).bind(tenant_id).bind(&appended)
        .execute(&mut **tx).await.map_err(map_db_err)?;
    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'AR_WRITE_OFF','customer_receivables',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(receivable_id)
    .bind(json!({ "reason": clean_reason })).execute(&mut **tx).await.map_err(map_db_err)?;
    Ok(())
}

pub async fn get_receivable_payment_proof_asset_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    receivable_id: Uuid,
    payment_id: Uuid,
) -> AppResult<(String, String, Uuid)> {
    let row: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT pa.id, pa.storage_bucket, pa.object_key \
         FROM receivable_payments rp \
         JOIN private_assets pa ON pa.id=rp.proof_asset_id AND pa.tenant_id=rp.tenant_id AND pa.deleted_at IS NULL \
         WHERE rp.id=$1 AND rp.receivable_id=$2 AND rp.tenant_id=$3",
    )
    .bind(payment_id).bind(receivable_id).bind(tenant_id)
    .fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    row.map(|(id, b, k)| (b, k, id))
        .ok_or_else(|| AppError::NotFound("Bukti pembayaran piutang tidak ditemukan".to_owned()))
}
