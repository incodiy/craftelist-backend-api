use axum::extract::{Path, State};
use axum::routing::{delete, get, patch};
use axum::{Json, Router};
use chrono::Utc;
use craftelist_core::ModuleTier;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_tenant_tx};
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_ADMIN, ROLE_HR_ADMIN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::entitlement_service::assert_module_access;
use crate::services::hr_org_mutation_service::{
    delete_job_position_in_tx, delete_shift_template_in_tx, delete_tenant_holiday_in_tx,
    update_department_in_tx, update_job_position_in_tx, update_shift_template_in_tx,
    update_tenant_holiday_in_tx, UpdateDepartmentRequest, UpdateJobPositionRequest,
    UpdatePublicHolidayRequest, UpdateWorkShiftTemplateRequest,
};
use crate::services::hr_policy_mutation_service::{
    delete_leave_type_in_tx, delete_schedule_in_tx, get_attendance_selfie_asset_in_tx,
    update_leave_type_in_tx, update_ter_bracket_in_tx, UpdateLeaveTypeRequest,
    UpdateTaxTerBracketRequest,
};
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/hr/departments/{id}", patch(update_department))
        .route(
            "/api/v1/hr/positions/{id}",
            patch(update_position).delete(delete_position),
        )
        .route(
            "/api/v1/hr/shifts/{id}",
            patch(update_shift).delete(delete_shift),
        )
        .route(
            "/api/v1/hr/holidays/{id}",
            patch(update_holiday).delete(delete_holiday),
        )
        .route("/api/v1/hr/schedules/{id}", delete(delete_schedule))
        .route(
            "/api/v1/hr/attendance/{id}/selfie-url",
            get(get_attendance_selfie_url),
        )
        .route(
            "/api/v1/hr/leave-types/{id}",
            patch(update_leave_type).delete(delete_leave_type),
        )
        .route("/api/v1/hr/tax-ter-brackets/{id}", patch(update_ter_bracket))
}

async fn guard_tier(state: &AppState, ctx: &TenantContext, tier: ModuleTier, is_mut: bool) -> AppResult<()> {
    assert_module_access(state, ctx.tenant_id, ctx.user.user_id, "hr", tier, is_mut).await?;
    Ok(())
}

pub async fn update_department(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateDepartmentRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_department_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Departemen diperbarui")))
}

pub async fn update_position(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateJobPositionRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_job_position_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Jabatan diperbarui")))
}

pub async fn delete_position(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_job_position_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Jabatan dihapus")))
}

pub async fn update_shift(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateWorkShiftTemplateRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_shift_template_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Template shift diperbarui")))
}

pub async fn delete_shift(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_shift_template_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Template shift dihapus")))
}

pub async fn update_holiday(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdatePublicHolidayRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_tenant_holiday_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Hari libur tenant diperbarui")))
}

pub async fn delete_holiday(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_tenant_holiday_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Hari libur tenant dihapus")))
}

pub async fn delete_schedule(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_schedule_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Jadwal shift dihapus")))
}

pub async fn get_attendance_selfie_url(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN, ROLE_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Lite, false).await?;
    let (bucket, object_key) = with_tenant_readonly_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        5_000,
        move |mut tx| async move {
            Ok((get_attendance_selfie_asset_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
        },
    )
    .await?;
    let ttl = state.s3.signed_url_ttl_seconds.min(300);
    let url = state.s3.presign_get(&bucket, &object_key, ttl, Utc::now())?;
    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "signed_url": url, "expires_in_seconds": ttl }),
        "Tautan aman selfie absensi siap",
    )))
}

pub async fn update_leave_type(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateLeaveTypeRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Full, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_leave_type_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Jenis cuti diperbarui")))
}

pub async fn delete_leave_type(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Full, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        delete_leave_type_in_tx(&mut tx, ctx.tenant_id, id).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Jenis cuti dihapus")))
}

pub async fn update_ter_bracket(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateTaxTerBracketRequest>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    require_roles(&ctx.role, &[ROLE_OWNER, ROLE_HR_ADMIN])?;
    guard_tier(&state, &ctx, ModuleTier::Full, true).await?;
    with_tenant_tx(&state.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        update_ter_bracket_in_tx(&mut tx, ctx.tenant_id, id, &req).await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Masa berlaku tarif TER kustom diperbarui")))
}
