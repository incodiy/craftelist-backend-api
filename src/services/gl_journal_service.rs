use std::collections::HashMap;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use craftelist_core::{is_allocation_allowed_in_gl, validate_journal_lines, JournalLineCheck};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::finance_ledger_types::escape_ilike;
use crate::services::gl_types::{
    map_gl_db_err, mark_finance_full_usage_in_tx, CreateJournalRequest,
    InventoryGlReconciliationDto, JournalEntryDto, JournalLineDto, JournalListFilter,
    TrialBalanceRowDto, TrialBalanceSummaryDto,
};
use crate::services::inventory_common::advisory_xact_lock_idem;
use crate::services::payable_ops_service::compute_payment_payload_hash;

pub async fn is_gl_cutover_active_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND gl_cutover_status = 'ACTIVE')",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)
}

pub async fn assert_period_open_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, entry_date: NaiveDate) -> AppResult<()> {
    let closed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND period_year = $2 AND period_month = $3 AND status = 'CLOSED')",
    ).bind(tenant_id).bind(entry_date.year()).bind(entry_date.month() as i32)
    .fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    if closed {
        return Err(AppError::conflict_code(
            "PERIOD_CLOSED",
            "Periode fiskal sudah ditutup. Gunakan periode terbuka atau jurnal koreksi.",
        ));
    }
    Ok(())
}

pub struct MappedEventJournalInput<'a> {
    pub actor_user_id: Uuid,
    pub event_type: &'a str,
    pub entry_date: NaiveDate,
    pub amount: Decimal,
    pub description: &'a str,
    pub idempotency_key: &'a str,
}

/// Posts a journal via configured `account_mapping_rules` (zero hardcoded account codes),
/// attaching `outlet_id` to every generated line. No-op when `amount <= 0` or cutover inactive.
pub async fn post_mapped_event_journal_with_outlet_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    input: MappedEventJournalInput<'_>,
) -> AppResult<Option<Uuid>> {
    let MappedEventJournalInput { actor_user_id, event_type, entry_date, amount, description, idempotency_key } = input;
    if amount <= Decimal::ZERO || !is_gl_cutover_active_in_tx(tx, tenant_id).await? {
        return Ok(None);
    }
    let mapping: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT debit_account_id, credit_account_id FROM account_mapping_rules \
         WHERE tenant_id = $1 AND event_type = $2 AND (outlet_id = $3 OR outlet_id IS NULL) \
         ORDER BY outlet_id NULLS LAST LIMIT 1",
    ).bind(tenant_id).bind(event_type).bind(outlet_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let Some((dr_id, cr_id)) = mapping else { return Ok(None); };
    let req = CreateJournalRequest {
        entry_date,
        entry_source: event_type.to_ascii_uppercase(),
        description: description.to_owned(),
        post_immediately: true,
        idempotency_key: idempotency_key.to_owned(),
        lines: vec![
            crate::services::gl_types::JournalLineInputDto { account_id: dr_id, outlet_id, debit: amount, credit: Decimal::ZERO, memo: None },
            crate::services::gl_types::JournalLineInputDto { account_id: cr_id, outlet_id, debit: Decimal::ZERO, credit: amount, memo: None },
        ],
    };
    Ok(Some(create_journal_entry_in_tx(tx, tenant_id, actor_user_id, &req).await?))
}

pub async fn post_mapped_event_journal_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    input: MappedEventJournalInput<'_>,
) -> AppResult<Option<Uuid>> {
    post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, None, input).await
}

async fn assert_journal_refs_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, req: &CreateJournalRequest) -> AppResult<()> {
    let mut acc_ids: Vec<Uuid> = req.lines.iter().map(|l| l.account_id).collect();
    acc_ids.sort();
    acc_ids.dedup();
    let valid_accs: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, is_active FROM chart_of_accounts WHERE tenant_id = $1 AND id = ANY($2) AND deleted_at IS NULL",
    ).bind(tenant_id).bind(&acc_ids).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    if valid_accs.len() != acc_ids.len() {
        return Err(AppError::validation("lines", "Satu atau lebih akun CoA tidak ditemukan pada tenant ini"));
    }
    if valid_accs.iter().any(|(_, active)| !*active) {
        return Err(AppError::validation("lines", "Akun CoA yang dipilih sedang nonaktif"));
    }
    let mut out_ids: Vec<Uuid> = req.lines.iter().filter_map(|l| l.outlet_id).collect();
    if !out_ids.is_empty() {
        out_ids.sort();
        out_ids.dedup();
        let (cnt,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM outlets WHERE tenant_id = $1 AND id = ANY($2) AND deleted_at IS NULL",
        ).bind(tenant_id).bind(&out_ids).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
        if cnt as usize != out_ids.len() {
            return Err(AppError::validation("lines", "Outlet pada baris jurnal tidak ditemukan pada tenant ini"));
        }
    }
    Ok(())
}

pub async fn create_journal_entry_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreateJournalRequest,
) -> AppResult<Uuid> {
    if !is_allocation_allowed_in_gl(&req.entry_source) {
        return Err(AppError::forbidden_code(
            "PRIBADI_GL_FORBIDDEN",
            "Transaksi dompet PRIBADI dilarang keras diposting ke Buku Besar bisnis (ADR-025).",
        ));
    }
    assert_period_open_in_tx(tx, tenant_id, req.entry_date).await?;
    let idem = req.idempotency_key.trim();
    if idem.len() < 4 { return Err(AppError::validation("idempotency_key", "idempotency_key minimal 4 karakter")); }
    let clean_desc = ammonia::clean(req.description.trim());
    if clean_desc.is_empty() { return Err(AppError::validation("description", "Keterangan jurnal wajib diisi")); }

    let checks: Vec<JournalLineCheck> = req.lines.iter().map(|l| JournalLineCheck { debit: l.debit, credit: l.credit }).collect();
    validate_journal_lines(&checks).map_err(|e| AppError::validation("lines", e.to_string()))?;

    let line_sig: String = req.lines.iter()
        .map(|l| format!("{}:{}:{}:{}", l.account_id, l.outlet_id.map(|u| u.to_string()).unwrap_or_default(), l.debit, l.credit))
        .collect::<Vec<_>>().join("|");
    let src_up = req.entry_source.trim().to_ascii_uppercase();
    let payload_hash = compute_payment_payload_hash(&[&req.entry_date.to_string(), &src_up, &clean_desc, &req.post_immediately.to_string(), &line_sig]);

    advisory_xact_lock_idem(tx, tenant_id, "gl-journal", idem).await?;
    if let Some((eid, saved_hash)) = sqlx::query_as::<_, (Uuid, Option<String>)>(
        "SELECT id, payload_hash FROM journal_entries WHERE tenant_id = $1 AND idempotency_key = $2 LIMIT 1",
    ).bind(tenant_id).bind(idem).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)? {
        if saved_hash.is_some_and(|h| h != payload_hash) {
            return Err(AppError::Conflict("Idempotency-Key sudah dipakai dengan isi jurnal yang berbeda".to_owned()));
        }
        return Ok(eid);
    }

    assert_journal_refs_in_tx(tx, tenant_id, req).await?;

    let id = Uuid::now_v7();
    let short_hex = &id.simple().to_string()[20..];
    let entry_no = format!("JE-{}-{}", req.entry_date.format("%Y%m"), short_hex.to_ascii_uppercase());
    let status = if req.post_immediately { "POSTED" } else { "DRAFT" };
    let posted_at: Option<DateTime<Utc>> = req.post_immediately.then(Utc::now);
    sqlx::query(
        "INSERT INTO journal_entries \
         (id, tenant_id, entry_no, entry_date, entry_source, status, description, idempotency_key, payload_hash, posted_at, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,$6::journal_status,$7,$8,$9,$10,$11)",
    )
    .bind(id).bind(tenant_id).bind(&entry_no).bind(req.entry_date).bind(&src_up)
    .bind(status).bind(&clean_desc).bind(idem).bind(&payload_hash).bind(posted_at).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    for l in &req.lines {
        let memo_clean = l.memo.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ammonia::clean);
        sqlx::query(
            "INSERT INTO journal_lines (id, tenant_id, journal_entry_id, account_id, outlet_id, debit, credit, memo) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(id).bind(l.account_id)
        .bind(l.outlet_id).bind(l.debit).bind(l.credit).bind(&memo_clean)
        .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    }

    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(id)
}

/// Batched (zero N+1), filtered, paginated journal entry list.
pub async fn list_journal_entries_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    filter: &JournalListFilter,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<JournalEntryDto>, i64)> {
    let limit = per_page.clamp(1, 100);
    let offset = (page.max(1) - 1) * limit;
    let search = filter.search.as_deref().filter(|s| !s.trim().is_empty()).map(escape_ilike);
    let status = filter.status.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_uppercase);
    let source = filter.entry_source.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_uppercase);

    let where_sql = "e.tenant_id = $1 \
        AND ($2::date IS NULL OR e.entry_date >= $2) \
        AND ($3::date IS NULL OR e.entry_date <= $3) \
        AND ($4::text IS NULL OR e.status::text = $4) \
        AND ($5::text IS NULL OR e.entry_source = $5) \
        AND ($6::text IS NULL OR e.entry_no ILIKE $6 ESCAPE '\\' OR e.description ILIKE $6 ESCAPE '\\') \
        AND ($7::uuid IS NULL OR EXISTS(SELECT 1 FROM journal_lines lo WHERE lo.journal_entry_id = e.id AND lo.outlet_id = $7))";

    let (total,): (i64,) = sqlx::query_as(&format!("SELECT COUNT(*) FROM journal_entries e WHERE {where_sql}"))
        .bind(tenant_id).bind(filter.date_from).bind(filter.date_to).bind(status.as_deref())
        .bind(source.as_deref()).bind(search.as_deref()).bind(filter.outlet_id)
        .fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;

    type JRow = (Uuid, String, NaiveDate, String, String, Option<Uuid>, Option<String>, String, Option<Uuid>, Option<DateTime<Utc>>, DateTime<Utc>);
    let entries: Vec<JRow> = sqlx::query_as(&format!(
        "SELECT e.id, e.entry_no, e.entry_date, e.entry_source, e.status::text, e.reversal_of_entry_id, \
                e.reversal_reason, e.description, e.created_by_user_id, e.posted_at, e.created_at \
         FROM journal_entries e WHERE {where_sql} ORDER BY e.entry_date DESC, e.created_at DESC LIMIT $8 OFFSET $9"
    ))
    .bind(tenant_id).bind(filter.date_from).bind(filter.date_to).bind(status.as_deref())
    .bind(source.as_deref()).bind(search.as_deref()).bind(filter.outlet_id).bind(limit).bind(offset)
    .fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    if entries.is_empty() { return Ok((Vec::new(), total)); }

    let jids: Vec<Uuid> = entries.iter().map(|e| e.0).collect();
    type JLineRow = (Uuid, Uuid, Uuid, String, String, Option<Uuid>, Decimal, Decimal, Option<String>);
    let all_lines: Vec<JLineRow> = sqlx::query_as(
        "SELECT l.id, l.journal_entry_id, l.account_id, a.code, a.name, l.outlet_id, l.debit, l.credit, l.memo \
         FROM journal_lines l JOIN chart_of_accounts a ON a.id = l.account_id \
         WHERE l.tenant_id = $1 AND l.journal_entry_id = ANY($2) \
         ORDER BY l.journal_entry_id, l.debit DESC, a.code ASC",
    ).bind(tenant_id).bind(&jids).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let mut lines_by_entry: HashMap<Uuid, Vec<JournalLineDto>> = HashMap::new();
    for l in all_lines {
        lines_by_entry.entry(l.1).or_default().push(JournalLineDto {
            id: l.0, account_id: l.2, account_code: l.3, account_name: l.4,
            outlet_id: l.5, debit: l.6, credit: l.7, memo: l.8,
        });
    }
    let out = entries.into_iter().map(|e| {
        let lines = lines_by_entry.remove(&e.0).unwrap_or_default();
        let total_amount: Decimal = lines.iter().map(|l| l.debit).sum();
        JournalEntryDto {
            id: e.0, entry_no: e.1, entry_date: e.2, entry_source: e.3, status: e.4,
            reversal_of_entry_id: e.5, reversal_reason: e.6, description: e.7, total_amount,
            created_by_user_id: e.8, created_by_name: None, posted_at: e.9, created_at: e.10, lines,
        }
    }).collect();
    Ok((out, total))
}

pub async fn get_trial_balance_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: Option<NaiveDate>,
    date_to: Option<NaiveDate>,
    outlet_id: Option<Uuid>,
) -> AppResult<(Vec<TrialBalanceRowDto>, TrialBalanceSummaryDto)> {
    let rows: Vec<(Uuid, String, String, String, String, Decimal, Decimal)> = sqlx::query_as(
        "SELECT a.id, a.code, a.name, a.account_type::text, a.normal_balance::text, \
                COALESCE(SUM(CASE WHEN e.status IN ('POSTED','REVERSED') \
                                  AND ($2::date IS NULL OR e.entry_date >= $2) \
                                  AND ($3::date IS NULL OR e.entry_date <= $3) \
                                  AND ($4::uuid IS NULL OR l.outlet_id = $4) THEN l.debit ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN e.status IN ('POSTED','REVERSED') \
                                  AND ($2::date IS NULL OR e.entry_date >= $2) \
                                  AND ($3::date IS NULL OR e.entry_date <= $3) \
                                  AND ($4::uuid IS NULL OR l.outlet_id = $4) THEN l.credit ELSE 0 END), 0) \
         FROM chart_of_accounts a \
         LEFT JOIN journal_lines l ON l.account_id = a.id \
         LEFT JOIN journal_entries e ON e.id = l.journal_entry_id \
         WHERE a.tenant_id = $1 AND a.deleted_at IS NULL \
         GROUP BY a.id, a.code, a.name, a.account_type, a.normal_balance \
         ORDER BY a.code ASC",
    ).bind(tenant_id).bind(date_from).bind(date_to).bind(outlet_id)
    .fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let (mut total_debit, mut total_credit) = (Decimal::ZERO, Decimal::ZERO);
    let items: Vec<TrialBalanceRowDto> = rows.into_iter().map(|r| {
        total_debit += r.5;
        total_credit += r.6;
        let ending = if r.4 == "DEBIT" { r.5 - r.6 } else { r.6 - r.5 };
        TrialBalanceRowDto { account_id: r.0, code: r.1, name: r.2, account_type: r.3, total_debit: r.5, total_credit: r.6, ending_balance: ending }
    }).collect();
    let summary = TrialBalanceSummaryDto {
        total_debit, total_credit, is_balanced: total_debit == total_credit, accounts_count: items.len(),
    };
    Ok((items, summary))
}

pub async fn get_inventory_gl_reconciliation_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<InventoryGlReconciliationDto> {
    let inventory_lots_value: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(remaining_value), 0) FROM inventory_lots \
         WHERE tenant_id = $1 AND qty_remaining > 0 AND deleted_at IS NULL AND ($2::uuid IS NULL OR outlet_id = $2)",
    ).bind(tenant_id).bind(outlet_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let gl_inventory_balance: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(l.debit - l.credit), 0) FROM journal_lines l \
         JOIN journal_entries e ON e.id = l.journal_entry_id \
         JOIN chart_of_accounts a ON a.id = l.account_id \
         WHERE l.tenant_id = $1 AND a.code = '1300' AND e.status IN ('POSTED','REVERSED') AND ($2::uuid IS NULL OR l.outlet_id = $2)",
    ).bind(tenant_id).bind(outlet_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(InventoryGlReconciliationDto {
        inventory_lots_value, gl_inventory_balance, variance: inventory_lots_value - gl_inventory_balance,
    })
}
