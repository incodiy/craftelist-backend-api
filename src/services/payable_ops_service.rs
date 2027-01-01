//! Transactional AP write operations (`Enh-27`): DRY supplier payment insert,
//! idempotent settlement with `payload_hash` + `pg_advisory_xact_lock`, append-only reversal,
//! optional double-entry GL posting, audit logs, and signed proof URL lookup.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use craftelist_core::{round_scale4, validate_reversal_reason, validate_settlement_amount};
use rust_decimal::Decimal;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::db::rls_tx::with_auth_tx;
use crate::error::{AppError, AppResult};
use crate::services::gl_journal_service::{post_mapped_event_journal_in_tx, MappedEventJournalInput};
use crate::services::inventory_common::{
    advisory_xact_lock_idem, assert_active_payment_method_in_tx,
    assert_private_asset_owned_kind_in_tx, clean_optional_note,
};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::payable_service::{RecordSupplierPaymentRequest, SupplierPaymentDto};
use crate::services::recipe_hpp_types::map_db_err;

pub(crate) fn compute_payment_payload_hash(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            hasher.update(b"|");
        }
        hasher.update(p.as_bytes());
    }
    hex::encode(hasher.finalize())
}

pub(crate) async fn validate_payment_date_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    paid_at: Option<DateTime<Utc>>,
) -> AppResult<DateTime<Utc>> {
    let Some(ts) = paid_at else {
        return Ok(Utc::now());
    };
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let max_allowed = today + Duration::days(1);
    if ts.date_naive() > max_allowed {
        return Err(AppError::validation(
            "paid_at",
            "Tanggal pembayaran tidak boleh melebihi hari ini",
        ));
    }
    Ok(ts)
}

pub(crate) async fn tenant_has_finance_full_gl_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<bool> {
    let has_full: bool = sqlx::query_scalar(
        "SELECT EXISTS( \
           SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND gl_cutover_status = 'ACTIVE' \
         ) AND EXISTS( \
           SELECT 1 FROM tenant_module_usage WHERE tenant_id = $1 AND module_code = 'finance' AND tier_level = 'FULL' \
         )",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(has_full)
}

pub(crate) async fn fetch_actor_names(
    pool: &sqlx::PgPool,
    ids: Vec<Uuid>,
) -> AppResult<HashMap<Uuid, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String)> = with_auth_tx(pool, move |mut tx| async move {
        let r: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, COALESCE(NULLIF(full_name,''), email) FROM users WHERE id = ANY($1::uuid[])",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok((r, tx))
    })
    .await?;
    Ok(rows.into_iter().collect())
}

pub async fn enrich_supplier_payment_actors(
    pool: &sqlx::PgPool,
    items: &mut [SupplierPaymentDto],
) -> AppResult<()> {
    let set: HashSet<Uuid> = items.iter().filter_map(|x| x.created_by_user_id).collect();
    let names = fetch_actor_names(pool, set.into_iter().collect()).await?;
    for it in items.iter_mut() {
        if let Some(uid) = it.created_by_user_id {
            it.created_by_name = names.get(&uid).cloned();
        }
    }
    Ok(())
}

pub struct SupplierPaymentInsertInput<'a> {
    pub tenant_id: Uuid,
    pub outlet_id: Uuid,
    pub actor_user_id: Uuid,
    pub purchase_id: Uuid,
    pub po_number: &'a str,
    pub payment_method_id: Uuid,
    pub amount: Decimal,
    pub paid_at: DateTime<Utc>,
    pub proof_asset_id: Option<Uuid>,
    pub notes: Option<&'a str>,
    pub idempotency_key: &'a str,
    pub payload_hash: Option<&'a str>,
}

/// Shared DRY writer called by both `record_supplier_payment_in_tx` and `purchase_service.rs`.
pub async fn insert_supplier_payment_and_cash_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    inp: SupplierPaymentInsertInput<'_>,
) -> AppResult<Uuid> {
    let pay_id = Uuid::now_v7();
    let amt = round_scale4(inp.amount);
    let clean_notes = clean_optional_note(inp.notes);
    let ledger_notes = clean_notes
        .clone()
        .unwrap_or_else(|| format!("Pembayaran hutang supplier {}", inp.po_number));

    sqlx::query(
        "INSERT INTO supplier_payments \
            (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, \
             idempotency_key, proof_asset_id, notes, created_by_user_id, payload_hash) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(pay_id).bind(inp.tenant_id).bind(inp.purchase_id).bind(inp.payment_method_id)
    .bind(amt).bind(inp.paid_at).bind(inp.idempotency_key).bind(inp.proof_asset_id)
    .bind(&clean_notes).bind(inp.actor_user_id).bind(inp.payload_hash)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO cash_ledger_entries \
            (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, \
             occurred_at, ref_table, ref_id, notes, idempotency_key, created_by_user_id) \
         VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,\
                 'SUPPLIER_PAYMENT'::cash_entry_kind,$4,$5,'supplier_payments',$6,$7,$8,$9)",
    )
    .bind(Uuid::now_v7()).bind(inp.tenant_id).bind(inp.outlet_id).bind(amt)
    .bind(inp.paid_at).bind(pay_id).bind(&ledger_notes)
    .bind(format!("{}:cash", inp.idempotency_key)).bind(inp.actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    if tenant_has_finance_full_gl_in_tx(tx, inp.tenant_id).await? {
        let _ = post_mapped_event_journal_in_tx(
            tx,
            inp.tenant_id,
            MappedEventJournalInput {
                actor_user_id: inp.actor_user_id,
                event_type: "supplier_payment",
                entry_date: inp.paid_at.date_naive(),
                amount: amt,
                description: &ledger_notes,
                idempotency_key: &format!("ap-pay-je-{}", inp.idempotency_key),
            },
        ).await?;
    }

    Ok(pay_id)
}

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
    advisory_xact_lock_idem(tx, tenant_id, "sup_pay", idem_key).await?;

    let clean_notes = clean_optional_note(req.notes.as_deref());
    let amt_norm = round_scale4(req.amount);
    let payload_hash = compute_payment_payload_hash(&[
        &purchase_id.to_string(),
        &req.payment_method_id.to_string(),
        &amt_norm.to_string(),
        req.proof_asset_id.map(|u| u.to_string()).as_deref().unwrap_or(""),
        clean_notes.as_deref().unwrap_or(""),
    ]);

    type ExistingRow = (Uuid, Uuid, Uuid, Option<String>, Decimal, DateTime<Utc>, Option<Uuid>, Option<String>, String, Option<String>, Option<Uuid>);
    let existing: Option<ExistingRow> = sqlx::query_as(
        "SELECT sp.id, sp.purchase_order_id, sp.payment_method_id, pm.name, sp.amount, sp.paid_at, \
                sp.proof_asset_id, sp.notes, sp.idempotency_key, sp.payload_hash, sp.created_by_user_id \
         FROM supplier_payments sp \
         LEFT JOIN payment_methods pm ON pm.id = sp.payment_method_id \
         WHERE sp.tenant_id=$1 AND sp.idempotency_key=$2 LIMIT 1",
    )
    .bind(tenant_id).bind(idem_key).fetch_optional(&mut **tx).await.map_err(map_db_err)?;

    if let Some(ex) = existing {
        if let Some(ref saved_hash) = ex.9 {
            if saved_hash != &payload_hash {
                return Err(AppError::Conflict(
                    "Idempotency-Key sudah dipakai untuk payload pembayaran berbeda".to_owned(),
                ));
            }
        }
        let (tot, paid, pstatus): (Decimal, Decimal, String) = sqlx::query_as(
            "SELECT total_amount, paid_amount, payment_status::text FROM purchase_orders WHERE id=$1 AND tenant_id=$2",
        )
        .bind(ex.1).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
        return Ok((
            SupplierPaymentDto {
                id: ex.0, purchase_order_id: ex.1, payment_method_id: ex.2,
                payment_method_name: ex.3, amount: ex.4, paid_at: ex.5,
                proof_asset_id: ex.6, notes: ex.7, idempotency_key: ex.8,
                is_reversal: false, reversal_of_id: None, reversed_by_id: None,
                reversal_reason: None, created_by_user_id: ex.10, created_by_name: None,
                cumulative_paid_after: paid, resulting_payment_status: pstatus,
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
        assert_private_asset_owned_kind_in_tx(tx, tenant_id, asset_id, "PAYMENT_PROOF").await?;
    }

    let balance_due = round_scale4(total_amount - paid_amount);
    let pay_amt = validate_settlement_amount(req.amount, balance_due)
        .map_err(|e| AppError::validation("amount", e.to_string()))?;
    let paid_at = validate_payment_date_in_tx(tx, tenant_id, req.paid_at).await?;

    let pay_id = insert_supplier_payment_and_cash_in_tx(
        tx,
        SupplierPaymentInsertInput {
            tenant_id, outlet_id, actor_user_id, purchase_id, po_number: &po_number,
            payment_method_id: req.payment_method_id, amount: pay_amt, paid_at,
            proof_asset_id: req.proof_asset_id, notes: clean_notes.as_deref(),
            idempotency_key: idem_key, payload_hash: Some(&payload_hash),
        },
    ).await?;

    let new_paid = round_scale4(paid_amount + pay_amt);
    let new_rem = round_scale4((total_amount - new_paid).max(Decimal::ZERO));
    let next_status = if new_rem == Decimal::ZERO { "LUNAS" } else { "PARTIAL" };

    sqlx::query(
        "UPDATE purchase_orders SET paid_amount=$3, payment_status=$4::purchase_payment_status, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(purchase_id).bind(tenant_id).bind(new_paid).bind(next_status)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'SUPPLIER_PAYMENT_CREATE','supplier_payments',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(pay_id)
    .bind(json!({ "po_number": po_number, "amount": pay_amt.to_string(), "next_status": next_status }))
    .execute(&mut **tx).await.map_err(map_db_err)?;

    Ok((
        SupplierPaymentDto {
            id: pay_id, purchase_order_id: purchase_id, payment_method_id: req.payment_method_id,
            payment_method_name: Some(pm_name), amount: pay_amt, paid_at,
            proof_asset_id: req.proof_asset_id, notes: clean_notes,
            idempotency_key: idem_key.to_owned(),
            is_reversal: false, reversal_of_id: None, reversed_by_id: None,
            reversal_reason: None, created_by_user_id: Some(actor_user_id), created_by_name: None,
            cumulative_paid_after: new_paid, resulting_payment_status: next_status.to_owned(),
            remaining_balance: new_rem,
        },
        true,
    ))
}

/// Appends an offsetting negative row in `supplier_payments` (never UPDATE/DELETE)
/// and reverses the linked `cash_ledger_entries` row. No `FOR SHARE` (append-only PG role).
pub async fn reverse_supplier_payment_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    purchase_id: Uuid,
    payment_id: Uuid,
    raw_reason: &str,
) -> AppResult<SupplierPaymentDto> {
    let reason = validate_reversal_reason(raw_reason)
        .map_err(|e| AppError::validation("reason", e.to_string()))?;
    let clean_reason = ammonia::clean(&reason);
    advisory_xact_lock_idem(tx, tenant_id, "sup_pay_rev", &payment_id.to_string()).await?;

    let po: Option<(Uuid, String, Decimal, Decimal)> = sqlx::query_as(
        "SELECT outlet_id, po_number, total_amount, paid_amount FROM purchase_orders \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(purchase_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((outlet_id, po_number, total_amount, cur_paid)) = po else {
        return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
    };

    type OrigRow = (Uuid, Uuid, Option<String>, Decimal, Option<Uuid>, Option<Uuid>);
    let orig: Option<OrigRow> = sqlx::query_as(
        "SELECT sp.id, sp.payment_method_id, pm.name, sp.amount, sp.reversal_of_id, rev.id \
         FROM supplier_payments sp \
         LEFT JOIN payment_methods pm ON pm.id = sp.payment_method_id \
         LEFT JOIN supplier_payments rev ON rev.reversal_of_id = sp.id AND rev.tenant_id = sp.tenant_id \
         WHERE sp.id=$1 AND sp.purchase_order_id=$2 AND sp.tenant_id=$3",
    )
    .bind(payment_id).bind(purchase_id).bind(tenant_id)
    .fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((_, pm_id, pm_name, orig_amt, orig_rev_of, already_rev_by)) = orig else {
        return Err(AppError::NotFound("Riwayat pembayaran supplier tidak ditemukan".to_owned()));
    };
    if orig_rev_of.is_some() {
        return Err(AppError::Conflict("Entri pembalik tidak dapat dibalik ulang".to_owned()));
    }
    if already_rev_by.is_some() {
        return Err(AppError::Conflict("Pembayaran ini sudah pernah dibalik".to_owned()));
    }

    let rev_amt = -round_scale4(orig_amt);
    let rev_id = Uuid::now_v7();
    let now = Utc::now();
    let rev_idem = format!("ap-rev-{payment_id}");
    let notes = format!("Pembalikan pembayaran {po_number}: {clean_reason}");

    sqlx::query(
        "INSERT INTO supplier_payments \
            (id, tenant_id, purchase_order_id, payment_method_id, amount, paid_at, \
             idempotency_key, notes, reversal_of_id, reversal_reason, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(rev_id).bind(tenant_id).bind(purchase_id).bind(pm_id).bind(rev_amt)
    .bind(now).bind(&rev_idem).bind(&notes).bind(payment_id).bind(&clean_reason).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    let orig_cash: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM cash_ledger_entries WHERE tenant_id=$1 AND ref_table='supplier_payments' AND ref_id=$2 AND reversal_of_id IS NULL LIMIT 1",
    )
    .bind(tenant_id).bind(payment_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let orig_cash_id = orig_cash.map(|(x,)| x);

    sqlx::query(
        "INSERT INTO cash_ledger_entries \
            (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, \
             occurred_at, ref_table, ref_id, notes, idempotency_key, reversal_of_id, reversal_reason, created_by_user_id) \
         VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'IN'::cash_direction,\
                 'SUPPLIER_PAYMENT'::cash_entry_kind,$4,$5,'supplier_payments',$6,$7,$8,$9,$10,$11)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(outlet_id).bind(orig_amt).bind(now)
    .bind(rev_id).bind(&notes).bind(format!("{rev_idem}:cash"))
    .bind(orig_cash_id).bind(&clean_reason).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    let new_paid = round_scale4((cur_paid - orig_amt).max(Decimal::ZERO));
    let new_rem = round_scale4((total_amount - new_paid).max(Decimal::ZERO));
    let next_status = if new_paid == Decimal::ZERO { "TEMPO" } else if new_rem == Decimal::ZERO { "LUNAS" } else { "PARTIAL" };

    sqlx::query(
        "UPDATE purchase_orders SET paid_amount=$3, payment_status=$4::purchase_payment_status, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(purchase_id).bind(tenant_id).bind(new_paid).bind(next_status)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'SUPPLIER_PAYMENT_REVERSE','supplier_payments',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(rev_id)
    .bind(json!({ "po_number": po_number, "reversed_id": payment_id, "reason": clean_reason, "next_status": next_status }))
    .execute(&mut **tx).await.map_err(map_db_err)?;

    Ok(SupplierPaymentDto {
        id: rev_id, purchase_order_id: purchase_id, payment_method_id: pm_id,
        payment_method_name: pm_name, amount: rev_amt, paid_at: now,
        proof_asset_id: None, notes: Some(notes), idempotency_key: rev_idem,
        is_reversal: true, reversal_of_id: Some(payment_id), reversed_by_id: None,
        reversal_reason: Some(clean_reason), created_by_user_id: Some(actor_user_id),
        created_by_name: None, cumulative_paid_after: new_paid,
        resulting_payment_status: next_status.to_owned(), remaining_balance: new_rem,
    })
}

pub async fn get_supplier_payment_proof_asset_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    purchase_id: Uuid,
    payment_id: Uuid,
) -> AppResult<(String, String, Uuid)> {
    let row: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT pa.id, pa.storage_bucket, pa.object_key \
         FROM supplier_payments sp \
         JOIN private_assets pa ON pa.id = sp.proof_asset_id AND pa.tenant_id = sp.tenant_id AND pa.deleted_at IS NULL \
         WHERE sp.id=$1 AND sp.purchase_order_id=$2 AND sp.tenant_id=$3",
    )
    .bind(payment_id).bind(purchase_id).bind(tenant_id)
    .fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    row.map(|(id, b, k)| (b, k, id))
        .ok_or_else(|| AppError::NotFound("Bukti pembayaran tidak ditemukan".to_owned()))
}
