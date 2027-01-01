//! GL lifecycle extensions (`Enh-29`, `PRD-F-28`): DRAFT->POST/DELETE, reasoned reversal
//! supporting cross-period open dates, actor enrichment, Year-End Closing (`3300 Laba Ditahan`),
//! and single-row recurring expense fetch.

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use craftelist_core::{compute_year_end_net_income, ClosingAccountBalance};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::gl_journal_service::{assert_period_open_in_tx, create_journal_entry_in_tx};
use crate::services::gl_types::{
    map_gl_db_err, mark_finance_full_usage_in_tx, CreateJournalRequest, JournalEntryDto,
    JournalLineInputDto, RecurringExpenseDto, ReverseJournalRequest, RunYearEndClosingRequest,
    YearEndClosingPreviewDto, YearEndClosingRunDto,
};
use crate::services::inventory_common::advisory_xact_lock_idem;
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::payable_ops_service::fetch_actor_names;

pub async fn enrich_journal_actors(pool: &PgPool, items: &mut [JournalEntryDto]) -> AppResult<()> {
    let ids: Vec<Uuid> = items.iter().filter_map(|i| i.created_by_user_id).collect();
    if ids.is_empty() { return Ok(()); }
    let map = fetch_actor_names(pool, ids).await?;
    for item in items.iter_mut() {
        if let Some(uid) = item.created_by_user_id { item.created_by_name = map.get(&uid).cloned(); }
    }
    Ok(())
}

pub async fn enrich_closing_actors(pool: &PgPool, items: &mut [YearEndClosingRunDto]) -> AppResult<()> {
    let ids: Vec<Uuid> = items.iter().map(|i| i.closed_by_user_id).collect();
    if ids.is_empty() { return Ok(()); }
    let map = fetch_actor_names(pool, ids).await?;
    for item in items.iter_mut() { item.closed_by_name = map.get(&item.closed_by_user_id).cloned(); }
    Ok(())
}

pub async fn post_draft_journal_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, actor_user_id: Uuid, entry_id: Uuid) -> AppResult<()> {
    let row: Option<(String, NaiveDate, String)> = sqlx::query_as(
        "SELECT status::text, entry_date, entry_no FROM journal_entries WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    ).bind(entry_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let (status, entry_date, entry_no) = row.ok_or_else(|| AppError::NotFound("Jurnal tidak ditemukan".to_owned()))?;
    if status != "DRAFT" {
        return Err(AppError::Conflict(format!("Hanya jurnal berstatus DRAFT yang dapat diposting (status saat ini: {status})")));
    }
    assert_period_open_in_tx(tx, tenant_id, entry_date).await?;
    sqlx::query("UPDATE journal_entries SET status = 'POSTED'::journal_status, posted_at = NOW(), updated_at = NOW() WHERE id = $1 AND tenant_id = $2")
        .bind(entry_id).bind(tenant_id).execute(&mut **tx).await.map_err(map_gl_db_err)?;
    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'GL_JOURNAL_POST','journal_entries',$4,'ALLOW'::audit_result,$5)",
    ).bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(entry_id).bind(json!({ "entry_no": entry_no }))
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(())
}

pub async fn delete_draft_journal_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, entry_id: Uuid) -> AppResult<()> {
    let row: Option<(String,)> = sqlx::query_as("SELECT status::text FROM journal_entries WHERE id = $1 AND tenant_id = $2 FOR UPDATE")
        .bind(entry_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let (status,) = row.ok_or_else(|| AppError::NotFound("Jurnal tidak ditemukan".to_owned()))?;
    if status != "DRAFT" {
        return Err(AppError::Conflict("Hanya jurnal berstatus DRAFT yang boleh dihapus. Gunakan Reversal untuk jurnal POSTED.".to_owned()));
    }
    sqlx::query("DELETE FROM journal_lines WHERE tenant_id = $1 AND journal_entry_id = $2").bind(tenant_id).bind(entry_id).execute(&mut **tx).await.map_err(map_gl_db_err)?;
    sqlx::query("DELETE FROM journal_entries WHERE tenant_id = $1 AND id = $2").bind(tenant_id).bind(entry_id).execute(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(())
}

/// Appends a reversing entry requiring an explicit audit reason (`>= 5` chars).
/// If the original period is `CLOSED` and no `reversal_date` is supplied, posts to tenant today.
pub async fn reverse_journal_entry_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    entry_id: Uuid,
    req: &ReverseJournalRequest,
) -> AppResult<Uuid> {
    let reason = ammonia::clean(req.reason.trim());
    if reason.len() < 5 {
        return Err(AppError::validation("reason", "Alasan pembalikan jurnal wajib diisi (minimal 5 karakter)"));
    }
    let row: Option<(String, NaiveDate, String)> = sqlx::query_as(
        "SELECT status::text, entry_date, entry_no FROM journal_entries WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    ).bind(entry_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let (status, orig_date, orig_no) = row.ok_or_else(|| AppError::NotFound("Jurnal tidak ditemukan".to_owned()))?;
    if status != "POSTED" {
        return Err(AppError::Conflict("Hanya jurnal berstatus POSTED yang dapat dibalik (reversal)".to_owned()));
    }

    let rev_date = match req.reversal_date {
        Some(d) => { assert_period_open_in_tx(tx, tenant_id, d).await?; d }
        None => {
            let orig_closed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND period_year = $2 AND period_month = $3 AND status = 'CLOSED')",
            ).bind(tenant_id).bind(orig_date.year()).bind(orig_date.month() as i32).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
            if orig_closed {
                let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
                assert_period_open_in_tx(tx, tenant_id, today).await?;
                today
            } else { orig_date }
        }
    };

    let idem = req.idempotency_key.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("rev-{entry_id}"));
    advisory_xact_lock_idem(tx, tenant_id, "gl-rev", &idem).await?;
    let orig_lines: Vec<(Uuid, Option<Uuid>, Decimal, Decimal)> = sqlx::query_as(
        "SELECT account_id, outlet_id, debit, credit FROM journal_lines WHERE tenant_id = $1 AND journal_entry_id = $2",
    ).bind(tenant_id).bind(entry_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let rev_id = Uuid::now_v7();
    let rev_no = format!("REV-{orig_no}");
    sqlx::query(
        "INSERT INTO journal_entries \
         (id, tenant_id, entry_no, entry_date, entry_source, status, reversal_of_entry_id, reversal_reason, description, idempotency_key, posted_at, created_by_user_id) \
         VALUES ($1,$2,$3,$4,'REVERSAL','POSTED'::journal_status,$5,$6,$7,$8,NOW(),$9)",
    )
    .bind(rev_id).bind(tenant_id).bind(&rev_no).bind(rev_date).bind(entry_id)
    .bind(&reason).bind(format!("Pembalikan jurnal {orig_no}: {reason}")).bind(&idem).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    for (acc_id, out_id, dr, cr) in orig_lines {
        sqlx::query(
            "INSERT INTO journal_lines (id, tenant_id, journal_entry_id, account_id, outlet_id, debit, credit, memo) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(rev_id).bind(acc_id).bind(out_id).bind(cr).bind(dr)
        .bind(format!("Pembalikan: {reason}")).execute(&mut **tx).await.map_err(map_gl_db_err)?;
    }
    sqlx::query("UPDATE journal_entries SET status = 'REVERSED'::journal_status WHERE id = $1 AND tenant_id = $2")
        .bind(entry_id).bind(tenant_id).execute(&mut **tx).await.map_err(map_gl_db_err)?;
    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'GL_JOURNAL_REVERSE','journal_entries',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(rev_id)
    .bind(json!({ "reversal_of_entry_id": entry_id, "orig_no": orig_no, "reversal_date": rev_date.to_string(), "reason": reason }))
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rev_id)
}

async fn load_year_end_balances(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, fiscal_year: i32) -> AppResult<Vec<(Uuid, String, String, Decimal, Decimal)>> {
    let start = NaiveDate::from_ymd_opt(fiscal_year, 1, 1).ok_or_else(|| AppError::validation("fiscal_year", "Tahun fiskal tidak valid"))?;
    let end = NaiveDate::from_ymd_opt(fiscal_year, 12, 31).ok_or_else(|| AppError::validation("fiscal_year", "Tahun fiskal tidak valid"))?;
    sqlx::query_as(
        "SELECT a.id, a.code, a.account_type::text, COALESCE(SUM(l.debit), 0), COALESCE(SUM(l.credit), 0) \
         FROM chart_of_accounts a \
         JOIN journal_lines l ON l.account_id = a.id AND l.tenant_id = a.tenant_id \
         JOIN journal_entries e ON e.id = l.journal_entry_id AND e.tenant_id = a.tenant_id \
         WHERE a.tenant_id = $1 AND a.deleted_at IS NULL \
           AND a.account_type IN ('REVENUE'::account_type, 'EXPENSE'::account_type) \
           AND e.status IN ('POSTED','REVERSED') AND e.entry_source <> 'YEAR_END_CLOSE' \
           AND e.entry_date BETWEEN $2 AND $3 \
         GROUP BY a.id, a.code, a.account_type ORDER BY a.code ASC",
    ).bind(tenant_id).bind(start).bind(end).fetch_all(&mut **tx).await.map_err(map_gl_db_err)
}

pub async fn preview_year_end_closing_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, fiscal_year: i32) -> AppResult<YearEndClosingPreviewDto> {
    let already_closed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM year_end_closing_runs WHERE tenant_id = $1 AND fiscal_year = $2)",
    ).bind(tenant_id).bind(fiscal_year).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let (open_periods_count,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM fiscal_periods WHERE tenant_id = $1 AND period_year = $2 AND status = 'OPEN'",
    ).bind(tenant_id).bind(fiscal_year).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let rows = load_year_end_balances(tx, tenant_id, fiscal_year).await?;
    let (mut total_revenue, mut total_expense) = (Decimal::ZERO, Decimal::ZERO);
    let mut inputs = Vec::with_capacity(rows.len());
    for (_, _, atype, dr, cr) in &rows {
        if atype == "REVENUE" { total_revenue += *cr - *dr; } else { total_expense += *dr - *cr; }
        inputs.push(ClosingAccountBalance { account_type: atype.clone(), debit_total: *dr, credit_total: *cr });
    }
    Ok(YearEndClosingPreviewDto {
        fiscal_year, already_closed, total_revenue, total_expense,
        net_income: compute_year_end_net_income(&inputs), open_periods_count, accounts_count: rows.len(),
    })
}

pub async fn list_year_end_closings_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<Vec<YearEndClosingRunDto>> {
    type Row = (Uuid, i32, Uuid, Decimal, Uuid, DateTime<Utc>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, fiscal_year, journal_entry_id, net_income, closed_by_user_id, created_at \
         FROM year_end_closing_runs WHERE tenant_id = $1 ORDER BY fiscal_year DESC",
    ).bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows.into_iter().map(|r| YearEndClosingRunDto {
        id: r.0, fiscal_year: r.1, journal_entry_id: r.2, net_income: r.3,
        closed_by_user_id: r.4, closed_by_name: None, created_at: r.5,
    }).collect())
}

pub async fn run_year_end_closing_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &RunYearEndClosingRequest,
) -> AppResult<YearEndClosingRunDto> {
    if !(2020..=2100).contains(&req.fiscal_year) {
        return Err(AppError::validation("fiscal_year", "Tahun fiskal harus 2020–2100"));
    }
    advisory_xact_lock_idem(tx, tenant_id, "gl-yec", &req.fiscal_year.to_string()).await?;
    let exists: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM year_end_closing_runs WHERE tenant_id = $1 AND fiscal_year = $2")
        .bind(tenant_id).bind(req.fiscal_year).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    if exists.is_some() {
        return Err(AppError::Conflict(format!("Tutup buku tahunan untuk {} sudah pernah dijalankan", req.fiscal_year)));
    }
    let retained_acc: Uuid = sqlx::query_scalar(
        "SELECT id FROM chart_of_accounts WHERE tenant_id = $1 AND code = '3300' AND deleted_at IS NULL LIMIT 1",
    ).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?
    .ok_or_else(|| AppError::validation("coa", "Akun 3300 (Laba Ditahan) belum tersedia. Jalankan Provision CoA terlebih dahulu."))?;

    let rows = load_year_end_balances(tx, tenant_id, req.fiscal_year).await?;
    let (mut lines, mut bal_inputs) = (Vec::new(), Vec::new());
    for (aid, code, atype, dr, cr) in rows {
        bal_inputs.push(ClosingAccountBalance { account_type: atype.clone(), debit_total: dr, credit_total: cr });
        let net = cr - dr;
        if net > Decimal::ZERO {
            lines.push(JournalLineInputDto { account_id: aid, outlet_id: None, debit: net, credit: Decimal::ZERO, memo: Some(format!("Tutup akun {code} {}", req.fiscal_year)) });
        } else if net < Decimal::ZERO {
            lines.push(JournalLineInputDto { account_id: aid, outlet_id: None, debit: Decimal::ZERO, credit: -net, memo: Some(format!("Tutup akun {code} {}", req.fiscal_year)) });
        }
    }
    let net_income = compute_year_end_net_income(&bal_inputs);
    if lines.is_empty() || (net_income == Decimal::ZERO && lines.len() < 2) {
        return Err(AppError::validation("fiscal_year", "Tidak ada saldo pendapatan/beban yang perlu ditutup pada tahun fiskal ini"));
    }
    if net_income > Decimal::ZERO {
        lines.push(JournalLineInputDto { account_id: retained_acc, outlet_id: None, debit: Decimal::ZERO, credit: net_income, memo: Some(format!("Laba bersih tahun {}", req.fiscal_year)) });
    } else if net_income < Decimal::ZERO {
        lines.push(JournalLineInputDto { account_id: retained_acc, outlet_id: None, debit: -net_income, credit: Decimal::ZERO, memo: Some(format!("Rugi bersih tahun {}", req.fiscal_year)) });
    }

    let close_date = NaiveDate::from_ymd_opt(req.fiscal_year, 12, 31).ok_or_else(|| AppError::validation("fiscal_year", "Tanggal tutup buku tidak valid"))?;
    let jid = create_journal_entry_in_tx(tx, tenant_id, actor_user_id, &CreateJournalRequest {
        entry_date: close_date, entry_source: "YEAR_END_CLOSE".to_owned(),
        description: format!("Jurnal tutup buku tahunan {}", req.fiscal_year),
        post_immediately: true, idempotency_key: format!("yec-{}-{}", req.fiscal_year, req.idempotency_key.trim()), lines,
    }).await?;

    let run_id = Uuid::now_v7();
    let now = Utc::now();
    sqlx::query(
        "INSERT INTO year_end_closing_runs (id, tenant_id, fiscal_year, journal_entry_id, net_income, closed_by_user_id, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    ).bind(run_id).bind(tenant_id).bind(req.fiscal_year).bind(jid).bind(net_income).bind(actor_user_id).bind(now)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    sqlx::query(
        "UPDATE fiscal_periods SET status = 'CLOSED'::fiscal_period_status, closed_at = NOW(), closed_by_user_id = $3 \
         WHERE tenant_id = $1 AND period_year = $2 AND status = 'OPEN'",
    ).bind(tenant_id).bind(req.fiscal_year).bind(actor_user_id).execute(&mut **tx).await.map_err(map_gl_db_err)?;
    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'GL_YEAR_END_CLOSE','year_end_closing_runs',$4,'ALLOW'::audit_result,$5)",
    ).bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(run_id)
    .bind(json!({ "fiscal_year": req.fiscal_year, "net_income": net_income.to_string(), "journal_entry_id": jid }))
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(YearEndClosingRunDto { id: run_id, fiscal_year: req.fiscal_year, journal_entry_id: jid, net_income, closed_by_user_id: actor_user_id, closed_by_name: None, created_at: now })
}

pub async fn get_recurring_expense_detail_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, id: Uuid) -> AppResult<RecurringExpenseDto> {
    type Row = (Uuid, Option<Uuid>, Uuid, String, String, Decimal, String, NaiveDate, bool);
    let row: Option<Row> = sqlx::query_as(
        "SELECT r.id, r.outlet_id, r.expense_category_id, c.name, r.name, r.amount, r.cadence::text, r.next_run_date, r.is_active \
         FROM recurring_expenses r JOIN expense_categories c ON c.id = r.expense_category_id \
         WHERE r.tenant_id = $1 AND r.id = $2 AND r.deleted_at IS NULL",
    ).bind(tenant_id).bind(id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let r = row.ok_or_else(|| AppError::NotFound("Beban rutin tidak ditemukan".to_owned()))?;
    Ok(RecurringExpenseDto {
        id: r.0, outlet_id: r.1, expense_category_id: r.2, category_name: r.3,
        name: r.4, amount: r.5, cadence: r.6, next_run_date: r.7, is_active: r.8,
    })
}
