use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use craftelist_core::ModuleTier;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_ADMIN, ROLE_HR_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::entitlement_service::assert_module_access;
use crate::services::hr_attendance_service::{
    create_kiosk_device_in_tx, list_attendance_logs_in_tx, list_kiosk_devices_in_tx,
    list_schedules_in_tx, record_manual_attendance_in_tx, revoke_kiosk_device_in_tx,
    upsert_schedule_in_tx,
};
use crate::services::hr_employee_service::{
    create_employee_in_tx, get_employee_in_tx, list_employees_in_tx, rotate_employee_qr_in_tx,
    update_employee_in_tx,
};
use crate::services::hr_org_service::{
    create_department_in_tx, create_job_position_in_tx, create_shift_template_in_tx,
    create_tenant_holiday_in_tx, delete_department_in_tx, list_departments_in_tx,
    list_holidays_in_tx, list_job_positions_in_tx, list_shift_templates_in_tx,
};
use crate::services::hr_types::{
    AttendanceLogDto, CreateEmployeeRequest, CreateKioskDeviceRequest, CreatePublicHolidayRequest,
    DepartmentDto, EmployeeDto, EmployeeQrTokenDto, EmployeeScheduleDto, JobPositionDto,
    KioskDeviceCreatedDto, KioskDeviceDto, ManualAttendanceRequest, PublicHolidayDto,
    UpdateEmployeeRequest, UpsertDepartmentRequest, UpsertEmployeeScheduleRequest,
    UpsertJobPositionRequest, UpsertWorkShiftTemplateRequest, WorkShiftTemplateDto,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct EmployeeListQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub outlet_id: Option<Uuid>,
    pub department_id: Option<Uuid>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DateRangeQuery {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct OptionalOutletQuery {
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct HolidayQuery {
    pub year: Option<i32>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/hr/departments", get(list_departments).post(create_department))
        .route("/api/v1/hr/departments/{id}", delete(delete_department))
        .route("/api/v1/hr/positions", get(list_positions).post(create_position))
        .route("/api/v1/hr/shifts", get(list_shifts).post(create_shift))
        .route("/api/v1/hr/holidays", get(list_holidays).post(create_holiday))
        .route("/api/v1/hr/employees", get(list_employees).post(create_employee))
        .route("/api/v1/hr/employees/{id}", get(get_employee).patch(update_employee))
        .route("/api/v1/hr/employees/{id}/rotate-qr", post(rotate_employee_qr))
        .route("/api/v1/hr/kiosk-devices", get(list_kiosk_devices).post(create_kiosk_device))
        .route("/api/v1/hr/kiosk-devices/{id}/revoke", post(revoke_kiosk_device))
        .route("/api/v1/hr/schedules", get(list_schedules).post(upsert_schedule))
        .route("/api/v1/hr/attendance", get(list_attendance).post(record_manual_attendance))
}

async fn guard_hr(state: &AppState, ctx: &TenantContext, is_mutation: bool) -> AppResult<Option<u64>> {
    let dto = assert_module_access(
        state,
        ctx.tenant_id,
        ctx.user.user_id,
        "hr",
        ModuleTier::Lite,
        is_mutation,
    )
    .await?;
    Ok(dto.config.get("max_employees").and_then(|v| v.as_u64()))
}

pub async fn list_departments(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<DepartmentDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_departments_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar departemen berhasil dimuat")))
}

pub async fn create_department(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertDepartmentRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<DepartmentDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_department_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Departemen dibuat"))))
}

pub async fn delete_department(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_department_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Departemen dihapus")))
}

pub async fn list_positions(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<JobPositionDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_job_positions_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar jabatan berhasil dimuat")))
}

pub async fn create_position(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertJobPositionRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<JobPositionDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_job_position_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Jabatan dibuat"))))
}

pub async fn list_shifts(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<WorkShiftTemplateDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_shift_templates_in_tx(&mut tx, ctx.tenant_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar template shift berhasil dimuat")))
}

pub async fn create_shift(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertWorkShiftTemplateRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<WorkShiftTemplateDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_shift_template_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Template shift dibuat"))))
}

pub async fn list_holidays(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<HolidayQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PublicHolidayDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_holidays_in_tx(&mut tx, ctx.tenant_id, q.year).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar hari libur berhasil dimuat")))
}

pub async fn create_holiday(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreatePublicHolidayRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PublicHolidayDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_tenant_holiday_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Hari libur tenant ditambahkan"))))
}

pub async fn list_employees(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<EmployeeListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<EmployeeDto>>>> {
    // Employee PII hints & base salary strictly restricted to OWNER & HR_ADMIN
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let status = q.status.map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty());
    let (items, total) = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_employees_in_tx(&mut tx, ctx.tenant_id, q.outlet_id, q.department_id, status.as_deref(), page, per_page).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta { current_page: page as u64, per_page: per_page as u64, total: total.max(0) as u64 },
        "Daftar karyawan berhasil dimuat",
    )))
}

pub async fn get_employee(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<EmployeeDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((get_employee_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail karyawan berhasil dimuat")))
}

pub async fn create_employee(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateEmployeeRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<EmployeeDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    let max_emp = guard_hr(&state, &ctx, true).await?;
    let key = state.config.data_encryption_key;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_employee_in_tx(&mut tx, ctx.tenant_id, &key, max_emp, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Data karyawan ditambahkan"))))
}

pub async fn update_employee(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateEmployeeRequest>,
) -> AppResult<Json<ApiEnvelope<EmployeeDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let key = state.config.data_encryption_key;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((update_employee_in_tx(&mut tx, ctx.tenant_id, id, &key, &req).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Data karyawan diperbarui")))
}

pub async fn rotate_employee_qr(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<EmployeeQrTokenDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((rotate_employee_qr_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Token QR kiosk karyawan diterbitkan (hanya ditampilkan 1x)")))
}

pub async fn list_kiosk_devices(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OptionalOutletQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<KioskDeviceDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_kiosk_devices_in_tx(&mut tx, ctx.tenant_id, q.outlet_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Daftar perangkat kiosk berhasil dimuat")))
}

pub async fn create_kiosk_device(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateKioskDeviceRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<KioskDeviceCreatedDto>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let dto = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_kiosk_device_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Perangkat kiosk dibuat (salin token sekarang, hanya tampil 1x)"))))
}

pub async fn revoke_kiosk_device(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        revoke_kiosk_device_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Token perangkat kiosk dicabut")))
}

pub async fn list_schedules(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<DateRangeQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<EmployeeScheduleDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_schedules_in_tx(&mut tx, ctx.tenant_id, q.outlet_id, q.date_from, q.date_to).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Roster jadwal berhasil dimuat")))
}

pub async fn upsert_schedule(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertEmployeeScheduleRequest>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((upsert_schedule_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Jadwal shift disimpan")))
}

pub async fn list_attendance(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<DateRangeQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<AttendanceLogDto>>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, false).await?;
    let data = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_attendance_logs_in_tx(&mut tx, ctx.tenant_id, q.outlet_id, q.date_from, q.date_to).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(data, "Log absensi berhasil dimuat")))
}

pub async fn record_manual_attendance(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<ManualAttendanceRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<serde_json::Value>>)> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_hr(&state, &ctx, true).await?;
    let id = with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((record_manual_attendance_in_tx(&mut tx, ctx.tenant_id, &req).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(serde_json::json!({ "id": id }), "Koreksi absensi manual dicatat"))))
}
