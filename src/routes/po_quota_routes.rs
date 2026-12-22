use axum::extract::{Query, State};
use axum::Json;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

type PoQuotaRow = (Uuid, Uuid, NaiveDate, i32, i32, i32);

#[derive(Debug, Deserialize)]
pub struct ListPoQuotasQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub outlet_id: Option<Uuid>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertPoQuotaRequest {
    pub outlet_id: Uuid,
    pub target_date: NaiveDate,
    pub quota_limit: i32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PoQuotaDto {
    pub id: Uuid,
    pub outlet_id: Uuid,
    pub target_date: NaiveDate,
    pub quota_limit: i32,
    pub quota_reserved: i32,
    pub quota_confirmed: i32,
    pub quota_available: i32,
}

fn map_quota(r: PoQuotaRow) -> PoQuotaDto {
    let available = (r.3 - r.4 - r.5).max(0);
    PoQuotaDto {
        id: r.0,
        outlet_id: r.1,
        target_date: r.2,
        quota_limit: r.3,
        quota_reserved: r.4,
        quota_confirmed: r.5,
        quota_available: available,
    }
}

pub async fn list_po_quotas(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<ListPoQuotasQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PoQuotaDto>>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let outlet_id = q.outlet_id;
    let date_from = q.date_from;
    let date_to = q.date_to;

    let (rows, total) = with_tenant_tx(
        &st.pg,
        t.tenant_id,
        t.user.user_id,
        move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM po_daily_quotas \
             WHERE tenant_id=$1 \
               AND ($2::uuid IS NULL OR outlet_id=$2) \
               AND ($3::date IS NULL OR target_date >= $3) \
               AND ($4::date IS NULL OR target_date <= $4)",
            )
            .bind(t.tenant_id)
            .bind(outlet_id)
            .bind(date_from)
            .bind(date_to)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let list: Vec<PoQuotaRow> = sqlx::query_as(
                "SELECT id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed \
             FROM po_daily_quotas \
             WHERE tenant_id=$1 \
               AND ($2::uuid IS NULL OR outlet_id=$2) \
               AND ($3::date IS NULL OR target_date >= $3) \
               AND ($4::date IS NULL OR target_date <= $4) \
             ORDER BY target_date ASC, outlet_id ASC \
             LIMIT $5 OFFSET $6",
            )
            .bind(t.tenant_id)
            .bind(outlet_id)
            .bind(date_from)
            .bind(date_to)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            Ok(((list, total.0), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_quota).collect(),
        page_meta(page, per_page, total),
        "Daftar kuota harian PO",
    )))
}

pub async fn upsert_po_quota(
    State(st): State<AppState>,
    t: TenantContext,
    Json(req): Json<UpsertPoQuotaRequest>,
) -> AppResult<Json<ApiEnvelope<PoQuotaDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if req.quota_limit < 0 {
        return Err(AppError::validation(
            "quota_limit",
            "Batas kuota harian tidak boleh negatif",
        ));
    }

    let row = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(req.outlet_id)
        .bind(t.tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if outlet_ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }

        let existing: Option<(Uuid, i32, i32)> = sqlx::query_as(
            "SELECT id, quota_reserved, quota_confirmed \
             FROM po_daily_quotas \
             WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3 FOR UPDATE",
        )
        .bind(t.tenant_id)
        .bind(req.outlet_id)
        .bind(req.target_date)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;

        if let Some((qid, reserved, confirmed)) = existing {
            if req.quota_limit < reserved + confirmed {
                return Err(AppError::Conflict(format!(
                    "Batas kuota ({}) tidak boleh lebih kecil dari kuota terpakai ({})",
                    req.quota_limit,
                    reserved + confirmed
                )));
            }
            let updated: PoQuotaRow = sqlx::query_as(
                "UPDATE po_daily_quotas \
                 SET quota_limit=$3, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 \
                 RETURNING id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed",
            )
            .bind(qid)
            .bind(t.tenant_id)
            .bind(req.quota_limit)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            return Ok((updated, tx));
        }

        let inserted: PoQuotaRow = sqlx::query_as(
            "INSERT INTO po_daily_quotas \
                (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed) \
             VALUES ($1,$2,$3,$4,$5,0,0) \
             RETURNING id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed",
        )
        .bind(Uuid::now_v7())
        .bind(t.tenant_id)
        .bind(req.outlet_id)
        .bind(req.target_date)
        .bind(req.quota_limit)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        Ok((inserted, tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(
        map_quota(row),
        "Kuota harian PO diperbarui",
    )))
}
