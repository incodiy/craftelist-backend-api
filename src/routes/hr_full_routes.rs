use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_ADMIN, ROLE_HR_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::entitlement_service::assert_module_access;
use crate::services::hr_full_types::{
    CashAdvanceDto, CreateAdjustmentRunRequest, CreateCashAdvanceRequest, CreateLeaveRequest,
    CreateLeaveTypeRequest, CreateOvertimeRequest, CreatePayrollComponentRequest,
    CreatePayrollRunRequest, CreateTaxTerBracketRequest, LeaveRequestDto, LeaveTypeDto,
    OvertimeRequestDto, PayrollComponentDto, PayrollRunDetailDto, PayrollRunDto,
    RequestDecisionInput, TaxTerBracketDto, UpdatePayrollComponentRequest,
};
use crate::services::hr_leave_service::{
    create_leave_request_in_tx, create_leave_type_in_tx, create_overtime_request_in_tx,
    decide_leave_request_in_tx, decide_overtime_request_in_tx, list_leave_requests_in_tx,
    list_leave_types_in_tx, list_overtime_requests_in_tx,
};
use crate::services::hr_payroll_config_service::{
    create_cash_advance_in_tx, create_payroll_component_in_tx, create_ter_bracket_in_tx,
    disburse_cash_advance_in_tx, list_cash_advances_in_tx, list_payroll_components_in_tx,
    list_ter_brackets_in_tx, update_payroll_component_in_tx,
};
use crate::services::hr_payroll_service::{
    approve_payroll_run_in_tx, build_payslip_pdf_in_tx, create_adjustment_run_in_tx,
    generate_draft_payroll_run_in_tx, get_payroll_run_detail_in_tx, list_payroll_runs_in_tx,
    pay_payroll_run_in_tx,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct StatusFilterQuery {
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TerFilterQuery {
    pub category: Option<String>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/hr/leave-types", get(list_leave_types).post(create_leave_type))
        .route("/api/v1/hr/leave-requests", get(list_leave_requests).post(create_leave_request))
        .route("/api/v1/hr/leave-requests/{id}/decision", post(decide_leave_request))
        .route("/api/v1/hr/overtime-requests", get(list_overtime_requests).post(create_overtime_request))
        .route("/api/v1/hr/overtime-requests/{id}/decision", post(decide_overtime_request))
        .route("/api/v1/hr/cash-advances", get(list_cash_advances).post(create_cash_advance))
        .route("/api/v1/hr/cash-advances/{id}/disburse", post(disburse_cash_advance))
        .route("/api/v1/hr/payroll-components", get(list_payroll_components).post(create_payroll_component))
        .route("/api/v1/hr/payroll-components/{id}", patch(update_payroll_component))
        .route("/api/v1/hr/tax-ter-brackets", get(list_ter_brackets).post(create_ter_bracket))
        .route("/api/v1/hr/payroll-runs", get(list_payroll_runs).post(create_payroll_run))
        .route("/api/v1/hr/payroll-runs/{id}", get(get_payroll_run))
        .route("/api/v1/hr/payroll-runs/{id}/approve", post(approve_payroll_run))
        .route("/api/v1/hr/payroll-runs/{id}/pay", post(pay_payroll_run))
        .route("/api/v1/hr/payroll-runs/{id}/adjustment", post(create_adjustment_run))
        .route("/api/v1/hr/payroll-items/{id}/payslip", get(download_payslip_pdf))
}

async fn guard_hr_full(state: &AppState, ctx: &TenantContext, is_mutation: bool) -> AppResult<()> {
    assert_module_access(state, ctx.tenant_id, ctx.user.user_id, "hr", ModuleTier::Full, is_mutation)
        .await?;
    Ok(())
}

async fn active_finance_tier(state: &AppState, ctx: &TenantContext) -> String {
    let ents = crate::services::entitlement_service::resolve_all_tenant_entitlements(
        state,
        ctx.tenant_id,
        ctx.user.user_id,
    )
    .await;
    match ents {
        Ok(list) => list
            .into_iter()
            .find(|e| e.module_code == "finance")
            .map(|e| e.active_tier.as_str().to_owned())
            .unwrap_or_else(|| "OFF".to_owned()),
        Err(_) => "OFF".to_owned(),
    }
}

pub async fn list_leave_types(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<LeaveTypeDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_leave_types_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar jenis cuti dimuat")))
}

pub async fn create_leave_type(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateLeaveTypeRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<LeaveTypeDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_leave_type_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Jenis cuti dibuat"))))
}

pub async fn list_leave_requests(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<StatusFilterQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<LeaveRequestDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let st = q.status.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_leave_requests_in_tx(&mut tx, ctx.tenant_id, st.as_deref()).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar pengajuan cuti dimuat")))
}

pub async fn create_leave_request(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateLeaveRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_leave_request_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Pengajuan cuti dikirim"))))
}

pub async fn decide_leave_request(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<RequestDecisionInput>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        decide_leave_request_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Keputusan cuti disimpan")))
}

pub async fn list_overtime_requests(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<StatusFilterQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<OvertimeRequestDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let st = q.status.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_overtime_requests_in_tx(&mut tx, ctx.tenant_id, st.as_deref()).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar pengajuan lembur dimuat")))
}

pub async fn create_overtime_request(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateOvertimeRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_overtime_request_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Pengajuan lembur dikirim"))))
}

pub async fn decide_overtime_request(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<RequestDecisionInput>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        decide_overtime_request_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Keputusan lembur disimpan")))
}

pub async fn list_cash_advances(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<CashAdvanceDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_cash_advances_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar kasbon dimuat")))
}

pub async fn create_cash_advance(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateCashAdvanceRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_cash_advance_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Pengajuan kasbon dibuat"))))
}

pub async fn disburse_cash_advance(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let post_cash = active_finance_tier(&state, &ctx).await != "OFF";
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        disburse_cash_advance_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, post_cash).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Kasbon dicairkan sebagai piutang karyawan")))
}

pub async fn list_payroll_components(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<PayrollComponentDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_payroll_components_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Komponen payroll dimuat")))
}

pub async fn create_payroll_component(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreatePayrollComponentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PayrollComponentDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_payroll_component_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Komponen payroll ditambahkan"))))
}

pub async fn update_payroll_component(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdatePayrollComponentRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_payroll_component_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Komponen payroll diperbarui")))
}

pub async fn list_ter_brackets(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<TerFilterQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<TaxTerBracketDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let cat = q.category.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_ter_brackets_in_tx(&mut tx, ctx.tenant_id, cat.as_deref()).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Tabel tarif TER PP 58/2023 dimuat")))
}

pub async fn create_ter_bracket(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateTaxTerBracketRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<TaxTerBracketDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_ter_bracket_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Tarif TER kustom tenant ditambahkan"))))
}

pub async fn list_payroll_runs(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<PayrollRunDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_payroll_runs_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar payroll run dimuat")))
}

pub async fn create_payroll_run(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreatePayrollRunRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PayrollRunDetailDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let detail = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((generate_draft_payroll_run_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(detail, "Draft payroll berhasil dihitung"))))
}

pub async fn get_payroll_run(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<PayrollRunDetailDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let detail = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((get_payroll_run_detail_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(detail, "Detail payroll dimuat")))
}

pub async fn approve_payroll_run(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<PayrollRunDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let fin_tier = active_finance_tier(&state, &ctx).await;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((approve_payroll_run_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, &fin_tier).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Payroll disetujui & mode posting dibekukan")))
}

pub async fn pay_payroll_run(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<PayrollRunDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((pay_payroll_run_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Payroll dibayar (append-only)")))
}

pub async fn create_adjustment_run(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<CreateAdjustmentRunRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PayrollRunDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_adjustment_run_in_tx(&mut tx, ctx.tenant_id, id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Run penyesuaian payroll dibuat"))))
}

pub async fn download_payslip_pdf(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(item_id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr_full(&state, &ctx, false).await?;
    let (filename, pdf) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((build_payslip_pdf_in_tx(&mut tx, ctx.tenant_id, item_id).await?, tx))
    })
    .await?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/pdf".to_owned()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{filename}\"")),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        pdf,
    ))
}
