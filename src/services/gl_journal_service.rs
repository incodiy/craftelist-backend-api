use chrono::{DateTime, Datelike, NaiveDate, Utc};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use craftelist_core::{is_allocation_allowed_in_gl, validate_journal_lines, JournalLineCheck};

use crate::error::{AppError, AppResult};
use crate::services::gl_types::{
    map_gl_db_err, mark_finance_full_usage_in_tx, CreateJournalRequest,
    InventoryGlReconciliationDto, JournalEntryDto, JournalLineDto, TrialBalanceRowDto,
};

pub async fn is_gl_cutover_active_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<bool> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND gl_cutover_status = 'ACTIVE')",
    )
    .bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(active)
}

pub async fn assert_period_open_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    entry_date: NaiveDate,
) -> AppResult<()> {
    let closed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND period_year = $2 AND period_month = $3 AND status = 'CLOSED')",
    )
    .bind(tenant_id).bind(entry_date.year()).bind(entry_date.month() as i32)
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
/// attaching `outlet_id` to every generated `journal_lines` row when provided.
pub async fn post_mapped_event_journal_with_outlet_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    input: MappedEventJournalInput<'_>,
) -> AppResult<Option<Uuid>> {
    let MappedEventJournalInput {
        actor_user_id,
        event_type,
        entry_date,
        amount,
        description,
        idempotency_key,
    } = input;
    if amount <= Decimal::ZERO || !is_gl_cutover_active_in_tx(tx, tenant_id).await? {
        return Ok(None);
    }
    let mapping: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT debit_account_id, credit_account_id FROM account_mapping_rules \
         WHERE tenant_id = $1 AND event_type = $2 AND (outlet_id = $3 OR outlet_id IS NULL) \
         ORDER BY outlet_id NULLS LAST LIMIT 1",
    )
    .bind(tenant_id).bind(event_type).bind(outlet_id)
    .fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let Some((dr_id, cr_id)) = mapping else {
        return Ok(None);
    };
    let req = CreateJournalRequest {
        entry_date,
        entry_source: event_type.to_ascii_uppercase(),
        description: description.to_owned(),
        post_immediately: true,
        idempotency_key: idempotency_key.to_owned(),
        lines: vec![
            crate::services::gl_types::JournalLineInputDto {
                account_id: dr_id, outlet_id, debit: amount, credit: Decimal::ZERO, memo: None,
            },
            crate::services::gl_types::JournalLineInputDto {
                account_id: cr_id, outlet_id, debit: Decimal::ZERO, credit: amount, memo: None,
            },
        ],
    };
    let jid = create_journal_entry_in_tx(tx, tenant_id, actor_user_id, &req).await?;
    Ok(Some(jid))
}

/// Posts a journal via configured `account_mapping_rules` (zero hardcoded account codes).
pub async fn post_mapped_event_journal_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    input: MappedEventJournalInput<'_>,
) -> AppResult<Option<Uuid>> {
    post_mapped_event_journal_with_outlet_in_tx(tx, tenant_id, None, input).await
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
    if idem.len() < 4 {
        return Err(AppError::validation("idempotency_key", "idempotency_key minimal 4 karakter"));
    }
    if let Some((existing,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM journal_entries WHERE tenant_id = $1 AND idempotency_key = $2",
    )
    .bind(tenant_id).bind(idem).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?
    {
        return Ok(existing);
    }

    let checks: Vec<JournalLineCheck> = req
        .lines
        .iter()
        .map(|l| JournalLineCheck { debit: l.debit, credit: l.credit })
        .collect();
    validate_journal_lines(&checks).map_err(|e| AppError::validation("lines", e.to_string()))?;

    let id = Uuid::now_v7();
    let entry_no = format!("JE-{}-{}", req.entry_date.format("%Y%m"), &id.simple().to_string()[..6].to_ascii_uppercase());
    let status = if req.post_immediately { "POSTED" } else { "DRAFT" };
    let posted_at: Option<DateTime<Utc>> = req.post_immediately.then(Utc::now);
    sqlx::query(
        "INSERT INTO journal_entries \
         (id, tenant_id, entry_no, entry_date, entry_source, status, description, idempotency_key, posted_at, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,$6::journal_status,$7,$8,$9,$10)",
    )
    .bind(id).bind(tenant_id).bind(&entry_no).bind(req.entry_date)
    .bind(req.entry_source.trim().to_ascii_uppercase()).bind(status)
    .bind(req.description.trim()).bind(idem).bind(posted_at).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    for l in &req.lines {
        sqlx::query(
            "INSERT INTO journal_lines (id, tenant_id, journal_entry_id, account_id, outlet_id, debit, credit, memo) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(id).bind(l.account_id)
        .bind(l.outlet_id).bind(l.debit).bind(l.credit).bind(l.memo.as_deref().map(str::trim))
        .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    }

    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(id)
}

pub async fn list_journal_entries_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<JournalEntryDto>> {
    type JRow = (Uuid, String, NaiveDate, String, String, Option<Uuid>, String, Option<DateTime<Utc>>, DateTime<Utc>);
    let entries: Vec<JRow> = sqlx::query_as(
        "SELECT id, entry_no, entry_date, entry_source, status::text, reversal_of_entry_id, description, posted_at, created_at \
         FROM journal_entries WHERE tenant_id = $1 ORDER BY entry_date DESC, created_at DESC LIMIT 100",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        type JLineRow = (Uuid, Uuid, String, String, Option<Uuid>, Decimal, Decimal, Option<String>);
        let lines_raw: Vec<JLineRow> = sqlx::query_as(
            "SELECT l.id, l.account_id, a.code, a.name, l.outlet_id, l.debit, l.credit, l.memo \
             FROM journal_lines l JOIN chart_of_accounts a ON a.id = l.account_id \
             WHERE l.tenant_id = $1 AND l.journal_entry_id = $2 ORDER BY l.debit DESC, a.code ASC",
        )
        .bind(tenant_id).bind(e.0).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
        let lines = lines_raw
            .into_iter()
            .map(|l| JournalLineDto {
                id: l.0, account_id: l.1, account_code: l.2, account_name: l.3,
                outlet_id: l.4, debit: l.5, credit: l.6, memo: l.7,
            })
            .collect();
        out.push(JournalEntryDto {
            id: e.0, entry_no: e.1, entry_date: e.2, entry_source: e.3, status: e.4,
            reversal_of_entry_id: e.5, description: e.6, posted_at: e.7, created_at: e.8, lines,
        });
    }
    Ok(out)
}

pub async fn reverse_journal_entry_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    entry_id: Uuid,
) -> AppResult<Uuid> {
    let row: Option<(String, NaiveDate, String)> = sqlx::query_as(
        "SELECT status::text, entry_date, entry_no FROM journal_entries WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(entry_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let (status, orig_date, orig_no) = row.ok_or_else(|| AppError::NotFound("Jurnal tidak ditemukan".to_owned()))?;
    if status != "POSTED" {
        return Err(AppError::Conflict("Hanya jurnal berstatus POSTED yang dapat dibalik (reversal)".to_owned()));
    }
    assert_period_open_in_tx(tx, tenant_id, orig_date).await?;

    let orig_lines: Vec<(Uuid, Option<Uuid>, Decimal, Decimal)> = sqlx::query_as(
        "SELECT account_id, outlet_id, debit, credit FROM journal_lines WHERE tenant_id = $1 AND journal_entry_id = $2",
    )
    .bind(tenant_id).bind(entry_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let rev_id = Uuid::now_v7();
    let rev_no = format!("REV-{orig_no}");
    sqlx::query(
        "INSERT INTO journal_entries \
         (id, tenant_id, entry_no, entry_date, entry_source, status, reversal_of_entry_id, description, idempotency_key, posted_at, created_by_user_id) \
         VALUES ($1,$2,$3,$4,'REVERSAL','POSTED'::journal_status,$5,$6,$7,NOW(),$8)",
    )
    .bind(rev_id).bind(tenant_id).bind(&rev_no).bind(orig_date).bind(entry_id)
    .bind(format!("Pembalikan jurnal {orig_no}")).bind(format!("rev-{entry_id}")).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    for (acc_id, out_id, dr, cr) in orig_lines {
        sqlx::query(
            "INSERT INTO journal_lines (id, tenant_id, journal_entry_id, account_id, outlet_id, debit, credit, memo) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,'Reversal')",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(rev_id).bind(acc_id).bind(out_id).bind(cr).bind(dr)
        .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    }

    sqlx::query("UPDATE journal_entries SET status = 'REVERSED'::journal_status WHERE id = $1")
        .bind(entry_id).execute(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rev_id)
}

pub async fn get_trial_balance_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<TrialBalanceRowDto>> {
    let rows: Vec<(Uuid, String, String, String, String, Decimal, Decimal)> = sqlx::query_as(
        "SELECT a.id, a.code, a.name, a.account_type::text, a.normal_balance::text, \
                COALESCE(SUM(CASE WHEN e.status IN ('POSTED','REVERSED') THEN l.debit ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN e.status IN ('POSTED','REVERSED') THEN l.credit ELSE 0 END), 0) \
         FROM chart_of_accounts a \
         LEFT JOIN journal_lines l ON l.account_id = a.id \
         LEFT JOIN journal_entries e ON e.id = l.journal_entry_id \
         WHERE a.tenant_id = $1 AND a.deleted_at IS NULL \
         GROUP BY a.id, a.code, a.name, a.account_type, a.normal_balance \
         ORDER BY a.code ASC",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| {
            let ending = if r.4 == "DEBIT" { r.5 - r.6 } else { r.6 - r.5 };
            TrialBalanceRowDto {
                account_id: r.0, code: r.1, name: r.2, account_type: r.3,
                total_debit: r.5, total_credit: r.6, ending_balance: ending,
            }
        })
        .collect())
}

pub async fn get_inventory_gl_reconciliation_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<InventoryGlReconciliationDto> {
    let inventory_lots_value: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(remaining_value), 0) \
         FROM inventory_lots WHERE tenant_id = $1 AND qty_remaining > 0 AND deleted_at IS NULL",
    )
    .bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;

    let gl_inventory_balance: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(l.debit - l.credit), 0) \
         FROM journal_lines l \
         JOIN journal_entries e ON e.id = l.journal_entry_id \
         JOIN chart_of_accounts a ON a.id = l.account_id \
         WHERE l.tenant_id = $1 AND a.code = '1300' AND e.status IN ('POSTED','REVERSED')",
    )
    .bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;

    Ok(InventoryGlReconciliationDto {
        inventory_lots_value,
        gl_inventory_balance,
        variance: inventory_lots_value - gl_inventory_balance,
    })
}
