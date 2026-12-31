use axum::extract::State;
use axum::Json;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{require_roles, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::tenant_rbac_service::{
    get_my_promo_permissions_in_tx, get_rbac_matrix_in_tx, update_rbac_policies_in_tx,
    MyPromoPermissionsDto, RbacMatrixDto, UpdateRbacPoliciesRequest,
};
use crate::AppState;

/// `GET /api/v1/settings/rbac` — Read configurable tenant RBAC policy matrix (`OWNER` only).
pub async fn get_rbac_matrix(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<RbacMatrixDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER])?;
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = get_rbac_matrix_in_tx(&mut tx, ctx.tenant_id).await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Matriks hak akses (RBAC) tenant")))
}

/// `PUT /api/v1/settings/rbac` — Update tenant RBAC policy overrides (`OWNER` only).
pub async fn update_rbac_matrix(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpdateRbacPoliciesRequest>,
) -> AppResult<Json<ApiEnvelope<RbacMatrixDto>>> {
    require_roles(&ctx.role, &[ROLE_OWNER])?;
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res =
                update_rbac_policies_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &req).await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Matriks RBAC berhasil diperbarui")))
}

/// `GET /api/v1/settings/rbac/me` — Effective permissions for current member role.
pub async fn get_my_rbac_permissions(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<MyPromoPermissionsDto>>> {
    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = get_my_promo_permissions_in_tx(
                &mut tx,
                ctx.tenant_id,
                ctx.user.user_id,
                &ctx.role,
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Hak akses efektif akun aktif")))
}
