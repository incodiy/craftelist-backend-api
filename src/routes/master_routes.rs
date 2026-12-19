use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::master_service::{
    normalize_pagination, MasterEntity, MasterItemDto, MasterPaginationQuery,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct UpsertMasterRequest {
    pub code: Option<String>,
    pub name: String,
}

pub async fn list_master(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(entity_slug): Path<String>,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<MasterItemDto>>>> {
    let entity = MasterEntity::from_slug(&entity_slug)?;
    let table = entity.table_name();
    let (page, per_page, offset) = normalize_pagination(&q);
    let slug_owned = entity_slug.clone();

    let (rows, total): (Vec<(Uuid, String)>, i64) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let count_sql =
                format!("SELECT COUNT(*) FROM {table} WHERE tenant_id = $1 AND deleted_at IS NULL");
            let total: (i64,) = sqlx::query_as(&count_sql)
                .bind(ctx.tenant_id)
                .fetch_one(&mut *tx)
                .await?;
            let select_sql = format!(
                "SELECT id, name FROM {table} WHERE tenant_id = $1 AND deleted_at IS NULL \
                 ORDER BY created_at DESC LIMIT $2 OFFSET $3"
            );
            let rows = sqlx::query_as(&select_sql)
                .bind(ctx.tenant_id)
                .bind(i64::from(per_page))
                .bind(i64::from(offset))
                .fetch_all(&mut *tx)
                .await?;
            Ok(((rows, total.0), tx))
        },
    )
    .await?;

    let data = rows
        .into_iter()
        .map(|(id, name)| MasterItemDto {
            id,
            entity: slug_owned.clone(),
            code: None,
            name,
        })
        .collect();
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(
        data,
        meta,
        "Daftar master data",
    )))
}

pub async fn create_master(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path(entity_slug): Path<String>,
    Json(req): Json<UpsertMasterRequest>,
) -> AppResult<Json<ApiEnvelope<MasterItemDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let entity = MasterEntity::from_slug(&entity_slug)?;
    if req.name.trim().is_empty() {
        return Err(AppError::validation("name", "Nama wajib diisi"));
    }
    let table = entity.table_name();
    let id = Uuid::now_v7();
    let name = req.name.trim().to_owned();
    let name_ret = name.clone();
    let code = req.code.clone();

    with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql = format!("INSERT INTO {table} (id, tenant_id, name) VALUES ($1, $2, $3)");
            sqlx::query(&sql)
                .bind(id)
                .bind(ctx.tenant_id)
                .bind(&name)
                .execute(&mut *tx)
                .await?;
            Ok(((), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        MasterItemDto {
            id,
            entity: entity_slug,
            code,
            name: name_ret,
        },
        "Master data dibuat",
    )))
}

pub async fn update_master(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((entity_slug, id)): Path<(String, Uuid)>,
    Json(req): Json<UpsertMasterRequest>,
) -> AppResult<Json<ApiEnvelope<MasterItemDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let entity = MasterEntity::from_slug(&entity_slug)?;
    let table = entity.table_name();
    let name = req.name.trim().to_owned();
    let name_ret = name.clone();

    let affected = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql = format!(
                "UPDATE {table} SET name = $3, updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL"
            );
            let res = sqlx::query(&sql)
                .bind(id)
                .bind(ctx.tenant_id)
                .bind(&name)
                .execute(&mut *tx)
                .await?;
            Ok((res.rows_affected(), tx))
        },
    )
    .await?;
    if affected == 0 {
        return Err(AppError::NotFound("Master data tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok(
        MasterItemDto {
            id,
            entity: entity_slug,
            code: req.code,
            name: name_ret,
        },
        "Master data diperbarui",
    )))
}

pub async fn delete_master(
    State(state): State<AppState>,
    ctx: TenantContext,
    Path((entity_slug, id)): Path<(String, Uuid)>,
) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let entity = MasterEntity::from_slug(&entity_slug)?;
    let table = entity.table_name();
    let affected = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql = format!(
                "UPDATE {table} SET deleted_at = NOW(), updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL"
            );
            let res = sqlx::query(&sql)
                .bind(id)
                .bind(ctx.tenant_id)
                .execute(&mut *tx)
                .await?;
            Ok((res.rows_affected(), tx))
        },
    )
    .await?;
    if affected == 0 {
        return Err(AppError::NotFound("Master data tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok((), "Master data dihapus")))
}
