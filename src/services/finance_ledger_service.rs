//! Cash Ledger query, detail, append-only creation, and reversal service (`PRD-F-13`, `SP-07`, `Enh-26`).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use craftelist_core::{invert_cash_direction, round_scale4, validate_manual_cash_entry};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::db::rls_tx::with_auth_tx;
use crate::error::{AppError, AppResult};
pub use crate::services::finance_ledger_summary::get_cash_ledger_summary_in_tx;
pub use crate::services::finance_ledger_types::*;
use crate::services::recipe_hpp_types::map_db_err;

pub(crate) const CASH_SELECT_COLS: &str = "\
    c.id, c.outlet_id, outl.name AS outlet_name, c.expense_category_id, \
    ec.code AS expense_category_code, ec.name AS expense_category_name, \
    c.allocation::text AS allocation, c.direction::text AS direction, \
    c.entry_kind::text AS entry_kind, c.amount, \
    c.occurred_at, c.created_at, c.ref_table, c.ref_id, c.notes, c.idempotency_key, \
    c.created_by_user_id, c.reversal_of_id, rev.id AS reversed_by_id, \
    c.reversal_reason, c.proof_asset_id";

pub(crate) const CASH_JOINS: &str = "\
    FROM cash_ledger_entries c \
    JOIN tenants t ON t.id = c.tenant_id \
    LEFT JOIN outlets outl ON outl.id = c.outlet_id AND outl.tenant_id = c.tenant_id \
    LEFT JOIN expense_categories ec ON ec.id = c.expense_category_id AND ec.tenant_id = c.tenant_id \
    LEFT JOIN cash_ledger_entries rev ON rev.reversal_of_id = c.id AND rev.tenant_id = c.tenant_id";

pub(crate) const FILTER_WHERE: &str = "\
    c.tenant_id = $1 \
    AND ($2::text IS NULL OR c.allocation::text = $2) \
    AND ($3::text IS NULL OR c.direction::text = $3) \
    AND ($4::text IS NULL OR c.entry_kind::text = $4) \
    AND ($5::uuid IS NULL OR c.outlet_id = $5) \
    AND ($6::uuid IS NULL OR c.expense_category_id = $6) \
    AND ($7::date IS NULL OR (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date >= $7) \
    AND ($8::date IS NULL OR (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date <= $8) \
    AND ($9::text IS NULL OR COALESCE(c.notes,'') ILIKE $9 ESCAPE '\\' OR COALESCE(ec.name,'') ILIKE $9 ESCAPE '\\' OR COALESCE(ec.code,'') ILIKE $9 ESCAPE '\\' OR COALESCE(c.ref_table,'') ILIKE $9 ESCAPE '\\') \
    AND ($10::bool OR (c.reversal_of_id IS NULL AND rev.id IS NULL)) \
    AND (NOT $11::bool OR (c.outlet_id IS NOT NULL AND c.outlet_id = ANY($12::uuid[]))) \
    AND ($13::bool OR c.allocation <> 'PRIBADI'::expense_allocation)";

#[derive(sqlx::FromRow)]
struct CashJoinedRow {
    id: Uuid,
    outlet_id: Option<Uuid>,
    outlet_name: Option<String>,
    expense_category_id: Option<Uuid>,
    expense_category_code: Option<String>,
    expense_category_name: Option<String>,
    allocation: String,
    direction: String,
    entry_kind: String,
    amount: Decimal,
    occurred_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    ref_table: Option<String>,
    ref_id: Option<Uuid>,
    notes: Option<String>,
    idempotency_key: String,
    created_by_user_id: Option<Uuid>,
    reversal_of_id: Option<Uuid>,
    reversed_by_id: Option<Uuid>,
    reversal_reason: Option<String>,
    proof_asset_id: Option<Uuid>,
}

fn map_joined_row(r: CashJoinedRow) -> CashLedgerEntryDto {
    let is_reversed = r.reversed_by_id.is_some();
    CashLedgerEntryDto {
        id: r.id,
        outlet_id: r.outlet_id,
        outlet_name: r.outlet_name,
        expense_category_id: r.expense_category_id,
        expense_category_code: r.expense_category_code,
        expense_category_name: r.expense_category_name,
        allocation: r.allocation,
        direction: r.direction,
        entry_kind: r.entry_kind,
        amount: r.amount,
        occurred_at: r.occurred_at,
        created_at: r.created_at,
        ref_table: r.ref_table,
        ref_id: r.ref_id,
        notes: r.notes,
        idempotency_key: r.idempotency_key,
        created_by_user_id: r.created_by_user_id,
        created_by_name: None,
        reversal_of_id: r.reversal_of_id,
        reversed_by_id: r.reversed_by_id,
        reversal_reason: r.reversal_reason,
        is_reversed,
        proof_asset_id: r.proof_asset_id,
    }
}

/// Resolves creator display names via `with_auth_tx` (zero `users` join inside tenant tx).
pub async fn enrich_cash_actors(pool: &sqlx::PgPool, entries: &mut [CashLedgerEntryDto]) -> AppResult<()> {
    let ids: Vec<Uuid> = entries
        .iter()
        .filter_map(|e| e.created_by_user_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let rows: Vec<(Uuid, String)> = with_auth_tx(pool, move |mut tx| async move {
        let r = sqlx::query_as("SELECT id, full_name FROM users WHERE id = ANY($1)")
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
        Ok((r, tx))
    })
    .await?;
    let map: HashMap<Uuid, String> = rows.into_iter().collect();
    for entry in entries.iter_mut() {
        if let Some(uid) = entry.created_by_user_id {
            entry.created_by_name = map.get(&uid).cloned();
        }
    }
    Ok(())
}

fn check_row_scope(scope: &CashLedgerScope, allocation: &str, outlet_id: Option<Uuid>) -> AppResult<()> {
    if allocation == "PRIBADI" && !scope.allow_pribadi {
        return Err(AppError::Forbidden(
            "Hanya OWNER yang dapat mengakses entri kas PRIBADI".to_owned(),
        ));
    }
    if scope.enforce_outlet_scope {
        let Some(oid) = outlet_id else {
            return Err(AppError::Forbidden(
                "Entri kas tingkat pusat hanya dapat diakses oleh OWNER atau FINANCE_ADMIN".to_owned(),
            ));
        };
        if !scope.allowed_outlet_ids.contains(&oid) {
            return Err(AppError::Forbidden(
                "Akun Anda tidak memiliki akses ke cabang entri kas ini".to_owned(),
            ));
        }
    }
    Ok(())
}

pub async fn list_cash_ledger_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: CashLedgerFilter,
) -> AppResult<(Vec<CashLedgerEntryDto>, i64)> {
    let limit = f.per_page.clamp(1, 100);
    let offset = (f.page.max(1) - 1) * limit;
    let search = f.search.as_deref().filter(|s| !s.trim().is_empty()).map(escape_ilike);

    let count_sql = format!("SELECT COUNT(*) {CASH_JOINS} WHERE {FILTER_WHERE}");
    let (total,): (i64,) = sqlx::query_as(&count_sql)
        .bind(tenant_id).bind(f.allocation.as_deref()).bind(f.direction.as_deref())
        .bind(f.entry_kind.as_deref()).bind(f.outlet_id).bind(f.expense_category_id)
        .bind(f.date_from).bind(f.date_to).bind(search.as_deref()).bind(f.include_reversed)
        .bind(f.scope.enforce_outlet_scope).bind(&f.scope.allowed_outlet_ids)
        .bind(f.scope.allow_pribadi)
        .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let list_sql = format!(
        "SELECT {CASH_SELECT_COLS} {CASH_JOINS} WHERE {FILTER_WHERE} \
         ORDER BY c.occurred_at DESC, c.created_at DESC LIMIT $14 OFFSET $15"
    );
    let rows: Vec<CashJoinedRow> = sqlx::query_as(&list_sql)
        .bind(tenant_id).bind(f.allocation.as_deref()).bind(f.direction.as_deref())
        .bind(f.entry_kind.as_deref()).bind(f.outlet_id).bind(f.expense_category_id)
        .bind(f.date_from).bind(f.date_to).bind(search.as_deref()).bind(f.include_reversed)
        .bind(f.scope.enforce_outlet_scope).bind(&f.scope.allowed_outlet_ids)
        .bind(f.scope.allow_pribadi).bind(limit).bind(offset)
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok((rows.into_iter().map(map_joined_row).collect(), total))
}

pub async fn get_cash_ledger_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    entry_id: Uuid,
    scope: &CashLedgerScope,
) -> AppResult<CashLedgerEntryDto> {
    let sql = format!("SELECT {CASH_SELECT_COLS} {CASH_JOINS} WHERE c.tenant_id = $1 AND c.id = $2 LIMIT 1");
    let row: Option<CashJoinedRow> = sqlx::query_as(&sql)
        .bind(tenant_id).bind(entry_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let row = row.ok_or_else(|| AppError::NotFound("Entri buku kas tidak ditemukan".to_owned()))?;
    check_row_scope(scope, &row.allocation, row.outlet_id)?;
    Ok(map_joined_row(row))
}

pub async fn create_cash_ledger_entry_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    idem_key: &str,
    req: &CreateCashLedgerRequest,
) -> AppResult<(CashLedgerEntryDto, bool)> {
    let allocation = validate_allocation(&req.allocation)?;
    let direction = validate_direction(&req.direction)?;
    let entry_kind = validate_entry_kind(&req.entry_kind)?;
    let rounded_amt = round_scale4(req.amount);

    validate_manual_cash_entry(allocation, direction, entry_kind, rounded_amt)
        .map_err(|e| AppError::validation("cash_ledger", e.to_string()))?;

    let clean_notes = req.notes.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ammonia::clean);
    let payload_hash = compute_cash_payload_hash(
        req, allocation, direction, entry_kind, rounded_amt, clean_notes.as_deref(),
    );

    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("cash:{tenant_id}:{idem_key}"))
        .execute(&mut **tx).await.map_err(map_db_err)?;

    let existing: Option<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, payload_hash FROM cash_ledger_entries WHERE tenant_id=$1 AND idempotency_key=$2 LIMIT 1",
    )
    .bind(tenant_id).bind(idem_key).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if let Some((existing_id, existing_hash)) = existing {
        if existing_hash.as_deref().is_some_and(|h| h != payload_hash) {
            return Err(AppError::Conflict(
                "Idempotency-Key sudah dipakai dengan isi transaksi berbeda".to_owned(),
            ));
        }
        let dto = get_cash_ledger_detail_in_tx(tx, tenant_id, existing_id, &CashLedgerScope { allow_pribadi: true, ..Default::default() }).await?;
        return Ok((dto, false));
    }

    validate_entry_references_in_tx(tx, tenant_id, allocation, req).await?;

    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO cash_ledger_entries \
            (id, tenant_id, outlet_id, expense_category_id, allocation, direction, \
             entry_kind, amount, occurred_at, notes, idempotency_key, created_by_user_id, payload_hash, proof_asset_id) \
         VALUES ($1,$2,$3,$4,$5::expense_allocation,$6::cash_direction,$7::cash_entry_kind,\
                 $8,$9,$10,$11,$12,$13,$14)",
    )
    .bind(id).bind(tenant_id).bind(req.outlet_id).bind(req.expense_category_id)
    .bind(allocation).bind(direction).bind(entry_kind).bind(rounded_amt)
    .bind(req.occurred_at).bind(clean_notes.as_deref()).bind(idem_key)
    .bind(actor_user_id).bind(&payload_hash).bind(req.proof_asset_id)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    write_cash_audit(tx, tenant_id, actor_user_id, "CASH_LEDGER_CREATE", id, json!({
        "allocation": allocation, "direction": direction, "entry_kind": entry_kind, "amount": rounded_amt.to_string(),
    })).await?;

    if allocation == "BISNIS" {
        let gl_evt = match entry_kind {
            "OWNER_DRAW" => Some("owner_draw_prive"),
            "CAPITAL_INJECTION" => Some("owner_capital_deposit"),
            _ => None,
        };
        if let Some(evt) = gl_evt {
            use crate::services::gl_journal_service::{post_mapped_event_journal_with_outlet_in_tx, MappedEventJournalInput};
            let _ = post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, req.outlet_id, MappedEventJournalInput {
                actor_user_id, event_type: evt, entry_date: req.occurred_at.date_naive(),
                amount: rounded_amt, description: &format!("Buku Kas {entry_kind}: {}", clean_notes.as_deref().unwrap_or("-")),
                idempotency_key: &format!("cash-gl-{id}"),
            }).await?;
        }
    }

    let dto = get_cash_ledger_detail_in_tx(tx, tenant_id, id, &CashLedgerScope { allow_pribadi: true, ..Default::default() }).await?;
    Ok((dto, true))
}

async fn validate_entry_references_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    allocation: &str,
    req: &CreateCashLedgerRequest,
) -> AppResult<()> {
    if let Some(oid) = req.outlet_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(oid).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }
    }
    if let Some(cat_id) = req.expense_category_id {
        let cat: Option<(String,)> = sqlx::query_as(
            "SELECT default_allocation::text FROM expense_categories WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(cat_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        let Some((cat_alloc,)) = cat else {
            return Err(AppError::NotFound("Kategori biaya tidak ditemukan".to_owned()));
        };
        if cat_alloc != allocation {
            return Err(AppError::validation(
                "expense_category_id",
                format!("Kategori biaya berlabel {cat_alloc} tidak cocok dengan alokasi {allocation}"),
            ));
        }
    }
    if let Some(asset_id) = req.proof_asset_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM private_assets WHERE id=$1 AND tenant_id=$2 AND asset_kind='CASH_RECEIPT'::private_asset_kind AND deleted_at IS NULL",
        )
        .bind(asset_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if ok.is_none() {
            return Err(AppError::validation(
                "proof_asset_id",
                "Bukti struk privat tidak ditemukan atau bukan berjenis CASH_RECEIPT",
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn reverse_cash_ledger_entry_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    entry_id: Uuid,
    idem_key: &str,
    req: &ReverseCashLedgerRequest,
    scope: &CashLedgerScope,
) -> AppResult<(CashLedgerEntryDto, bool)> {
    let reason = ammonia::clean(req.reason.trim());
    if reason.len() < 3 || reason.len() > 500 {
        return Err(AppError::validation("reason", "Alasan pembalikan wajib 3–500 karakter"));
    }

    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("cash-rev:{tenant_id}:{entry_id}"))
        .execute(&mut **tx).await.map_err(map_db_err)?;

    if let Some((eid,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM cash_ledger_entries WHERE tenant_id=$1 AND idempotency_key=$2 LIMIT 1",
    )
    .bind(tenant_id).bind(idem_key).fetch_optional(&mut **tx).await.map_err(map_db_err)?
    {
        return Ok((get_cash_ledger_detail_in_tx(tx, tenant_id, eid, scope).await?, false));
    }

    type OrigRow = (Uuid, Option<Uuid>, Option<Uuid>, String, String, String, Decimal, Option<String>, Option<Uuid>, Option<String>);
    let orig: Option<OrigRow> = sqlx::query_as(
        "SELECT id, outlet_id, expense_category_id, allocation::text, direction::text, entry_kind::text, \
                amount, ref_table, reversal_of_id, notes \
         FROM cash_ledger_entries WHERE tenant_id=$1 AND id=$2",
    )
    .bind(tenant_id).bind(entry_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let (oid, outlet_id, cat_id, alloc, dir, kind, amt, ref_table, rev_of, orig_notes) =
        orig.ok_or_else(|| AppError::NotFound("Entri buku kas tidak ditemukan".to_owned()))?;
    check_row_scope(scope, &alloc, outlet_id)?;

    if rev_of.is_some() {
        return Err(AppError::Conflict("Entri pembalik tidak dapat dibalik ulang".to_owned()));
    }
    if ref_table.is_some() {
        return Err(AppError::Conflict(
            "Entri otomatis dari modul lain harus dikoreksi dari modul sumbernya".to_owned(),
        ));
    }
    let already: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM cash_ledger_entries WHERE tenant_id=$1 AND reversal_of_id=$2 LIMIT 1",
    )
    .bind(tenant_id).bind(oid).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if already.is_some() {
        return Err(AppError::Conflict("Entri buku kas ini sudah pernah dibalik".to_owned()));
    }

    let rev_dir = invert_cash_direction(&dir).map_err(|e| AppError::Internal(e.to_string()))?;
    let rev_id = Uuid::now_v7();
    let note_text = match orig_notes {
        Some(n) if !n.trim().is_empty() => format!("Pembalik [{n}] — {reason}"),
        _ => format!("Pembalik entri — {reason}"),
    };

    sqlx::query(
        "INSERT INTO cash_ledger_entries \
            (id, tenant_id, outlet_id, expense_category_id, allocation, direction, \
             entry_kind, amount, occurred_at, notes, idempotency_key, created_by_user_id, reversal_of_id, reversal_reason) \
         VALUES ($1,$2,$3,$4,$5::expense_allocation,$6::cash_direction,$7::cash_entry_kind,\
                 $8,NOW(),$9,$10,$11,$12,$13)",
    )
    .bind(rev_id).bind(tenant_id).bind(outlet_id).bind(cat_id)
    .bind(&alloc).bind(rev_dir).bind(&kind).bind(amt)
    .bind(&note_text).bind(idem_key).bind(actor_user_id).bind(oid).bind(&reason)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    write_cash_audit(tx, tenant_id, actor_user_id, "CASH_LEDGER_REVERSE", rev_id, json!({
        "reversal_of_id": oid, "allocation": alloc, "direction": rev_dir, "amount": amt.to_string(),
    })).await?;

    Ok((get_cash_ledger_detail_in_tx(tx, tenant_id, rev_id, scope).await?, true))
}

async fn write_cash_audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    action: &str,
    entity_id: Uuid,
    meta: serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
            (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,$4,'cash_ledger_entries',$5,'ALLOW'::audit_result,$6)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id)
    .bind(action).bind(entity_id).bind(meta)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    Ok(())
}
