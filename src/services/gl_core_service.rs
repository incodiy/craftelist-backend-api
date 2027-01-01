use std::collections::HashMap;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use craftelist_core::{STANDARD_BAKERY_COA, STANDARD_MAPPING_EVENTS};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::gl_journal_service::{assert_period_open_in_tx, create_journal_entry_in_tx};
use crate::services::gl_types::{
    map_gl_db_err, mark_finance_full_usage_in_tx, AccountMappingRuleDto, ActivateCutoverRequest,
    ChartOfAccountDto, CreateAccountRequest, CreateJournalRequest, CutoverSummaryDto,
    FiscalPeriodDto, JournalLineInputDto, UpsertMappingRuleRequest,
};
use crate::services::inventory_common::advisory_xact_lock_idem;

async fn assert_coa_owned_active(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, account_id: Uuid, field: &str) -> AppResult<()> {
    let row: Option<(bool,)> = sqlx::query_as(
        "SELECT is_active FROM chart_of_accounts WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(account_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    match row {
        Some((true,)) => Ok(()),
        Some((false,)) => Err(AppError::validation(field, "Akun CoA sedang nonaktif")),
        None => Err(AppError::NotFound("Akun CoA tidak ditemukan pada tenant ini".to_owned())),
    }
}

async fn assert_outlet_owned_gl(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, outlet_id: Uuid) -> AppResult<()> {
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM outlets WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(outlet_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    if ok.is_none() {
        return Err(AppError::NotFound("Outlet tidak ditemukan pada tenant ini".to_owned()));
    }
    Ok(())
}

/// Idempotently provisions standard bakery CoA (22 accounts) + all 18 canonical mapping rules (`ADR-025`).
pub async fn provision_default_coa_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<usize> {
    let mut code_to_id: HashMap<String, Uuid> = HashMap::new();
    let existing: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, code FROM chart_of_accounts WHERE tenant_id = $1 AND deleted_at IS NULL",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    for (id, code) in existing { code_to_id.insert(code, id); }

    for row in STANDARD_BAKERY_COA {
        if code_to_id.contains_key(row.code) { continue; }
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO chart_of_accounts (id, tenant_id, code, name, account_type, normal_balance, is_system_account, is_active) \
             VALUES ($1,$2,$3,$4,$5::account_type,$6::normal_balance,TRUE,TRUE)",
        )
        .bind(id).bind(tenant_id).bind(row.code).bind(row.name).bind(row.account_type).bind(row.normal_balance)
        .execute(&mut **tx).await.map_err(map_gl_db_err)?;
        code_to_id.insert(row.code.to_owned(), id);
    }

    for m in STANDARD_MAPPING_EVENTS {
        if let (Some(&dr_id), Some(&cr_id)) = (code_to_id.get(m.debit_code), code_to_id.get(m.credit_code)) {
            sqlx::query(
                "INSERT INTO account_mapping_rules (id, tenant_id, event_type, outlet_id, debit_account_id, credit_account_id) \
                 VALUES ($1,$2,$3,NULL,$4,$5) ON CONFLICT (tenant_id, event_type, outlet_id) DO NOTHING",
            )
            .bind(Uuid::now_v7()).bind(tenant_id).bind(m.event_type).bind(dr_id).bind(cr_id)
            .execute(&mut **tx).await.map_err(map_gl_db_err)?;
        }
    }

    let now = Utc::now().date_naive();
    sqlx::query(
        "INSERT INTO fiscal_periods (id, tenant_id, period_year, period_month, status, gl_cutover_status) \
         VALUES ($1,$2,$3,$4,'OPEN'::fiscal_period_status,'PENDING_CUTOVER'::gl_cutover_status) \
         ON CONFLICT (tenant_id, period_year, period_month) DO NOTHING",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(now.year()).bind(now.month() as i32)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(code_to_id.len())
}

pub async fn list_coa_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<Vec<ChartOfAccountDto>> {
    type CoaRow = (Uuid, String, String, String, Option<Uuid>, String, bool, bool);
    let rows: Vec<CoaRow> = sqlx::query_as(
        "SELECT id, code, name, account_type::text, parent_id, normal_balance::text, is_system_account, is_active \
         FROM chart_of_accounts WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY code ASC",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows.into_iter().map(|r| ChartOfAccountDto {
        id: r.0, code: r.1, name: r.2, account_type: r.3,
        parent_id: r.4, normal_balance: r.5, is_system_account: r.6, is_active: r.7,
    }).collect())
}

pub async fn create_account_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, req: &CreateAccountRequest) -> AppResult<ChartOfAccountDto> {
    let atype = req.account_type.trim().to_ascii_uppercase();
    if !matches!(atype.as_str(), "ASSET" | "LIABILITY" | "EQUITY" | "REVENUE" | "EXPENSE") {
        return Err(AppError::validation("account_type", "Tipe akun tidak valid"));
    }
    let nb = req.normal_balance.trim().to_ascii_uppercase();
    if !matches!(nb.as_str(), "DEBIT" | "CREDIT") {
        return Err(AppError::validation("normal_balance", "Saldo normal harus DEBIT atau CREDIT"));
    }
    let code = req.code.trim().to_owned();
    let name = ammonia::clean(req.name.trim());
    if code.is_empty() || name.is_empty() {
        return Err(AppError::validation("code", "Kode dan nama akun wajib diisi"));
    }
    if let Some(pid) = req.parent_id {
        assert_coa_owned_active(tx, tenant_id, pid, "parent_id").await?;
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO chart_of_accounts (id, tenant_id, code, name, account_type, parent_id, normal_balance, is_system_account, is_active) \
         VALUES ($1,$2,$3,$4,$5::account_type,$6,$7::normal_balance,FALSE,TRUE)",
    )
    .bind(id).bind(tenant_id).bind(&code).bind(&name).bind(&atype).bind(req.parent_id).bind(&nb)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(ChartOfAccountDto {
        id, code, name, account_type: atype, parent_id: req.parent_id,
        normal_balance: nb, is_system_account: false, is_active: true,
    })
}

pub async fn list_mapping_rules_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<Vec<AccountMappingRuleDto>> {
    type Row = (Uuid, String, Option<Uuid>, Uuid, String, String, Uuid, String, String);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT r.id, r.event_type, r.outlet_id, r.debit_account_id, d.code, d.name, \
                r.credit_account_id, c.code, c.name \
         FROM account_mapping_rules r \
         JOIN chart_of_accounts d ON d.id = r.debit_account_id \
         JOIN chart_of_accounts c ON c.id = r.credit_account_id \
         WHERE r.tenant_id = $1 ORDER BY r.event_type ASC",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows.into_iter().map(|r| {
        let is_known = STANDARD_MAPPING_EVENTS.iter().any(|e| e.event_type == r.1);
        AccountMappingRuleDto {
            id: r.0, event_type: r.1, outlet_id: r.2,
            debit_account_id: r.3, debit_account_code: r.4, debit_account_name: r.5,
            credit_account_id: r.6, credit_account_code: r.7, credit_account_name: r.8,
            wiring_status: if is_known { "AUTO_WIRED" } else { "CUSTOM" }.to_owned(),
        }
    }).collect())
}

pub async fn upsert_mapping_rule_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, req: &UpsertMappingRuleRequest) -> AppResult<()> {
    let ev = req.event_type.trim().to_ascii_lowercase();
    if ev.is_empty() { return Err(AppError::validation("event_type", "event_type wajib diisi")); }
    if req.debit_account_id == req.credit_account_id {
        return Err(AppError::validation("credit_account_id", "Akun debit dan akun kredit tidak boleh sama"));
    }
    if let Some(oid) = req.outlet_id { assert_outlet_owned_gl(tx, tenant_id, oid).await?; }
    assert_coa_owned_active(tx, tenant_id, req.debit_account_id, "debit_account_id").await?;
    assert_coa_owned_active(tx, tenant_id, req.credit_account_id, "credit_account_id").await?;
    sqlx::query(
        "INSERT INTO account_mapping_rules (id, tenant_id, event_type, outlet_id, debit_account_id, credit_account_id) \
         VALUES ($1,$2,$3,$4,$5,$6) \
         ON CONFLICT (tenant_id, event_type, outlet_id) DO UPDATE SET \
           debit_account_id = EXCLUDED.debit_account_id, credit_account_id = EXCLUDED.credit_account_id",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(&ev).bind(req.outlet_id)
    .bind(req.debit_account_id).bind(req.credit_account_id)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(())
}

pub async fn list_fiscal_periods_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<Vec<FiscalPeriodDto>> {
    type PeriodRow = (Uuid, i32, i32, String, String, Option<NaiveDate>, Option<DateTime<Utc>>);
    let rows: Vec<PeriodRow> = sqlx::query_as(
        "SELECT id, period_year, period_month, status::text, gl_cutover_status::text, gl_cutover_date, closed_at \
         FROM fiscal_periods WHERE tenant_id = $1 ORDER BY period_year DESC, period_month DESC",
    )
    .bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    Ok(rows.into_iter().map(|r| FiscalPeriodDto {
        id: r.0, period_year: r.1, period_month: r.2, status: r.3,
        gl_cutover_status: r.4, gl_cutover_date: r.5, closed_at: r.6,
    }).collect())
}

pub async fn close_fiscal_period_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, actor_user_id: Uuid, period_id: Uuid) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE fiscal_periods SET status = 'CLOSED'::fiscal_period_status, closed_at = NOW(), closed_by_user_id = $3 \
         WHERE id = $1 AND tenant_id = $2 AND status = 'OPEN'",
    )
    .bind(period_id).bind(tenant_id).bind(actor_user_id)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::Conflict("Periode fiskal sudah ditutup atau tidak ditemukan".to_owned()));
    }
    Ok(())
}

/// Real DB opening-balance snapshot for LITE -> FULL cutover wizard (`ADR-025`, `Enh-29`).
/// Excludes `CASH`, `STATIC_QRIS`, and `MANUAL_TRANSFER` from `unsettled_gateway_amount` (`P0-2`)
/// and includes open `customer_receivables` (`1200`, `P0-4`).
pub async fn get_cutover_summary_in_tx(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid) -> AppResult<CutoverSummaryDto> {
    let cutover_active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM fiscal_periods WHERE tenant_id = $1 AND gl_cutover_status = 'ACTIVE')",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let inventory_lots_value: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(remaining_value), 0) FROM inventory_lots WHERE tenant_id = $1 AND qty_remaining > 0 AND deleted_at IS NULL",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let capex_assets_cost: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(acquisition_cost), 0) FROM capex_assets WHERE tenant_id = $1 AND deleted_at IS NULL AND status <> 'DISPOSED'::capex_status",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let capex_accumulated_depreciation: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(d.amount), 0) FROM asset_depreciation_runs d \
         JOIN capex_assets c ON c.id = d.capex_asset_id AND c.tenant_id = d.tenant_id \
         WHERE d.tenant_id = $1 AND c.deleted_at IS NULL AND c.status <> 'DISPOSED'::capex_status",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let unpaid_tempo_po_amount: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(total_amount - paid_amount), 0) FROM purchase_orders \
         WHERE tenant_id = $1 AND payment_status IN ('TEMPO', 'PARTIAL') AND deleted_at IS NULL",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let unpaid_b2b_receivables_amount: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(total_amount - paid_amount), 0) FROM customer_receivables \
         WHERE tenant_id = $1 AND status IN ('OPEN','PARTIAL','OVERDUE') AND deleted_at IS NULL",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    let active_cash_advances: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(remaining_balance), 0) FROM employee_cash_advances WHERE tenant_id = $1 AND status = 'DISBURSED'",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    // Only online gateway channels (`T+1/T+2`) belong in account `1110`; negate REFUND, exclude DP_FORFEIT & reversed settlements.
    let unsettled_gateway_amount: Decimal = sqlx::query_scalar(
        "SELECT COALESCE(SUM(CASE \
            WHEN op.payment_kind = 'REFUND'::order_payment_kind THEN -op.amount \
            WHEN op.payment_kind = 'DP_FORFEIT'::order_payment_kind THEN 0 \
            ELSE op.amount END), 0) \
         FROM order_payments op \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         WHERE op.tenant_id = $1 AND op.verification_status IN ('AUTO_VERIFIED', 'VERIFIED') \
           AND pm.channel_type IN ('DYNAMIC_QRIS'::payment_channel_type, 'VIRTUAL_ACCOUNT'::payment_channel_type, 'EWALLET'::payment_channel_type) \
           AND NOT EXISTS( \
               SELECT 1 FROM gateway_settlement_items gsi \
               JOIN gateway_settlements gs ON gs.id = gsi.settlement_id AND gs.tenant_id = gsi.tenant_id \
               WHERE gsi.tenant_id = op.tenant_id AND gsi.order_payment_id = op.id \
                 AND gs.reversal_of_id IS NULL \
                 AND NOT EXISTS (SELECT 1 FROM gateway_settlements rev WHERE rev.tenant_id = gs.tenant_id AND rev.reversal_of_id = gs.id) \
           )",
    ).bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;

    Ok(CutoverSummaryDto {
        gl_cutover_status: if cutover_active { "ACTIVE" } else { "PENDING_CUTOVER" }.to_owned(),
        inventory_lots_value,
        capex_assets_cost,
        capex_accumulated_depreciation,
        capex_net_book_value: (capex_assets_cost - capex_accumulated_depreciation).max(Decimal::ZERO),
        unpaid_tempo_po_amount,
        unpaid_b2b_receivables_amount,
        active_cash_advances,
        unsettled_gateway_amount,
    })
}

pub async fn activate_cutover_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &ActivateCutoverRequest,
) -> AppResult<Uuid> {
    if req.opening_cash_balance < Decimal::ZERO {
        return Err(AppError::validation("opening_cash_balance", "Saldo awal kas tidak boleh negatif"));
    }
    advisory_xact_lock_idem(tx, tenant_id, "gl-cutover", &req.idempotency_key).await?;
    if let Some((jid,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM journal_entries WHERE tenant_id = $1 AND entry_source = 'GL_CUTOVER' AND idempotency_key = $2 LIMIT 1",
    ).bind(tenant_id).bind(req.idempotency_key.trim()).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)? {
        return Ok(jid);
    }
    let summary = get_cutover_summary_in_tx(tx, tenant_id).await?;
    if summary.gl_cutover_status == "ACTIVE" {
        return Err(AppError::Conflict("Cutover GL sudah aktif. Tidak dapat memposting ulang saldo awal.".to_owned()));
    }
    assert_period_open_in_tx(tx, tenant_id, req.cutover_date).await?;

    let codes = ["1100", "1110", "1200", "1210", "1300", "1500", "1510", "2100", "3100"];
    let coa_rows: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT code, id FROM chart_of_accounts WHERE tenant_id = $1 AND code = ANY($2) AND deleted_at IS NULL",
    ).bind(tenant_id).bind(&codes[..]).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    let cmap: HashMap<String, Uuid> = coa_rows.into_iter().collect();
    let get_acc = |code: &str| -> AppResult<Uuid> {
        cmap.get(code).copied().ok_or_else(|| AppError::validation("coa", format!("Akun {code} belum tersedia. Jalankan Provision CoA terlebih dahulu.")))
    };

    let mut lines = Vec::new();
    let mut net_eq = Decimal::ZERO;
    for (code, amt, memo) in [
        ("1100", req.opening_cash_balance, "Saldo awal kas bisnis"),
        ("1300", summary.inventory_lots_value, "Saldo awal persediaan FEFO"),
        ("1110", summary.unsettled_gateway_amount, "Saldo awal gateway in-transit T+0"),
        ("1200", summary.unpaid_b2b_receivables_amount, "Saldo awal piutang B2B"),
        ("1210", summary.active_cash_advances, "Saldo awal kasbon karyawan"),
        ("1500", summary.capex_assets_cost, "Saldo awal aset tetap CapEx"),
    ] {
        if amt > Decimal::ZERO {
            lines.push(JournalLineInputDto { account_id: get_acc(code)?, outlet_id: None, debit: amt, credit: Decimal::ZERO, memo: Some(memo.to_owned()) });
            net_eq += amt;
        }
    }
    for (code, amt, memo) in [
        ("1510", summary.capex_accumulated_depreciation, "Saldo awal akumulasi penyusutan CapEx"),
        ("2100", summary.unpaid_tempo_po_amount, "Saldo awal utang PO TEMPO"),
    ] {
        if amt > Decimal::ZERO {
            lines.push(JournalLineInputDto { account_id: get_acc(code)?, outlet_id: None, debit: Decimal::ZERO, credit: amt, memo: Some(memo.to_owned()) });
            net_eq -= amt;
        }
    }
    let eq_acc = get_acc("3100")?;
    if net_eq > Decimal::ZERO {
        lines.push(JournalLineInputDto { account_id: eq_acc, outlet_id: None, debit: Decimal::ZERO, credit: net_eq, memo: Some("Ekuitas saldo awal cutover".to_owned()) });
    } else if net_eq < Decimal::ZERO {
        lines.push(JournalLineInputDto { account_id: eq_acc, outlet_id: None, debit: -net_eq, credit: Decimal::ZERO, memo: Some("Defisit ekuitas saldo awal cutover".to_owned()) });
    }

    sqlx::query(
        "INSERT INTO fiscal_periods (id, tenant_id, period_year, period_month, status, gl_cutover_status, gl_cutover_date) \
         VALUES ($1,$2,$3,$4,'OPEN'::fiscal_period_status,'ACTIVE'::gl_cutover_status,$5) \
         ON CONFLICT (tenant_id, period_year, period_month) DO UPDATE SET \
           gl_cutover_status = 'ACTIVE'::gl_cutover_status, gl_cutover_date = EXCLUDED.gl_cutover_date",
    ).bind(Uuid::now_v7()).bind(tenant_id).bind(req.period_year).bind(req.period_month).bind(req.cutover_date)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    let j_id = if lines.len() >= 2 {
        create_journal_entry_in_tx(tx, tenant_id, actor_user_id, &CreateJournalRequest {
            entry_date: req.cutover_date, entry_source: "GL_CUTOVER".to_owned(),
            description: "Jurnal saldo awal cutover LITE ke FULL".to_owned(),
            post_immediately: true, idempotency_key: req.idempotency_key.clone(), lines,
        }).await?
    } else {
        Uuid::nil()
    };
    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok(j_id)
}
