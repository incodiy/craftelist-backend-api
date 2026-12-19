use axum::extract::{Path, Query, State};
use axum::Json;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::member_service::{
    validate_member_creation, validate_member_mutation, AssignOutletsRequest, CreateMemberRequest,
    MemberDto, UpdateMemberRequest,
};
use crate::services::quota_guard::{assert_member_quota, PlanQuotaSnapshot};
use crate::AppState;

type MemberRow = (Uuid, Uuid, Uuid, String, bool);

fn map_member(r: MemberRow) -> MemberDto {
    MemberDto {
        id: r.0,
        tenant_id: r.1,
        user_id: r.2,
        role: r.3,
        is_active: r.4,
    }
}

pub async fn list_members(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<MemberDto>>>> {
    let (page, per_page, offset) = normalize_pagination(&q);
    let (rows, total): (Vec<MemberRow>, i64) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM tenant_memberships WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            let rows = sqlx::query_as(
                "SELECT id, tenant_id, user_id, role::text, is_active \
                 FROM tenant_memberships WHERE tenant_id = $1 AND deleted_at IS NULL \
                 ORDER BY created_at DESC LIMIT $2 OFFSET $3",
            )
            .bind(ctx.tenant_id)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await?;
            Ok(((rows, total.0), tx))
        },
    )
    .await?;
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_member).collect(),
        meta,
        "Daftar staf tenant",
    )))
}

pub async fn create_member(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateMemberRequest>,
) -> AppResult<Json<ApiEnvelope<MemberDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    validate_member_creation(&ctx.role, &req.role)?;
    let member_id = Uuid::now_v7();
    let row: MemberRow = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let qrow: Option<(String, String, i32, i32)> = sqlx::query_as(
                "SELECT ts.status::text, ts.billing_mode::text, sp.max_outlets, sp.max_users \
                 FROM tenant_subscriptions ts \
                 JOIN subscription_plans sp ON sp.id = ts.plan_id \
                 WHERE ts.tenant_id = $1 AND ts.deleted_at IS NULL \
                 ORDER BY ts.created_at DESC LIMIT 1",
            )
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let cnt: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM tenant_memberships WHERE tenant_id = $1 AND is_active = TRUE AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            if let Some((status, billing_mode, max_outlets, max_users)) = qrow {
                assert_member_quota(&PlanQuotaSnapshot {
                    status,
                    billing_mode,
                    max_outlets,
                    max_users,
                    active_outlets: 0,
                    active_users: cnt.0,
                })?;
            }
            let r = sqlx::query_as(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) \
                 VALUES ($1, $2, $3, $4::tenant_member_role, TRUE) \
                 RETURNING id, tenant_id, user_id, role::text, is_active",
            )
            .bind(member_id)
            .bind(ctx.tenant_id)
            .bind(req.user_id)
            .bind(req.role.trim())
            .fetch_one(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(map_member(row), "Staf ditambahkan")))
}

pub async fn update_member(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(membership_id): Path<Uuid>,
    Json(req): Json<UpdateMemberRequest>,
) -> AppResult<Json<ApiEnvelope<MemberDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let actor_role = ctx.role.clone();
    let row: MemberRow = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cur: Option<(String, bool)> = sqlx::query_as(
                "SELECT role::text, is_active FROM tenant_memberships \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(membership_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let (cur_role, cur_active) =
                cur.ok_or_else(|| AppError::NotFound("Staf tidak ditemukan".to_owned()))?;
            let owners: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM tenant_memberships \
                 WHERE tenant_id = $1 AND role = 'OWNER' AND is_active = TRUE AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            validate_member_mutation(
                &actor_role,
                &cur_role,
                cur_active,
                req.role.as_deref(),
                req.is_active,
                owners.0,
            )?;
            let r = sqlx::query_as(
                "UPDATE tenant_memberships SET \
                   role = COALESCE($3::tenant_member_role, role), \
                   is_active = COALESCE($4, is_active), \
                   updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL \
                 RETURNING id, tenant_id, user_id, role::text, is_active",
            )
            .bind(membership_id)
            .bind(ctx.tenant_id)
            .bind(req.role)
            .bind(req.is_active)
            .fetch_one(&mut *tx)
            .await?;
            Ok((r, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(map_member(row), "Staf diperbarui")))
}

pub async fn delete_member(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(membership_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let actor_role = ctx.role.clone();
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cur: Option<(String, bool)> = sqlx::query_as(
                "SELECT role::text, is_active FROM tenant_memberships \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(membership_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let (cur_role, cur_active) =
                cur.ok_or_else(|| AppError::NotFound("Staf tidak ditemukan".to_owned()))?;
            let owners: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM tenant_memberships \
                 WHERE tenant_id = $1 AND role = 'OWNER' AND is_active = TRUE AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await?;
            validate_member_mutation(&actor_role, &cur_role, cur_active, None, Some(false), owners.0)?;
            sqlx::query(
                "UPDATE tenant_memberships SET is_active = FALSE, deleted_at = NOW(), updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(membership_id)
            .bind(ctx.tenant_id)
            .execute(&mut *tx)
            .await?;
            Ok(((), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Staf dihapus")))
}

pub async fn assign_member_outlets(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(membership_id): Path<Uuid>,
    Json(req): Json<AssignOutletsRequest>,
) -> AppResult<Json<ApiEnvelope<Vec<Uuid>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let assigned = req.outlet_ids.clone();
    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            sqlx::query(
                "DELETE FROM outlet_member_assignments WHERE tenant_id = $1 AND membership_id = $2",
            )
            .bind(ctx.tenant_id)
            .bind(membership_id)
            .execute(&mut *tx)
            .await?;
            for oid in req.outlet_ids {
                sqlx::query(
                    "INSERT INTO outlet_member_assignments (id, tenant_id, membership_id, outlet_id) \
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(Uuid::now_v7())
                .bind(ctx.tenant_id)
                .bind(membership_id)
                .bind(oid)
                .execute(&mut *tx)
                .await?;
            }
            Ok(((), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(assigned, "Penugasan outlet disimpan")))
}
