use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::json;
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
use crate::services::po_quota_service::log_quota_audit_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

type PoQuotaRow = (Uuid, Uuid, NaiveDate, i32, i32, i32, bool, bool);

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
    #[serde(default)]
    pub is_unlimited: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdatePoQuotaRequest {
    pub quota_limit: Option<i32>,
    pub is_closed: Option<bool>,
    pub is_unlimited: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkUpsertPoQuotaRequest {
    pub outlet_id: Uuid,
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub quota_limit: i32,
    #[serde(default)]
    pub is_unlimited: Option<bool>,
    #[serde(default)]
    pub skip_weekdays: Vec<u32>,
    #[serde(default)]
    pub skip_mode: Option<String>,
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
    pub is_unlimited: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkPoQuotaResultDto {
    pub affected_count: u32,
    pub closed_count: u32,
    pub skipped_count: u32,
}

fn map_quota(r: PoQuotaRow) -> PoQuotaDto {
    let available = if r.6 || r.7 { 0 } else { (r.3 - r.4 - r.5).max(0) };
    PoQuotaDto {
        id: r.0,
        outlet_id: r.1,
        target_date: r.2,
        quota_limit: r.3,
        quota_reserved: r.4,
        quota_confirmed: r.5,
        quota_available: available,
        is_closed: r.6,
        is_unlimited: r.7,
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
            "SELECT id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited \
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

        let existing: Option<(Uuid, i32, i32, bool, bool)> = sqlx::query_as(
            "SELECT id, quota_reserved, quota_confirmed, is_closed, is_unlimited FROM po_daily_quotas \
             WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3 FOR UPDATE",
        )
        .bind(t.tenant_id).bind(req.outlet_id).bind(req.target_date)
        .fetch_optional(&mut *tx).await.map_err(map_db_err)?;

        let saved: PoQuotaRow = if let Some((qid, reserved, confirmed, cur_closed, cur_unlim)) = existing {
            let next_unlim = req.is_unlimited.unwrap_or(cur_unlim);
            if !next_unlim && req.quota_limit < reserved + confirmed {
                return Err(AppError::Conflict(format!(
                    "Batas kuota ({}) tidak boleh lebih kecil dari kuota terpakai ({})",
                    req.quota_limit, reserved + confirmed
                )));
            }
            let next_closed = req.is_closed.unwrap_or(cur_closed);
            let updated: PoQuotaRow = sqlx::query_as(
                "UPDATE po_daily_quotas SET quota_limit=$3, is_closed=$4, is_unlimited=$5, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 \
                 RETURNING id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited",
            )
            .bind(qid).bind(t.tenant_id).bind(req.quota_limit).bind(next_closed).bind(next_unlim)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            log_quota_audit_in_tx(&mut tx, t.tenant_id, t.user.user_id, "PO_QUOTA_UPSERT_UPDATE", Some(qid),
                json!({"target_date": req.target_date, "quota_limit": req.quota_limit, "is_closed": next_closed, "is_unlimited": next_unlim})).await?;
            updated
        } else {
            let qid = Uuid::now_v7();
            let next_closed = req.is_closed.unwrap_or(false);
            let next_unlim = req.is_unlimited.unwrap_or(false);
            let inserted: PoQuotaRow = sqlx::query_as(
                "INSERT INTO po_daily_quotas \
                    (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited) \
                 VALUES ($1,$2,$3,$4,$5,0,0,$6,$7) \
                 RETURNING id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited",
            )
            .bind(qid).bind(t.tenant_id).bind(req.outlet_id).bind(req.target_date)
            .bind(req.quota_limit).bind(next_closed).bind(next_unlim)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            log_quota_audit_in_tx(&mut tx, t.tenant_id, t.user.user_id, "PO_QUOTA_CREATE", Some(qid),
                json!({"target_date": req.target_date, "quota_limit": req.quota_limit, "is_closed": next_closed, "is_unlimited": next_unlim})).await?;
            inserted
        };
        Ok((saved, tx))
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
        let (local_today, _) = tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
        let cur: Option<(NaiveDate, i32, i32, i32, bool, bool)> = sqlx::query_as(
            "SELECT target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited \
             FROM po_daily_quotas WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        )
        .bind(quota_id).bind(t.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((target_date, cur_limit, reserved, confirmed, cur_closed, cur_unlim)) = cur else {
            return Err(AppError::NotFound("Jadwal kuota PO tidak ditemukan".to_owned()));
        };
        if target_date < local_today {
            return Err(AppError::validation("target_date", "Tidak dapat mengubah kuota PO pada tanggal di masa lalu"));
        }
        let next_limit = req.quota_limit.unwrap_or(cur_limit);
        let next_closed = req.is_closed.unwrap_or(cur_closed);
        let next_unlim = req.is_unlimited.unwrap_or(cur_unlim);
        if !next_unlim && next_limit < reserved + confirmed {
            return Err(AppError::Conflict(format!(
                "Batas kuota ({next_limit}) tidak boleh lebih kecil dari kuota terpakai ({})",
                reserved + confirmed
            )));
        }
        let updated: PoQuotaRow = sqlx::query_as(
            "UPDATE po_daily_quotas SET quota_limit=$3, is_closed=$4, is_unlimited=$5, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2 \
             RETURNING id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited",
        )
        .bind(quota_id).bind(t.tenant_id).bind(next_limit).bind(next_closed).bind(next_unlim)
        .fetch_one(&mut *tx).await.map_err(map_db_err)?;
        log_quota_audit_in_tx(&mut tx, t.tenant_id, t.user.user_id, "PO_QUOTA_PATCH", Some(quota_id),
            json!({"target_date": target_date, "from_limit": cur_limit, "to_limit": next_limit, "from_closed": cur_closed, "to_closed": next_closed, "from_unlimited": cur_unlim, "to_unlimited": next_unlim})).await?;
        Ok((updated, tx))
    }).await?;

    Ok(Json(ApiEnvelope::ok(map_quota(row), "Kuota harian PO diperbarui")))
}

pub async fn delete_po_quota(
    State(st): State<AppState>,
    t: TenantContext,
    Path(quota_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let (local_today, _) = tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
        let cur: Option<(NaiveDate, i32, i32)> = sqlx::query_as(
            "SELECT target_date, quota_reserved, quota_confirmed FROM po_daily_quotas \
             WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
        )
        .bind(quota_id).bind(t.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((target_date, reserved, confirmed)) = cur else {
            return Err(AppError::NotFound("Jadwal kuota PO tidak ditemukan".to_owned()));
        };
        if target_date < local_today {
            return Err(AppError::validation("target_date", "Jadwal tanggal lampau tidak dapat dihapus"));
        }
        if reserved + confirmed > 0 {
            return Err(AppError::Conflict(format!(
                "Tidak dapat mereset tanggal {target_date} karena masih ada {} slot terpakai oleh pesanan aktif",
                reserved + confirmed
            )));
        }
        sqlx::query("DELETE FROM po_daily_quotas WHERE id=$1 AND tenant_id=$2")
            .bind(quota_id).bind(t.tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
        log_quota_audit_in_tx(&mut tx, t.tenant_id, t.user.user_id, "PO_QUOTA_RESET_DEFAULT", Some(quota_id),
            json!({"target_date": target_date})).await?;
        Ok(((), tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(json!({"deleted": true, "id": quota_id}), "Override kuota direset ke default outlet")))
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
    if (req.date_to - req.date_from).num_days() > 90 {
        return Err(AppError::validation("date_to", "Rentang generator massal maksimal 90 hari"));
    }
    let skip_mode = req.skip_mode.as_deref().unwrap_or("CLOSE_AS_HOLIDAY").trim().to_ascii_uppercase();
    if skip_mode != "CLOSE_AS_HOLIDAY" && skip_mode != "SKIP_WITHOUT_ROW" {
        return Err(AppError::validation("skip_mode", "skip_mode wajib CLOSE_AS_HOLIDAY atau SKIP_WITHOUT_ROW"));
    }
    let overwrite = req.overwrite_existing.unwrap_or(false);
    let is_unlim = req.is_unlimited.unwrap_or(false);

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

        let (mut affected, mut closed, mut skipped) = (0u32, 0u32, 0u32);
        let mut cur = req.date_from;
        while cur <= req.date_to {
            let wd = cur.weekday().number_from_monday();
            let is_skip_day = req.skip_weekdays.contains(&wd);
            if is_skip_day && skip_mode == "SKIP_WITHOUT_ROW" {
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

            let target_closed = is_skip_day;
            let target_limit = if target_closed { 0 } else { req.quota_limit };
            let target_unlim = if target_closed { false } else { is_unlim };

            if let Some((qid, reserved, confirmed)) = existing {
                if !overwrite || (!target_closed && !target_unlim && target_limit < reserved + confirmed) {
                    skipped += 1;
                } else {
                    sqlx::query("UPDATE po_daily_quotas SET quota_limit=$3, is_closed=$4, is_unlimited=$5, updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
                        .bind(qid).bind(t.tenant_id).bind(target_limit).bind(target_closed).bind(target_unlim)
                        .execute(&mut *tx).await.map_err(map_db_err)?;
                    if target_closed { closed += 1; } else { affected += 1; }
                }
            } else {
                sqlx::query(
                    "INSERT INTO po_daily_quotas \
                        (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited) \
                     VALUES ($1,$2,$3,$4,$5,0,0,$6,$7)",
                )
                .bind(Uuid::now_v7()).bind(t.tenant_id).bind(req.outlet_id).bind(cur)
                .bind(target_limit).bind(target_closed).bind(target_unlim)
                .execute(&mut *tx).await.map_err(map_db_err)?;
                if target_closed { closed += 1; } else { affected += 1; }
            }
            cur += Duration::days(1);
        }
        log_quota_audit_in_tx(&mut tx, t.tenant_id, t.user.user_id, "PO_QUOTA_BULK", Some(req.outlet_id),
            json!({"date_from": req.date_from, "date_to": req.date_to, "skip_mode": skip_mode, "affected": affected, "closed": closed, "skipped": skipped})).await?;
        Ok((BulkPoQuotaResultDto { affected_count: affected, closed_count: closed, skipped_count: skipped }, tx))
    }).await?;

    Ok(Json(ApiEnvelope::ok(res, "Generator kuota PO massal selesai")))
}
