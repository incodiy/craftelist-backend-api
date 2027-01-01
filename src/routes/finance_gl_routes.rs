use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_tenant_tx};
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_FINANCE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::gl_update_service::{
    delete_recurring_expense_in_tx, get_account_ledger_in_tx, get_gateway_settlement_detail_in_tx,
    update_account_in_tx, update_receivable_in_tx, update_recurring_expense_in_tx,
    AccountLedgerLineDto, GatewaySettlementDetailDto, UpdateAccountRequest,
    UpdateReceivableRequest, UpdateRecurringExpenseRequest,
};
use crate::services::entitlement_service::assert_module_access;
use crate::services::gl_ar_gateway_service::{
    create_gateway_settlement_in_tx, create_receivable_in_tx, create_recurring_expense_in_tx,
    list_depreciation_runs_in_tx, list_gateway_settlements_in_tx, list_receivables_in_tx,
    list_recurring_expenses_in_tx, pay_receivable_in_tx, run_monthly_depreciation_in_tx,
};
use crate::services::gl_core_service::{
    activate_cutover_in_tx, close_fiscal_period_in_tx, create_account_in_tx,
    get_cutover_summary_in_tx, list_coa_in_tx, list_fiscal_periods_in_tx, list_mapping_rules_in_tx,
    provision_default_coa_in_tx, upsert_mapping_rule_in_tx,
};
use crate::services::gl_journal_service::{
    create_journal_entry_in_tx, get_inventory_gl_reconciliation_in_tx, get_trial_balance_in_tx,
    list_journal_entries_in_tx, reverse_journal_entry_in_tx,
};
use crate::services::gl_types::{
    AccountMappingRuleDto, ActivateCutoverRequest, AssetDepreciationRunDto, ChartOfAccountDto,
    CreateAccountRequest, CreateGatewaySettlementRequest, CreateJournalRequest,
    CreateReceivableRequest, CreateRecurringExpenseRequest, CustomerReceivableDto,
    CutoverSummaryDto, FiscalPeriodDto, GatewaySettlementDto, InventoryGlReconciliationDto,
    JournalEntryDto, PayReceivableRequest, RecurringExpenseDto, RunDepreciationRequest,
    TrialBalanceRowDto, UpsertMappingRuleRequest,
};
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
        .route("/api/v1/finance/gl/journals", get(list_journals).post(create_journal))
        .route("/api/v1/finance/gl/journals/{id}/reverse", post(reverse_journal))
        .route("/api/v1/finance/gl/trial-balance", get(get_trial_balance))
        .route("/api/v1/finance/gl/inventory-reconciliation", get(get_inv_recon))
        .route("/api/v1/finance/gl/depreciations", get(list_depreciations).post(run_depreciation))
        .route("/api/v1/finance/gl/recurring-expenses", get(list_recurring).post(create_recurring))
        .route("/api/v1/finance/gl/recurring-expenses/{id}", patch(update_recurring).delete(delete_recurring))
        .route("/api/v1/finance/gl/receivables", get(list_receivables).post(create_receivable))
        .route("/api/v1/finance/gl/receivables/{id}", patch(update_receivable))
        .route("/api/v1/finance/gl/receivables/{id}/pay", post(pay_receivable))
        .route("/api/v1/finance/reconciliation/settlements", get(list_settlements).post(create_settlement))
        .route("/api/v1/finance/reconciliation/settlements/{id}", get(get_settlement_detail))
}

async fn guard_fin_full(state: &AppState, ctx: &TenantContext, is_mutation: bool) -> AppResult<()> {
    // Strictly OWNER & FINANCE_ADMIN only (ZERO access for HR_ADMIN, CASHIER, ADMIN_OUTLET)
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_FINANCE_ADMIN])?;
    assert_module_access(state, ctx.tenant_id, ctx.user.user_id, "finance", ModuleTier::Full, is_mutation)
        .await?;
    Ok(())
}

pub async fn provision_coa(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    guard_fin_full(&state, &ctx, true).await?;
    let count = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((provision_default_coa_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "accounts_count": count }), "CoA standar bakery & 16 mapping siap")))
}

pub async fn list_coa(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<ChartOfAccountDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_coa_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Bagan akun (CoA) dimuat")))
}

pub async fn create_account(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateAccountRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<ChartOfAccountDto>>)> {
    guard_fin_full(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_account_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Akun baru ditambahkan"))))
}

pub async fn list_mappings(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<AccountMappingRuleDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_mapping_rules_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Aturan pemetaan 16 event dimuat")))
}

pub async fn upsert_mapping(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<UpsertMappingRuleRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        upsert_mapping_rule_in_tx(&mut tx, ctx.tenant_id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Aturan pemetaan diperbarui")))
}

pub async fn list_periods(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<FiscalPeriodDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_fiscal_periods_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Periode fiskal dimuat")))
}

pub async fn close_period(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        close_fiscal_period_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Periode fiskal ditutup (CLOSED)")))
}

pub async fn get_cutover(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<CutoverSummaryDto>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((get_cutover_summary_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan saldo awal cutover dimuat")))
}

pub async fn activate_cutover(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<ActivateCutoverRequest>) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    guard_fin_full(&state, &ctx, true).await?;
    let jid = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((activate_cutover_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "journal_entry_id": jid }), "Cutover GL aktif")))
}

pub async fn list_journals(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<JournalEntryDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_journal_entries_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar jurnal GL dimuat")))
}

pub async fn create_journal(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateJournalRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_full(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_journal_entry_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Jurnal GL disimpan"))))
}

pub async fn reverse_journal(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_full(&state, &ctx, true).await?;
    let rev_id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((reverse_journal_entry_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": rev_id }), "Jurnal pembalik dibuat"))))
}

pub async fn get_trial_balance(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<TrialBalanceRowDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((get_trial_balance_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Neraca saldo dimuat")))
}

pub async fn get_inv_recon(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<InventoryGlReconciliationDto>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((get_inventory_gl_reconciliation_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Rekonsiliasi persediaan vs GL dimuat")))
}

pub async fn list_depreciations(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<AssetDepreciationRunDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_depreciation_runs_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Riwayat penyusutan aset dimuat")))
}

pub async fn run_depreciation(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<RunDepreciationRequest>) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_FINANCE_ADMIN])?;
    let ent = assert_module_access(&state, ctx.tenant_id, ctx.user.user_id, "finance", ModuleTier::Full, true).await?;
    let allow_dep = ent.config.get("allow_capex_depreciation").and_then(|v| v.as_bool()).unwrap_or(false);
    if !allow_dep {
        return Err(crate::error::AppError::forbidden_code(
            "CAPEX_DEPRECIATION_LOCKED",
            "Fitur penyusutan aset tetap otomatis (allow_capex_depreciation) belum diaktifkan pada paket tenant ini.",
        ));
    }
    let summary = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((run_monthly_depreciation_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({
            "processed_assets": summary.processed_assets,
            "skipped_assets": summary.skipped_assets,
            "total_amount": summary.total_amount.to_string(),
        }),
        "Penyusutan bulanan diproses",
    )))
}

pub async fn list_recurring(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<RecurringExpenseDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_recurring_expenses_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Beban rutin dimuat")))
}

pub async fn create_recurring(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateRecurringExpenseRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_full(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_recurring_expense_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Beban rutin ditambahkan"))))
}

pub async fn list_receivables(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<CustomerReceivableDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_receivables_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar piutang B2B dimuat")))
}

pub async fn create_receivable(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateReceivableRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_full(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_receivable_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Piutang B2B dibuat"))))
}

pub async fn pay_receivable(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<PayReceivableRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        pay_receivable_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Pembayaran piutang dicatat")))
}

pub async fn list_settlements(State(state): State<AppState>, ctx: TenantContext) -> AppResult<Json<ApiEnvelope<Vec<GatewaySettlementDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_gateway_settlements_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(data, "Riwayat settlement gateway dimuat")))
}

pub async fn create_settlement(State(state): State<AppState>, ctx: TenantContext, Json(req): Json<CreateGatewaySettlementRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    guard_fin_full(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_gateway_settlement_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Settlement gateway direkonsiliasi"))))
}

#[derive(Debug, Deserialize)]
pub struct LedgerPaginationQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

pub async fn update_account(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateAccountRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_account_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Akun CoA diperbarui")))
}

pub async fn get_account_ledger(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Query(q): Query<LedgerPaginationQuery>) -> AppResult<Json<ApiEnvelope<Vec<AccountLedgerLineDto>>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let (items, total) = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((get_account_ledger_in_tx(&mut tx, ctx.tenant_id, id, page, per_page).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(items, PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 }, "Buku besar akun dimuat")))
}

pub async fn update_recurring(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateRecurringExpenseRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_recurring_expense_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Beban rutin diperbarui")))
}

pub async fn delete_recurring(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_recurring_expense_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Beban rutin dihapus")))
}

pub async fn update_receivable(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateReceivableRequest>) -> AppResult<Json<ApiEnvelope<()>>> {
    guard_fin_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_receivable_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok((), "Piutang B2B diperbarui")))
}

pub async fn get_settlement_detail(State(state): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<GatewaySettlementDetailDto>>> {
    guard_fin_full(&state, &ctx, false).await?;
    let dto = with_tenant_readonly_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, 5_000, move |mut tx| async move {
        Ok((get_gateway_settlement_detail_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail settlement gateway dimuat")))
}
