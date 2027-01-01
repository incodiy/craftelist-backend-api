use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::recipe_dto::{
    ActivateRecipeRequest, RecipeDto, RecipeHistoryDto, RecipeSummaryDto, ToggleRecipeActiveRequest,
    UpsertRecipeRequest,
};
use crate::services::recipe_hpp_context::{get_recipe_hpp_context_in_tx, RecipeHppContextDto};
use crate::services::recipe_query_service::{
    enrich_recipe_history_emails, get_recipe_history_in_tx, get_recipes_summary_in_tx,
};
use crate::services::recipe_service::{
    activate_recipe_version_in_tx, create_recipe_revision_in_tx, get_recipe_detail_in_tx,
    toggle_recipe_active_in_tx,
};
use crate::services::tenant_rbac_service::{
    can_view_catalog_costs_in_tx, ensure_catalog_manage_in_tx,
};
use crate::AppState;

pub async fn get_recipes_summary(
    State(st): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<RecipeSummaryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let include_cost =
            can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
        let summary = get_recipes_summary_in_tx(&mut tx, ctx.tenant_id, include_cost).await?;
        Ok((summary, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan resep BOM")))
}

pub async fn get_recipe(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<RecipeDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let include_cost =
            can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
        let detail = get_recipe_detail_in_tx(&mut tx, ctx.tenant_id, recipe_id, include_cost).await?;
        Ok((detail, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail resep BOM")))
}

pub async fn create_recipe_revision(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Json(req): Json<UpsertRecipeRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<RecipeDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
        let include_cost =
            can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
        let created = create_recipe_revision_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, recipe_id, &req, include_cost,
        )
        .await?;
        Ok((created, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Versi baru resep berhasil dibuat"))))
}

pub async fn activate_recipe_version(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    body: Option<Json<ActivateRecipeRequest>>,
) -> AppResult<Json<ApiEnvelope<RecipeDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let reason = body.and_then(|Json(b)| b.reason);
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
        let include_cost =
            can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
        let res = activate_recipe_version_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, recipe_id, reason, include_cost,
        )
        .await?;
        Ok((res, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Versi resep berhasil diaktifkan")))
}

pub async fn toggle_recipe_active(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Json(req): Json<ToggleRecipeActiveRequest>,
) -> AppResult<Json<ApiEnvelope<RecipeDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
        let include_cost =
            can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
        let res = toggle_recipe_active_in_tx(
            &mut tx, ctx.tenant_id, ctx.user.user_id, recipe_id, req.is_active, req.reason, include_cost,
        )
        .await?;
        Ok((res, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Status aktif resep diperbarui")))
}

pub async fn get_recipe_history(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<RecipeHistoryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let (mut dto, actor_ids) =
        with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let hist = get_recipe_history_in_tx(&mut tx, ctx.tenant_id, recipe_id).await?;
            Ok((hist, tx))
        })
        .await?;
    enrich_recipe_history_emails(&st.pg, &mut dto, actor_ids).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Riwayat versi & audit resep")))
}

#[derive(Debug, Deserialize)]
pub struct HppContextQuery {
    pub lookback_days: Option<i32>,
}

pub async fn get_recipe_hpp_context(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Query(q): Query<HppContextQuery>,
) -> AppResult<Json<ApiEnvelope<RecipeHppContextDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let can_read_bep = ctx.user.is_superadmin || ctx.role == ROLE_OWNER;
    let lookback = q.lookback_days.unwrap_or(180);
    let dto = with_tenant_readonly_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, 5000, move |mut tx| async move {
        if !can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await? {
            return Err(AppError::Forbidden(
                "Konteks Kalkulator HPP memerlukan izin 'catalog.view_costs'. OWNER dapat mengaturnya di Pengaturan Staf & RBAC.".to_owned(),
            ));
        }
        let res = get_recipe_hpp_context_in_tx(&mut tx, ctx.tenant_id, recipe_id, can_read_bep, lookback).await?;
        Ok((res, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Konteks simulasi HPP resep")))
}
