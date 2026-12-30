use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{Datelike, Duration, NaiveDate};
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
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

type PoQuotaRow = (Uuid, Uuid, NaiveDate, i32, i32, i32, bool);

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
    #[serde(default)]
    pub is_closed: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdatePoQuotaRequest {
    pub quota_limit: Option<i32>,
    pub is_closed: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkUpsertPoQuotaRequest {
    pub outlet_id: Uuid,
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub quota_limit: i32,
    #[serde(default)]
    pub skip_weekdays: Vec<u32>,
    #[serde(default)]
    pub overwrite_existing: Option<bool>,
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
    pub is_closed: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkPoQuotaResultDto {
    pub affected_count: u32,
    pub skipped_count: u32,
}

fn map_quota(r: PoQuotaRow) -> PoQuotaDto {
    let available = if r.6 { 0 } else { (r.3 - r.4 - r.5).max(0) };
    PoQuotaDto {
        id: r.0,
        outlet_id: r.1,
        target_date: r.2,
        quota_limit: r.3,
        quota_reserved: r.4,
        quota_confirmed: r.5,
        quota_available: available,
        is_closed: r.6,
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
    let (rows, total) = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let total: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM po_daily_quotas \
             WHERE tenant_id=$1 AND ($2::uuid IS NULL OR outlet_id=$2) \
               AND ($3::date IS NULL OR target_date >= $3) AND ($4::date IS NULL OR target_date <= $4)",
        )
        .bind(t.tenant_id).bind(q.outlet_id).bind(q.date_from).bind(q.date_to)
        .fetch_one(&mut *tx).await.map_err(map_db_err)?;

        let list: Vec<PoQuotaRow> = sqlx::query_as(
            "SELECT id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed \
             FROM po_daily_quotas \
             WHERE tenant_id=$1 AND ($2::uuid IS NULL OR outlet_id=$2) \
               AND ($3::date IS NULL OR target_date >= $3) AND ($4::date IS NULL OR target_date <= $4) \
             ORDER BY target_date ASC, outlet_id ASC LIMIT $5 OFFSET $6",
        )
        .bind(t.tenant_id).bind(q.outlet_id).bind(q.date_from).bind(q.date_to)
        .bind(i64::from(per_page)).bind(i64::from(offset))
        .fetch_all(&mut *tx).await.map_err(map_db_err)?;
        Ok(((list, total.0), tx))
    }).await?;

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
        return Err(AppError::validation("quota_limit", "Batas kuota harian tidak boleh negatif"));
    }

    let row = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let (local_today, _) = tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
        if req.target_date < local_today {
            return Err(AppError::validation("target_date", "Tidak dapat mengatur kuota PO untuk tanggal di masa lalu"));
        }
        let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(req.outlet_id).bind(t.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        if outlet_ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }

        let existing: Option<(Uuid, i32, i32, bool)> = sqlx::query_as(
            "SELECT id, quota_reserved, quota_confirmed, is_closed FROM po_daily_quotas \
             WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3 FOR UPDATE",
        )
        .bind(t.tenant_id).bind(req.outlet_id).bind(req.target_date)
        .fetch_optional(&mut *tx).await.map_err(map_db_err)?;

        if let Some((qid, reserved, confirmed, cur_closed)) = existing {
            if req.quota_limit < reserved + confirmed {
                return Err(AppError::Conflict(format!(
                    "Batas kuota ({}) tidak boleh lebih kecil dari kuota terpakai ({})",
                    req.quota_limit, reserved + confirmed
                )));
            }
            let updated: PoQuotaRow = sqlx::query_as(
                "UPDATE po_daily_quotas SET quota_limit=$3, is_closed=$4, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 \
                 RETURNING id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed",
            )
            .bind(qid).bind(t.tenant_id).bind(req.quota_limit).bind(req.is_closed.unwrap_or(cur_closed))
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            return Ok((updated, tx));
        }

        let inserted: PoQuotaRow = sqlx::query_as(
            "INSERT INTO po_daily_quotas \
                (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed) \
             VALUES ($1,$2,$3,$4,$5,0,0,$6) \
             RETURNING id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed",
        )
        .bind(Uuid::now_v7()).bind(t.tenant_id).bind(req.outlet_id).bind(req.target_date)
        .bind(req.quota_limit).bind(req.is_closed.unwrap_or(false))
        .fetch_one(&mut *tx).await.map_err(map_db_err)?;
        Ok((inserted, tx))
    }).await?;

    Ok(Json(ApiEnvelope::ok(map_quota(row), "Kuota harian PO diperbarui")))
}

pub async fn update_po_quota(
    State(st): State<AppState>,
    t: TenantContext,
    Path(quota_id): Path<Uuid>,
    Json(req): Json<UpdatePoQuotaRequest>,
) -> AppResult<Json<ApiEnvelope<PoQuotaDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if req.quota_limit.is_some_and(|v| v < 0) {
        return Err(AppError::validation("quota_limit", "Batas kuota harian tidak boleh negatif"));
    }
    let row = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let cur: Option<(i32, i32, i32, bool)> = sqlx::query_as(
            "SELECT quota_limit, quota_reserved, quota_confirmed, is_closed \
             FROM po_daily_quotas WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        )
        .bind(quota_id).bind(t.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((cur_limit, reserved, confirmed, cur_closed)) = cur else {
            return Err(AppError::NotFound("Jadwal kuota PO tidak ditemukan".to_owned()));
        };
        let next_limit = req.quota_limit.unwrap_or(cur_limit);
        if next_limit < reserved + confirmed {
            return Err(AppError::Conflict(format!(
                "Batas kuota ({next_limit}) tidak boleh lebih kecil dari kuota terpakai ({})",
                reserved + confirmed
            )));
        }
        let updated: PoQuotaRow = sqlx::query_as(
            "UPDATE po_daily_quotas SET quota_limit=$3, is_closed=$4, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2 \
             RETURNING id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed",
        )
        .bind(quota_id).bind(t.tenant_id).bind(next_limit).bind(req.is_closed.unwrap_or(cur_closed))
        .fetch_one(&mut *tx).await.map_err(map_db_err)?;
        Ok((updated, tx))
    }).await?;

    Ok(Json(ApiEnvelope::ok(map_quota(row), "Kuota harian PO diperbarui")))
}

pub async fn bulk_upsert_po_quotas(
    State(st): State<AppState>,
    t: TenantContext,
    Json(req): Json<BulkUpsertPoQuotaRequest>,
) -> AppResult<Json<ApiEnvelope<BulkPoQuotaResultDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if req.quota_limit < 0 {
        return Err(AppError::validation("quota_limit", "Batas kuota harian tidak boleh negatif"));
    }
    if req.date_to < req.date_from {
        return Err(AppError::validation("date_to", "Tanggal akhir tidak boleh sebelum tanggal mulai"));
    }
    let span = (req.date_to - req.date_from).num_days();
    if span > 90 {
        return Err(AppError::validation("date_to", "Rentang generator massal maksimal 90 hari"));
    }
    let overwrite = req.overwrite_existing.unwrap_or(false);

    let res = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let (local_today, _) = tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
        if req.date_from < local_today {
            return Err(AppError::validation("date_from", "Rentang tanggal tidak boleh dimulai di masa lalu"));
        }
        let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(req.outlet_id).bind(t.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        if outlet_ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }

        let mut affected: u32 = 0;
        let mut skipped: u32 = 0;
        let mut cur = req.date_from;
        while cur <= req.date_to {
            let wd = cur.weekday().number_from_monday();
            if req.skip_weekdays.contains(&wd) {
                skipped += 1;
                cur += Duration::days(1);
                continue;
            }
            let existing: Option<(Uuid, i32, i32)> = sqlx::query_as(
                "SELECT id, quota_reserved, quota_confirmed FROM po_daily_quotas \
                 WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3 FOR UPDATE",
            )
            .bind(t.tenant_id).bind(req.outlet_id).bind(cur)
            .fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            if let Some((qid, reserved, confirmed)) = existing {
                if !overwrite || req.quota_limit < reserved + confirmed {
                    skipped += 1;
                } else {
                    sqlx::query("UPDATE po_daily_quotas SET quota_limit=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
                        .bind(qid).bind(t.tenant_id).bind(req.quota_limit)
                        .execute(&mut *tx).await.map_err(map_db_err)?;
                    affected += 1;
                }
            } else {
                sqlx::query(
                    "INSERT INTO po_daily_quotas \
                        (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed) \
                     VALUES ($1,$2,$3,$4,$5,0,0,FALSE)",
                )
                .bind(Uuid::now_v7()).bind(t.tenant_id).bind(req.outlet_id).bind(cur).bind(req.quota_limit)
                .execute(&mut *tx).await.map_err(map_db_err)?;
                affected += 1;
            }
            cur += Duration::days(1);
        }
        Ok((BulkPoQuotaResultDto { affected_count: affected, skipped_count: skipped }, tx))
    }).await?;

    Ok(Json(ApiEnvelope::ok(res, "Generator kuota PO massal selesai")))
}
