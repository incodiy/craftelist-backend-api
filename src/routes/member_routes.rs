use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{guard_owner_role_mutation, ROLE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::master_validation::MasterListQuery;
use crate::services::member_service::{
    check_member_quota_in_tx, insert_member_audit, load_outlet_map, lock_active_owners,
    map_member_db_err, replace_outlets_in_tx, resolve_or_create_staff_user, resolve_users_map,
    validate_member_creation, validate_member_mutation, validate_outlets_owned_in_tx,
    AssignOutletsRequest, CreateMemberRequest, MemberDto, UpdateMemberRequest,
};
use crate::AppState;

type MemberRow = (Uuid, Uuid, Uuid, String, bool, DateTime<Utc>);

fn map_member(
    r: MemberRow,
    users: &HashMap<Uuid, (String, Option<String>)>,
    outlets: &HashMap<Uuid, Vec<Uuid>>,
) -> MemberDto {
    let (full_name, email) = users
        .get(&r.2)
        .cloned()
        .unwrap_or_else(|| ("Pengguna Craftelist".to_owned(), None));
    MemberDto {
        id: r.0,
        tenant_id: r.1,
        user_id: r.2,
        full_name,
        email,
        role: r.3,
        is_active: r.4,
        outlet_ids: outlets.get(&r.0).cloned().unwrap_or_default(),
        created_at: r.5,
    }
}

pub async fn list_members(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<MemberDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let offset = (page - 1) * per_page;
    let oid = q.outlet_id;
    let tenant_id = ctx.tenant_id;
    let (rows, total, outlets): (Vec<MemberRow>, i64, HashMap<Uuid, Vec<Uuid>>) =
        with_tenant_tx(&state.pg, tenant_id, ctx.user.user_id, move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM tenant_memberships tm \
                 WHERE tm.tenant_id = $1 AND tm.deleted_at IS NULL \
                   AND ($2::uuid IS NULL \
                        OR NOT EXISTS ( \
                          SELECT 1 FROM outlet_member_assignments oma \
                          JOIN outlets o ON o.id = oma.outlet_id AND o.tenant_id = oma.tenant_id AND o.deleted_at IS NULL \
                          WHERE oma.tenant_id = tm.tenant_id AND oma.membership_id = tm.id \
                        ) \
                        OR EXISTS ( \
                          SELECT 1 FROM outlet_member_assignments oma \
                          WHERE oma.tenant_id = tm.tenant_id AND oma.membership_id = tm.id AND oma.outlet_id = $2 \
                        ))",
            )
            .bind(tenant_id)
            .bind(oid)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_member_db_err)?;
            let rows: Vec<MemberRow> = sqlx::query_as(
                "SELECT tm.id, tm.tenant_id, tm.user_id, tm.role::text, tm.is_active, tm.created_at \
                 FROM tenant_memberships tm \
                 WHERE tm.tenant_id = $1 AND tm.deleted_at IS NULL \
                   AND ($2::uuid IS NULL \
                        OR NOT EXISTS ( \
                          SELECT 1 FROM outlet_member_assignments oma \
                          JOIN outlets o ON o.id = oma.outlet_id AND o.tenant_id = oma.tenant_id AND o.deleted_at IS NULL \
                          WHERE oma.tenant_id = tm.tenant_id AND oma.membership_id = tm.id \
                        ) \
                        OR EXISTS ( \
                          SELECT 1 FROM outlet_member_assignments oma \
                          WHERE oma.tenant_id = tm.tenant_id AND oma.membership_id = tm.id AND oma.outlet_id = $2 \
                        )) \
                 ORDER BY tm.created_at DESC LIMIT $3 OFFSET $4",
            )
            .bind(tenant_id)
            .bind(oid)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_member_db_err)?;
            let mids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
            let outlets = load_outlet_map(&mut tx, tenant_id, &mids).await?;
            Ok(((rows, total.0, outlets), tx))
        })
        .await?;
    let users = resolve_users_map(&state.pg, rows.iter().map(|r| r.2).collect()).await?;
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter()
            .map(|r| map_member(r, &users, &outlets))
            .collect(),
        meta,
        "Daftar staf tenant",
    )))
}

pub async fn get_member(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(membership_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<MemberDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let tenant_id = ctx.tenant_id;
    let (row, outlets) =
        with_tenant_tx(&state.pg, tenant_id, ctx.user.user_id, move |mut tx| async move {
            let row: Option<MemberRow> = sqlx::query_as(
                "SELECT id, tenant_id, user_id, role::text, is_active, created_at \
                 FROM tenant_memberships WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(membership_id)
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_member_db_err)?;
            let r = row.ok_or_else(|| AppError::NotFound("Staf tidak ditemukan".to_owned()))?;
            let outlets = load_outlet_map(&mut tx, tenant_id, &[r.0]).await?;
            Ok(((r, outlets), tx))
        })
        .await?;
    let users = resolve_users_map(&state.pg, vec![row.2]).await?;
    Ok(Json(ApiEnvelope::ok(
        map_member(row, &users, &outlets),
        "Detail staf tenant",
    )))
}

pub async fn create_member(
    State(state): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateMemberRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<MemberDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let target_role = req.role.trim().to_owned();
    validate_member_creation(&ctx.role, &target_role)?;
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;
    let pre_outlets = req.outlet_ids.clone();

    // Validate quota and outlet ownership before creating any global user record.
    let valid_outlets = with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
        check_member_quota_in_tx(&mut tx, tenant_id, false).await?;
        let validated = validate_outlets_owned_in_tx(&mut tx, tenant_id, &pre_outlets).await?;
        Ok((validated, tx))
    })
    .await?;

    let (target_user_id, created_new_user) = resolve_or_create_staff_user(&state.pg, &req).await?;
    let member_id = Uuid::now_v7();
    let role_for_tx = target_role.clone();

    let (row, outlets) = with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
        check_member_quota_in_tx(&mut tx, tenant_id, true).await?;
        let r: MemberRow = sqlx::query_as(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) \
             VALUES ($1, $2, $3, $4::tenant_member_role, TRUE) \
             RETURNING id, tenant_id, user_id, role::text, is_active, created_at",
        )
        .bind(member_id)
        .bind(tenant_id)
        .bind(target_user_id)
        .bind(&role_for_tx)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_member_db_err)?;
        replace_outlets_in_tx(&mut tx, tenant_id, member_id, &valid_outlets).await?;
        let meta = serde_json::json!({
            "target_user_id": target_user_id,
            "role": role_for_tx,
            "outlet_count": valid_outlets.len(),
            "created_new_user": created_new_user,
        });
        insert_member_audit(&mut tx, tenant_id, actor_id, "MEMBER_CREATE", member_id, meta)
            .await?;
        let map = load_outlet_map(&mut tx, tenant_id, &[member_id]).await?;
        Ok(((r, map), tx))
    })
    .await?;

    let users = resolve_users_map(&state.pg, vec![row.2]).await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(
            map_member(row, &users, &outlets),
            "Staf ditambahkan",
        )),
    ))
}

pub async fn update_member(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(membership_id): Path<Uuid>,
    Json(req): Json<UpdateMemberRequest>,
) -> AppResult<Json<ApiEnvelope<MemberDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let trimmed_role = req.role.as_deref().map(str::trim).map(str::to_owned);
    if trimmed_role.is_none() && req.is_active.is_none() {
        return Err(AppError::validation(
            "role",
            "Isi minimal peran atau status aktif yang ingin diubah",
        ));
    }
    let actor_role = ctx.role.clone();
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;

    let (row, outlets) = with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
        let owners = lock_active_owners(&mut tx, tenant_id).await?;
        let cur: Option<(String, bool)> = sqlx::query_as(
            "SELECT role::text, is_active FROM tenant_memberships \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(membership_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_member_db_err)?;
        let (cur_role, cur_active) =
            cur.ok_or_else(|| AppError::NotFound("Staf tidak ditemukan".to_owned()))?;
        validate_member_mutation(
            &actor_role,
            &cur_role,
            cur_active,
            trimmed_role.as_deref(),
            req.is_active,
            owners,
        )?;
        let r: MemberRow = sqlx::query_as(
            "UPDATE tenant_memberships SET \
               role = COALESCE($3::tenant_member_role, role), \
               is_active = COALESCE($4, is_active), \
               updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL \
             RETURNING id, tenant_id, user_id, role::text, is_active, created_at",
        )
        .bind(membership_id)
        .bind(tenant_id)
        .bind(&trimmed_role)
        .bind(req.is_active)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_member_db_err)?;
        let meta = serde_json::json!({
            "previous_role": cur_role,
            "new_role": r.3,
            "previous_active": cur_active,
            "new_active": r.4,
        });
        insert_member_audit(&mut tx, tenant_id, actor_id, "MEMBER_UPDATE", membership_id, meta)
            .await?;
        let map = load_outlet_map(&mut tx, tenant_id, &[membership_id]).await?;
        Ok(((r, map), tx))
    })
    .await?;

    let users = resolve_users_map(&state.pg, vec![row.2]).await?;
    Ok(Json(ApiEnvelope::ok(
        map_member(row, &users, &outlets),
        "Staf diperbarui",
    )))
}

pub async fn delete_member(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(membership_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let actor_role = ctx.role.clone();
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;

    with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
        let owners = lock_active_owners(&mut tx, tenant_id).await?;
        let cur: Option<(String, bool, Uuid)> = sqlx::query_as(
            "SELECT role::text, is_active, user_id FROM tenant_memberships \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(membership_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_member_db_err)?;
        let (cur_role, cur_active, target_user_id) =
            cur.ok_or_else(|| AppError::NotFound("Staf tidak ditemukan".to_owned()))?;
        validate_member_mutation(&actor_role, &cur_role, cur_active, None, Some(false), owners)?;
        sqlx::query(
            "UPDATE tenant_memberships SET is_active = FALSE, deleted_at = NOW(), updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(membership_id)
        .bind(tenant_id)
        .execute(&mut *tx)
        .await
        .map_err(map_member_db_err)?;
        let meta = serde_json::json!({
            "target_user_id": target_user_id,
            "removed_role": cur_role,
        });
        insert_member_audit(&mut tx, tenant_id, actor_id, "MEMBER_DELETE", membership_id, meta)
            .await?;
        Ok(((), tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok((), "Staf dihapus")))
}

pub async fn assign_member_outlets(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(membership_id): Path<Uuid>,
    Json(req): Json<AssignOutletsRequest>,
) -> AppResult<Json<ApiEnvelope<MemberDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let actor_role = ctx.role.clone();
    let tenant_id = ctx.tenant_id;
    let actor_id = ctx.user.user_id;

    let (row, outlets) = with_tenant_tx(&state.pg, tenant_id, actor_id, move |mut tx| async move {
        let cur: Option<MemberRow> = sqlx::query_as(
            "SELECT id, tenant_id, user_id, role::text, is_active, created_at \
             FROM tenant_memberships \
             WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(membership_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_member_db_err)?;
        let member_row =
            cur.ok_or_else(|| AppError::NotFound("Staf tidak ditemukan".to_owned()))?;
        guard_owner_role_mutation(&actor_role, &member_row.3)?;
        let valid_outlets =
            validate_outlets_owned_in_tx(&mut tx, tenant_id, &req.outlet_ids).await?;
        replace_outlets_in_tx(&mut tx, tenant_id, membership_id, &valid_outlets).await?;
        let meta = serde_json::json!({
            "outlet_ids": valid_outlets,
            "outlet_count": valid_outlets.len(),
        });
        insert_member_audit(
            &mut tx,
            tenant_id,
            actor_id,
            "MEMBER_OUTLETS_ASSIGN",
            membership_id,
            meta,
        )
        .await?;
        let map = load_outlet_map(&mut tx, tenant_id, &[membership_id]).await?;
        Ok(((member_row, map), tx))
    })
    .await?;

    let users = resolve_users_map(&state.pg, vec![row.2]).await?;
    Ok(Json(ApiEnvelope::ok(
        map_member(row, &users, &outlets),
        "Penugasan outlet disimpan",
    )))
}
