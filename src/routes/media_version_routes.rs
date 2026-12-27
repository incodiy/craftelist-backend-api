use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::media_library_routes::{normalize_sha256, sanitize_meta_text};
use crate::AppState;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MediaVersionDto {
    pub id: Uuid,
    pub media_asset_id: Uuid,
    pub version_no: i32,
    pub object_key: String,
    pub public_url: String,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    pub sha256_hex: Option<String>,
    pub changelog: Option<String>,
    pub created_by_user_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateMediaVersionRequest {
    pub source_asset_id: Option<Uuid>,
    pub object_key: Option<String>,
    pub public_url: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    pub sha256_hex: Option<String>,
    pub changelog: Option<String>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/media/{asset_id}/versions",
            get(list_media_versions).post(create_media_version),
        )
        .route(
            "/api/v1/media/{asset_id}/versions/{version_id}/rollback",
            post(rollback_media_version),
        )
}

type VerRow = (
    Uuid,
    Uuid,
    i32,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<Uuid>,
    DateTime<Utc>,
);
fn map_ver(r: VerRow) -> MediaVersionDto {
    MediaVersionDto {
        id: r.0,
        media_asset_id: r.1,
        version_no: r.2,
        object_key: r.3,
        public_url: r.4,
        mime_type: r.5,
        size_bytes: r.6,
        sha256_hex: r.7,
        changelog: r.8,
        created_by_user_id: r.9,
        created_at: r.10,
    }
}

/// `GET /api/v1/media/{asset_id}/versions` — Version history ordered newest first.
pub async fn list_media_versions(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(asset_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<Vec<MediaVersionDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let rows = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM public_media_assets WHERE id=$1 AND tenant_id=$2",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            if exists.is_none() {
                return Err(AppError::NotFound("Aset media tidak ditemukan".to_owned()));
            }
            let out: Vec<VerRow> = sqlx::query_as(
                "SELECT id, media_asset_id, version_no, object_key, public_url, mime_type,
                        size_bytes, sha256_hex, changelog, created_by_user_id, created_at
                 FROM public_media_asset_versions
                 WHERE tenant_id=$1 AND media_asset_id=$2
                 ORDER BY version_no DESC",
            )
            .bind(ctx.tenant_id)
            .bind(asset_id)
            .fetch_all(&mut *tx)
            .await?;
            Ok((out, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        rows.into_iter().map(map_ver).collect(),
        "Riwayat versi aset media",
    )))
}

/// `POST /api/v1/media/{asset_id}/versions` — Snapshots current asset as v1 (if empty) & appends new version.
pub async fn create_media_version(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(asset_id): Path<Uuid>,
    Json(req): Json<CreateMediaVersionRequest>,
) -> AppResult<Json<ApiEnvelope<MediaVersionDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let changelog = sanitize_meta_text(req.changelog.as_deref(), 300);
    let sha_opt = match req.sha256_hex.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(normalize_sha256(s)?),
        _ => None,
    };

    let ver = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            type CurAsset = (String, String, Option<String>, Option<i64>, Option<String>);
            let cur: Option<CurAsset> = sqlx::query_as(
                "SELECT object_key, public_url, mime_type, size_bytes, sha256_hex
                 FROM public_media_assets
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(cur_row) = cur else {
                return Err(AppError::NotFound("Aset media tidak ditemukan".to_owned()));
            };

            let (cnt,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM public_media_asset_versions WHERE tenant_id=$1 AND media_asset_id=$2",
            )
            .bind(ctx.tenant_id)
            .bind(asset_id)
            .fetch_one(&mut *tx)
            .await?;
            if cnt == 0 {
                sqlx::query(
                    "INSERT INTO public_media_asset_versions
                        (id, tenant_id, media_asset_id, version_no, object_key, public_url, mime_type, size_bytes, sha256_hex, changelog, created_by_user_id)
                     VALUES ($1,$2,$3,1,$4,$5,$6,$7,$8,'Versi awal',$9)",
                )
                .bind(Uuid::now_v7())
                .bind(ctx.tenant_id)
                .bind(asset_id)
                .bind(&cur_row.0)
                .bind(&cur_row.1)
                .bind(&cur_row.2)
                .bind(&cur_row.3)
                .bind(&cur_row.4)
                .bind(ctx.user.user_id)
                .execute(&mut *tx)
                .await?;
            }

            let (next_no,): (i32,) = sqlx::query_as(
                "SELECT COALESCE(MAX(version_no), 0) + 1 FROM public_media_asset_versions
                 WHERE tenant_id=$1 AND media_asset_id=$2",
            )
            .bind(ctx.tenant_id)
            .bind(asset_id)
            .fetch_one(&mut *tx)
            .await?;

            let (new_key, new_url, new_mime, new_size, new_sha) = if let Some(src_id) = req.source_asset_id {
                let src: Option<CurAsset> = sqlx::query_as(
                    "SELECT object_key, public_url, mime_type, size_bytes, sha256_hex
                     FROM public_media_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
                )
                .bind(src_id)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(s) = src else {
                    return Err(AppError::validation("source_asset_id", "Aset sumber versi tidak ditemukan"));
                };
                s
            } else {
                let key = req.object_key.filter(|s| !s.trim().is_empty()).unwrap_or(cur_row.0);
                let url = req.public_url.filter(|s| !s.trim().is_empty()).unwrap_or(cur_row.1);
                (key, url, req.mime_type.or(cur_row.2), req.size_bytes.or(cur_row.3), sha_opt.or(cur_row.4))
            };

            let inserted: VerRow = sqlx::query_as(
                "INSERT INTO public_media_asset_versions
                    (id, tenant_id, media_asset_id, version_no, object_key, public_url, mime_type, size_bytes, sha256_hex, changelog, created_by_user_id)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
                 RETURNING id, media_asset_id, version_no, object_key, public_url, mime_type,
                           size_bytes, sha256_hex, changelog, created_by_user_id, created_at",
            )
            .bind(Uuid::now_v7())
            .bind(ctx.tenant_id)
            .bind(asset_id)
            .bind(next_no)
            .bind(&new_key)
            .bind(&new_url)
            .bind(&new_mime)
            .bind(&new_size)
            .bind(&new_sha)
            .bind(&changelog)
            .bind(ctx.user.user_id)
            .fetch_one(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE public_media_assets SET public_url=$3, mime_type=$4, size_bytes=$5, sha256_hex=$6, updated_at=NOW()
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .bind(&new_url)
            .bind(&new_mime)
            .bind(&new_size)
            .bind(&new_sha)
            .execute(&mut *tx)
            .await?;

            Ok((inserted, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(map_ver(ver), "Versi baru aset media berhasil disimpan")))
}

/// `POST /api/v1/media/{asset_id}/versions/{version_id}/rollback` — Restore asset pointer to a historical version.
pub async fn rollback_media_version(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path((asset_id, version_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<ApiEnvelope<MediaVersionDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let ver = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let target: Option<VerRow> = sqlx::query_as(
                "SELECT id, media_asset_id, version_no, object_key, public_url, mime_type,
                        size_bytes, sha256_hex, changelog, created_by_user_id, created_at
                 FROM public_media_asset_versions
                 WHERE id=$1 AND tenant_id=$2 AND media_asset_id=$3",
            )
            .bind(version_id)
            .bind(ctx.tenant_id)
            .bind(asset_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(v) = target else {
                return Err(AppError::NotFound("Versi media tidak ditemukan".to_owned()));
            };
            sqlx::query(
                "UPDATE public_media_assets SET public_url=$3, mime_type=$4, size_bytes=$5, sha256_hex=$6, updated_at=NOW()
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .bind(&v.4)
            .bind(&v.5)
            .bind(v.6)
            .bind(&v.7)
            .execute(&mut *tx)
            .await?;
            Ok((v, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(map_ver(ver), "Versi aset media berhasil dipulihkan")))
}
