use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::db::rls_tx::with_auth_user_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::{AuthUser, HEADER_TENANT_ID};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::privacy_service::{
    build_user_export_json_in_tx, can_cancel_privacy_request, insert_privacy_audit,
    map_privacy_db_err, validate_privacy_reason, validate_source_channel, PrivacyConsentDto,
    PrivacyRequestPayload, PrivacyTicketDto,
};
use crate::AppState;

#[derive(sqlx::FromRow)]
struct PrivacyRow {
    id: Uuid,
    request_type: String,
    source_channel: String,
    status: String,
    reason: Option<String>,
    export_asset_id: Option<Uuid>,
    completed_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

fn map_ticket(r: PrivacyRow) -> PrivacyTicketDto {
    PrivacyTicketDto {
        id: r.id,
        request_type: r.request_type,
        source_channel: r.source_channel,
        status: r.status,
        reason: r.reason,
        export_asset_id: r.export_asset_id,
        completed_at: r.completed_at,
        created_at: r.created_at,
        updated_at: r.updated_at,
    }
}

fn parse_optional_payload(body: &Bytes) -> AppResult<PrivacyRequestPayload> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(PrivacyRequestPayload::default());
    }
    serde_json::from_slice(body)
        .map_err(|_| AppError::BadRequest("Body JSON permintaan privasi tidak valid".to_owned()))
}

fn parse_optional_tenant_header(headers: &HeaderMap) -> Option<Uuid> {
    headers
        .get(&HEADER_TENANT_ID)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| Uuid::parse_str(s.trim()).ok())
}

async fn submit_privacy_ticket(
    state: &AppState,
    user: &AuthUser,
    headers: &HeaderMap,
    body: &Bytes,
    request_type: &'static str,
    audit_action: &'static str,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PrivacyTicketDto>>)> {
    let payload = parse_optional_payload(body)?;
    let source_channel = validate_source_channel(payload.source_channel.as_deref())?;
    let reason = validate_privacy_reason(payload.reason.as_deref())?;
    let maybe_tenant_id = parse_optional_tenant_header(headers);
    let user_id = user.user_id;

    let (created, row): (bool, PrivacyRow) =
        with_auth_user_tx(&state.pg, user_id, move |mut tx| async move {
            // Only store tenant_id if the caller is an active member of that tenant.
            let verified_tenant_id: Option<Uuid> = if let Some(tid) = maybe_tenant_id {
                sqlx::query_scalar(
                    "SELECT tenant_id FROM tenant_memberships \
                     WHERE tenant_id = $1 AND user_id = $2 AND is_active = TRUE AND deleted_at IS NULL \
                     LIMIT 1",
                )
                .bind(tid)
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_privacy_db_err)?
            } else {
                None
            };

            let existing: Option<PrivacyRow> = sqlx::query_as(
                "SELECT id, request_type::text AS request_type, source_channel::text AS source_channel, \
                   status::text AS status, reason, export_asset_id, completed_at, created_at, updated_at \
                 FROM privacy_requests \
                 WHERE user_id = $1 \
                   AND request_type = $2::privacy_request_type \
                   AND status IN ('PENDING'::privacy_request_status, 'PROCESSING'::privacy_request_status) \
                   AND deleted_at IS NULL \
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(user_id)
            .bind(request_type)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_privacy_db_err)?;

            if let Some(ex) = existing {
                return Ok(((false, ex), tx));
            }

            let req_id = Uuid::now_v7();
            let inserted: PrivacyRow = sqlx::query_as(
                "INSERT INTO privacy_requests \
                 (id, user_id, tenant_id, request_type, source_channel, status, reason) \
                 VALUES ($1, $2, $3, $4::privacy_request_type, $5::privacy_source_channel, 'PENDING'::privacy_request_status, $6) \
                 RETURNING id, request_type::text AS request_type, source_channel::text AS source_channel, \
                   status::text AS status, reason, export_asset_id, completed_at, created_at, updated_at",
            )
            .bind(req_id)
            .bind(user_id)
            .bind(verified_tenant_id)
            .bind(request_type)
            .bind(&source_channel)
            .bind(&reason)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_privacy_db_err)?;

            insert_privacy_audit(
                &mut tx,
                verified_tenant_id,
                user_id,
                audit_action,
                req_id,
                serde_json::json!({
                    "request_type": request_type,
                    "source_channel": source_channel,
                    "has_reason": reason.is_some(),
                }),
            )
            .await?;

            Ok(((true, inserted), tx))
        })
        .await?;

    let status = if created {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    let msg = if created {
        if request_type == "EXPORT" {
            "Permintaan ekspor data UU PDP diterima"
        } else {
            "Permintaan penghapusan akun UU PDP diterima"
        }
    } else {
        "Permintaan serupa masih aktif — mengembalikan tiket eksisting"
    };
    Ok((status, Json(ApiEnvelope::ok(map_ticket(row), msg))))
}

pub async fn request_export(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PrivacyTicketDto>>)> {
    submit_privacy_ticket(&state, &user, &headers, &body, "EXPORT", "PRIVACY_EXPORT_REQUEST").await
}

pub async fn request_delete(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PrivacyTicketDto>>)> {
    submit_privacy_ticket(&state, &user, &headers, &body, "DELETION", "PRIVACY_DELETE_REQUEST").await
}

pub async fn list_privacy_requests(
    State(state): State<AppState>,
    user: AuthUser,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PrivacyTicketDto>>>> {
    let (page, per_page, offset) = normalize_pagination(&q);
    let user_id = user.user_id;
    let (rows, total): (Vec<PrivacyRow>, i64) =
        with_auth_user_tx(&state.pg, user_id, move |mut tx| async move {
            let total: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM privacy_requests WHERE user_id = $1 AND deleted_at IS NULL",
            )
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_privacy_db_err)?;
            let r: Vec<PrivacyRow> = sqlx::query_as(
                "SELECT id, request_type::text AS request_type, source_channel::text AS source_channel, \
                   status::text AS status, reason, export_asset_id, completed_at, created_at, updated_at \
                 FROM privacy_requests \
                 WHERE user_id = $1 AND deleted_at IS NULL \
                 ORDER BY created_at DESC LIMIT $2 OFFSET $3",
            )
            .bind(user_id)
            .bind(i64::from(per_page))
            .bind(i64::from(offset))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_privacy_db_err)?;
            Ok(((r, total.0), tx))
        })
        .await?;
    let meta = PaginationMeta {
        current_page: u64::from(page),
        per_page: u64::from(per_page),
        total: total.max(0) as u64,
    };
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_ticket).collect(),
        meta,
        "Riwayat permintaan privasi UU PDP",
    )))
}

pub async fn list_privacy_consents(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<ApiEnvelope<Vec<PrivacyConsentDto>>>> {
    let user_id = user.user_id;
    type PrivReqRow = (Uuid, Option<Uuid>, String, String, DateTime<Utc>);
    let rows: Vec<PrivReqRow> =
        with_auth_user_tx(&state.pg, user_id, move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT id, tenant_id, controller_scope::text, policy_version, consented_at \
                 FROM privacy_consents \
                 WHERE user_id = $1 \
                 ORDER BY consented_at DESC LIMIT 50",
            )
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_privacy_db_err)?;
            Ok((r, tx))
        })
        .await?;
    let data = rows
        .into_iter()
        .map(|(id, tenant_id, controller_scope, policy_version, consented_at)| PrivacyConsentDto {
            id,
            tenant_id,
            controller_scope,
            policy_version,
            consented_at,
        })
        .collect();
    Ok(Json(ApiEnvelope::ok(data, "Riwayat persetujuan privasi UU PDP")))
}

pub async fn cancel_privacy_request(
    State(state): State<AppState>,
    user: AuthUser,
    Path(request_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<PrivacyTicketDto>>> {
    let user_id = user.user_id;
    let row: PrivacyRow = with_auth_user_tx(&state.pg, user_id, move |mut tx| async move {
        let cur: Option<(String, Option<Uuid>, String)> = sqlx::query_as(
            "SELECT status::text, tenant_id, request_type::text \
             FROM privacy_requests \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(request_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_privacy_db_err)?;
        let (st, tid, rtype) = cur
            .ok_or_else(|| AppError::NotFound("Permintaan privasi tidak ditemukan".to_owned()))?;
        if !can_cancel_privacy_request(&st) {
            return Err(AppError::Conflict(
                "Hanya permintaan berstatus PENDING yang dapat dibatalkan".to_owned(),
            ));
        }
        let updated: PrivacyRow = sqlx::query_as(
            "UPDATE privacy_requests \
             SET status = 'REJECTED'::privacy_request_status, updated_at = NOW() \
             WHERE id = $1 AND user_id = $2 \
             RETURNING id, request_type::text AS request_type, source_channel::text AS source_channel, \
               status::text AS status, reason, export_asset_id, completed_at, created_at, updated_at",
        )
        .bind(request_id)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_privacy_db_err)?;
        insert_privacy_audit(
            &mut tx,
            tid,
            user_id,
            "PRIVACY_REQUEST_CANCEL",
            request_id,
            serde_json::json!({ "request_type": rtype }),
        )
        .await?;
        Ok((updated, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(
        map_ticket(row),
        "Permintaan privasi dibatalkan",
    )))
}

pub async fn download_privacy_export(
    State(state): State<AppState>,
    user: AuthUser,
    Path(request_id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    let user_id = user.user_id;
    let body_json: String = with_auth_user_tx(&state.pg, user_id, move |mut tx| async move {
        let cur: Option<(String, String, Option<Uuid>)> = sqlx::query_as(
            "SELECT request_type::text, status::text, tenant_id \
             FROM privacy_requests \
             WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(request_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_privacy_db_err)?;
        let (rtype, st, tid) = cur
            .ok_or_else(|| AppError::NotFound("Permintaan ekspor tidak ditemukan".to_owned()))?;
        if rtype != "EXPORT" {
            return Err(AppError::validation(
                "request_id",
                "Hanya permintaan tipe EXPORT yang dapat diunduh",
            ));
        }
        if st == "REJECTED" {
            return Err(AppError::Conflict(
                "Permintaan ekspor ini sudah dibatalkan".to_owned(),
            ));
        }
        let snapshot = build_user_export_json_in_tx(&mut tx, request_id, user_id).await?;
        let serialized = serde_json::to_string_pretty(&snapshot)
            .map_err(|e| AppError::Internal(format!("gagal serialize ekspor privasi: {e}")))?;

        if st != "COMPLETED" {
            sqlx::query(
                "UPDATE privacy_requests \
                 SET status = 'COMPLETED'::privacy_request_status, completed_at = NOW(), updated_at = NOW() \
                 WHERE id = $1 AND user_id = $2",
            )
            .bind(request_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await
            .map_err(map_privacy_db_err)?;
        }

        insert_privacy_audit(
            &mut tx,
            tid,
            user_id,
            "PRIVACY_EXPORT_DOWNLOAD",
            request_id,
            serde_json::json!({ "bytes": serialized.len() }),
        )
        .await?;
        Ok((serialized, tx))
    })
    .await?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let disp = format!("attachment; filename=\"privacy-export-{}.json\"", request_id.simple());
    if let Ok(val) = HeaderValue::from_str(&disp) {
        headers.insert(header::CONTENT_DISPOSITION, val);
    }
    Ok((StatusCode::OK, headers, body_json))
}
