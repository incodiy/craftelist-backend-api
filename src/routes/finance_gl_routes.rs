use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::entitlement_service::assert_module_access;
use crate::services::gl_ar_gateway_service::{
    create_recurring_expense_in_tx, list_depreciation_runs_in_tx, list_recurring_expenses_in_tx,
    pay_receivable_in_tx, run_monthly_depreciation_in_tx,
};
use crate::services::receivable_ops_service::{create_ar_invoice_in_tx, CreateArInvoiceRequest};
use crate::services::receivable_service::{list_receivables_paginated_in_tx, ReceivableListFilter};
use crate::services::gl_closing_service::{
    delete_draft_journal_in_tx, enrich_closing_actors, enrich_journal_actors,
    get_recurring_expense_detail_in_tx, list_year_end_closings_in_tx, post_draft_journal_in_tx,
    preview_year_end_closing_in_tx, reverse_journal_entry_in_tx, run_year_end_closing_in_tx,
};
use crate::services::gl_core_service::{
    activate_cutover_in_tx, close_fiscal_period_in_tx, create_account_in_tx,
    get_cutover_summary_in_tx, list_coa_in_tx, list_fiscal_periods_in_tx, list_mapping_rules_in_tx,
    provision_default_coa_in_tx, upsert_mapping_rule_in_tx,
};
use crate::services::gl_journal_service::{
    create_journal_entry_in_tx, get_inventory_gl_reconciliation_in_tx, get_trial_balance_in_tx,
    list_journal_entries_in_tx,
};
use crate::services::gl_types::{
    AccountMappingRuleDto, ActivateCutoverRequest, AssetDepreciationRunDto, ChartOfAccountDto,
    CreateAccountRequest, CreateJournalRequest, CreateReceivableRequest,
    CreateRecurringExpenseRequest, CustomerReceivableDto, CutoverSummaryDto, FiscalPeriodDto,
    InventoryGlReconciliationDto, JournalEntryDto, JournalListFilter, PayReceivableRequest,
    RecurringExpenseDto, ReverseJournalRequest, RunDepreciationRequest, RunYearEndClosingRequest,
    TrialBalanceRowDto, UpsertMappingRuleRequest, YearEndClosingPreviewDto, YearEndClosingRunDto,
};
use crate::services::gl_update_service::{
    delete_recurring_expense_in_tx, get_account_ledger_in_tx, update_account_in_tx,
    update_receivable_in_tx, update_recurring_expense_in_tx, AccountLedgerLineDto,
    UpdateAccountRequest, UpdateReceivableRequest, UpdateRecurringExpenseRequest,
};
use crate::services::tenant_rbac_defs::{
    PERM_FIN_CLOSE_PERIOD, PERM_FIN_MANAGE_GL, PERM_FIN_VIEW_GL,
};
use crate::services::tenant_rbac_service::ensure_finance_perm_in_tx;
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/finance/gl/provision", post(provision_coa))
        .route("/api/v1/finance/gl/coa", get(list_coa).post(create_account))
        .route("/api/v1/finance/gl/coa/{id}", patch(update_account))
        .route("/api/v1/finance/gl/accounts/{id}/ledger", get(get_account_ledger))
        .route("/api/v1/finance/gl/mappings", get(list_mappings).post(upsert_mapping))
        .route("/api/v1/finance/gl/periods", get(list_periods))
        .route("/api/v1/finance/gl/periods/{id}/close", post(close_period))
        .route("/api/v1/finance/gl/cutover", get(get_cutover).post(activate_cutover))
        .route("/api/v1/finance/gl/year-end-close/preview", get(preview_year_end_close))
        .route("/api/v1/finance/gl/year-end-close", get(list_year_end_closes).post(run_year_end_close))
        .route("/api/v1/finance/gl/journals", get(list_journals).post(create_journal))
        .route("/api/v1/finance/gl/journals/{id}", delete(delete_draft_journal))
        .route("/api/v1/finance/gl/journals/{id}/post", post(post_draft_journal))
        .route("/api/v1/finance/gl/journals/{id}/reverse", post(reverse_journal))
        .route("/api/v1/finance/gl/trial-balance", get(get_trial_balance))
        .route("/api/v1/finance/gl/inventory-reconciliation", get(get_inv_recon))
        .route("/api/v1/finance/gl/depreciations", get(list_depreciations).post(run_depreciation))
        .route("/api/v1/finance/gl/recurring-expenses", get(list_recurring).post(create_recurring))
        .route("/api/v1/finance/gl/recurring-expenses/{id}", get(get_recurring_detail).patch(update_recurring).delete(delete_recurring))
        .route("/api/v1/finance/gl/receivables", get(list_receivables).post(create_receivable))
        .route("/api/v1/finance/gl/receivables/{id}", patch(update_receivable))
        .route("/api/v1/finance/gl/receivables/{id}/pay", post(pay_receivable))
}

#[derive(Debug, Deserialize)]
pub struct LedgerPaginationQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
}

#[derive(Debug, Deserialize)]
pub struct ListJournalsQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub status: Option<String>,
    pub entry_source: Option<String>,
    pub search: Option<String>,
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct TrialBalanceQuery {
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct YearQuery {
    pub fiscal_year: i32,
}

async fn guard_fin_gl(state: &AppState, ctx: &TenantContext, perm: &'static str, is_mutation: bool) -> AppResult<serde_json::Value> {
    let ent = assert_module_access(state, ctx.tenant_id, ctx.user.user_id, "finance", ModuleTier::Full, is_mutation).await?;
    let role = ctx.role.clone();
    let is_sup = ctx.user.is_superadmin;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_finance_perm_in_tx(&mut tx, ctx.tenant_id, &role, is_sup, perm, "Anda tidak memiliki izin mengakses Akuntansi GL").await?;
        Ok(((), tx))
    }).await?;
    Ok(ent.config)
}

pub async fn provision_coa(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    let count = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((provision_default_coa_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "accounts_count": count }), "CoA standar bakery & 18 mapping siap")))
}

pub async fn list_coa(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<ChartOfAccountDto>>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_coa_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Bagan akun (CoA) dimuat")))
}

pub async fn create_account(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateAccountRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<ChartOfAccountDto>>)> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_account_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Akun baru ditambahkan"))))
}

pub async fn list_mappings(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<AccountMappingRuleDto>>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_mapping_rules_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Aturan pemetaan 18 event dimuat")))
}

pub async fn upsert_mapping(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<UpsertMappingRuleRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        upsert_mapping_rule_in_tx(&mut tx, ctx.tenant_id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Aturan pemetaan diperbarui")))
}

pub async fn list_periods(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<FiscalPeriodDto>>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_fiscal_periods_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Periode fiskal dimuat")))
}

pub async fn close_period(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_CLOSE_PERIOD, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        close_fiscal_period_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Periode fiskal ditutup (CLOSED)")))
}

pub async fn get_cutover(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<CutoverSummaryDto>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((get_cutover_summary_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan saldo awal cutover dimuat")))
}

pub async fn activate_cutover(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<ActivateCutoverRequest>) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_CLOSE_PERIOD, true).await?;
    let jid = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((activate_cutover_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "journal_entry_id": jid }), "Cutover GL aktif")))
}

pub async fn preview_year_end_close(State(state): State<AppState>, ctx: TenantContext, Query(q): Query<YearQuery>) -> AppResult<Json<ApiEnvelope<YearEndClosingPreviewDto>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let dto = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((preview_year_end_closing_in_tx(&mut tx, ctx.tenant_id, q.fiscal_year).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Pratinjau tutup buku tahunan dimuat")))
}

pub async fn list_year_end_closes(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<YearEndClosingRunDto>>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let mut data = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((list_year_end_closings_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    enrich_closing_actors(&state.pg, &mut data).await?;
    Ok(Json(ApiEnvelope::ok(data, "Riwayat tutup buku tahunan dimuat")))
}

pub async fn run_year_end_close(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<RunYearEndClosingRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<YearEndClosingRunDto>>)> {
    let cfg = guard_fin_gl(&state, &ctx, PERM_FIN_CLOSE_PERIOD, true).await?;
    if !cfg.get("allow_year_end_closing").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err(AppError::forbidden_code("YEAR_END_CLOSING_LOCKED", "Fitur tutup buku tahunan (allow_year_end_closing) belum diaktifkan pada paket tenant ini."));
    }
    let mut dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((run_year_end_closing_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    enrich_closing_actors(&state.pg, std::slice::from_mut(&mut dto)).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Tutup buku tahunan selesai"))))
}

pub async fn list_journals(State(state): State<AppState>, ctx: TenantContext, Query(q): Query<ListJournalsQuery>) -> AppResult<Json<ApiEnvelope<Vec<JournalEntryDto>>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let filter = JournalListFilter {
        date_from: q.date_from, date_to: q.date_to, status: q.status,
        entry_source: q.entry_source, search: q.search, outlet_id: q.outlet_id,
    };
    let (mut data, total) = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((list_journal_entries_in_tx(&mut tx, ctx.tenant_id, &filter, page, per_page).await?, tx))
    }).await?;
    enrich_journal_actors(&state.pg, &mut data).await?;
    Ok(Json(ApiEnvelope::ok_paginated(data, PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 }, "Daftar jurnal GL dimuat")))
}

pub async fn create_journal(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateJournalRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_journal_entry_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Jurnal GL disimpan"))))
}

pub async fn post_draft_journal(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        post_draft_journal_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Jurnal draf berhasil diposting")))
}

pub async fn delete_draft_journal(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_draft_journal_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Jurnal draf dihapus")))
}

pub async fn reverse_journal(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<ReverseJournalRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    let rev_id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((reverse_journal_entry_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": rev_id }), "Jurnal pembalik dibuat"))))
}

pub async fn get_trial_balance(State(state): State<AppState>, ctx: TenantContext, Query(q): Query<TrialBalanceQuery>) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let (rows, summary) = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((get_trial_balance_in_tx(&mut tx, ctx.tenant_id, q.date_from, q.date_to, q.outlet_id).await?, tx))
    }).await?;
    let _ = std::marker::PhantomData::<TrialBalanceRowDto>;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "rows": rows, "summary": summary }), "Neraca saldo dimuat")))
}

pub async fn get_inv_recon(State(state): State<AppState>, ctx: TenantContext, Query(q): Query<TrialBalanceQuery>) -> AppResult<Json<ApiEnvelope<InventoryGlReconciliationDto>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((get_inventory_gl_reconciliation_in_tx(&mut tx, ctx.tenant_id, q.outlet_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Rekonsiliasi persediaan vs GL dimuat")))
}

pub async fn list_depreciations(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<AssetDepreciationRunDto>>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_depreciation_runs_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Riwayat penyusutan aset dimuat")))
}

pub async fn run_depreciation(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<RunDepreciationRequest>) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    let cfg = guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    if !cfg.get("allow_capex_depreciation").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err(AppError::forbidden_code("CAPEX_DEPRECIATION_LOCKED", "Fitur penyusutan aset tetap otomatis (allow_capex_depreciation) belum diaktifkan pada paket tenant ini."));
    }
    let summary = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((run_monthly_depreciation_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({
        "processed_assets": summary.processed_assets,
        "skipped_assets": summary.skipped_assets,
        "total_amount": summary.total_amount.to_string(),
    }), "Penyusutan bulanan diproses")))
}

pub async fn list_recurring(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<RecurringExpenseDto>>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_recurring_expenses_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Beban rutin dimuat")))
}

pub async fn get_recurring_detail(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<RecurringExpenseDto>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let dto = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((get_recurring_expense_detail_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail beban rutin dimuat")))
}

pub async fn create_recurring(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateRecurringExpenseRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_recurring_expense_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Beban rutin ditambahkan"))))
}

/// Deprecated alias: delegates to canonical `Enh-27` `list_receivables_paginated_in_tx`
/// with dynamic `OVERDUE`, strict outlet scoping, and `allow_b2b_ar` entitlement check.
pub async fn list_receivables(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<CustomerReceivableDto>>>> {
    let cfg = guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    if !cfg.get("allow_b2b_ar").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err(AppError::forbidden_code("B2B_AR_LOCKED", "Fitur Piutang B2B (allow_b2b_ar) belum diaktifkan pada paket tenant ini."));
    }
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let (enforce, allowed) = crate::services::tenant_rbac_service::resolve_strict_outlet_scope_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, None,
        ).await?;
        let (items, _) = list_receivables_paginated_in_tx(
            &mut tx,
            ctx.tenant_id,
            ReceivableListFilter {
                enforce_outlet_scope: enforce, allowed_outlets: &allowed, search: None,
                overdue_only: false, include_settled: true, aging_bucket: None,
                due_from: None, due_to: None, page: 1, per_page: 100,
            },
        ).await?;
        let mapped = items.into_iter().map(|r| CustomerReceivableDto {
            id: r.id, customer_id: r.customer_id, customer_name: r.customer_name,
            invoice_no: r.invoice_no, due_date: r.due_date, total_amount: r.total_amount,
            paid_amount: r.paid_amount, status: r.effective_status, notes: r.notes,
        }).collect();
        Ok((mapped, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar piutang B2B dimuat")))
}

/// Deprecated alias: delegates to canonical `Enh-27` `create_ar_invoice_in_tx` (audit log + GL auto-post).
pub async fn create_receivable(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateReceivableRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    let cfg = guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    if !cfg.get("allow_b2b_ar").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err(AppError::forbidden_code("B2B_AR_LOCKED", "Fitur Piutang B2B (allow_b2b_ar) belum diaktifkan pada paket tenant ini."));
    }
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let dto = CreateArInvoiceRequest {
            customer_id: req.customer_id, outlet_id: None, order_id: req.order_id,
            invoice_no: req.invoice_no, due_date: req.due_date,
            total_amount: req.total_amount, notes: req.notes,
        };
        Ok((create_ar_invoice_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &dto).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Piutang B2B dibuat"))))
}

pub async fn pay_receivable(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<PayReceivableRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    let cfg = guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    if !cfg.get("allow_b2b_ar").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err(AppError::forbidden_code("B2B_AR_LOCKED", "Fitur Piutang B2B (allow_b2b_ar) belum diaktifkan pada paket tenant ini."));
    }
    let idem = format!("gl-ar-pay-{id}-{}", Uuid::now_v7().simple());
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        pay_receivable_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, &idem, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Pembayaran piutang dicatat")))
}

pub async fn update_account(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateAccountRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_account_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Akun CoA diperbarui")))
}

pub async fn get_account_ledger(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Query(q): Query<LedgerPaginationQuery>) -> AppResult<Json<ApiEnvelope<Vec<AccountLedgerLineDto>>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_VIEW_GL, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let (items, total) = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((get_account_ledger_in_tx(&mut tx, ctx.tenant_id, id, q.date_from, q.date_to, page, per_page).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(items, PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 }, "Buku besar akun dimuat")))
}

pub async fn update_recurring(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateRecurringExpenseRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_recurring_expense_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Beban rutin diperbarui")))
}

pub async fn delete_recurring(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_recurring_expense_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Beban rutin dihapus")))
}

pub async fn update_receivable(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateReceivableRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    let cfg = guard_fin_gl(&state, &ctx, PERM_FIN_MANAGE_GL, true).await?;
    if !cfg.get("allow_b2b_ar").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err(AppError::forbidden_code("B2B_AR_LOCKED", "Fitur Piutang B2B (allow_b2b_ar) belum diaktifkan pada paket tenant ini."));
    }
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_receivable_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Piutang B2B diperbarui")))
}
