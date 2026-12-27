use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::AppState;

const VALID_MEDIA_KINDS: &[&str] = &["PRODUCT_IMAGE", "TENANT_LOGO", "STATIC_QRIS"];

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PublicMediaAssetDto {
    pub id: Uuid,
    pub media_kind: String,
    pub public_url: String,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    pub sha256_hex: Option<String>,
    pub title: Option<String>,
    pub alt_text: Option<String>,
    pub category: Option<String>,
    pub usage_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AssetUsageDto {
    pub entity_type: String,
    pub entity_id: Uuid,
    pub entity_title: String,
    pub entity_url: String,
    pub reference_field: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DuplicateCheckDto {
    pub duplicate: bool,
    pub matches: Vec<PublicMediaAssetDto>,
}

#[derive(Debug, Deserialize)]
pub struct ListMediaQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub media_kind: Option<String>,
    pub category: Option<String>,
    pub search: Option<String>,
    pub trashed: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct DuplicateCheckQuery {
    pub sha256: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMediaRequest {
    pub title: Option<String>,
    pub alt_text: Option<String>,
    pub category: Option<String>,
    #[serde(default)]
    pub clear_category: Option<bool>,
}

type MediaRow = (
    Uuid,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    DateTime<Utc>,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
);

fn map_media(r: MediaRow) -> PublicMediaAssetDto {
    PublicMediaAssetDto {
        id: r.0,
        media_kind: r.1,
        public_url: r.2,
        mime_type: r.3,
        size_bytes: r.4,
        sha256_hex: r.5,
        title: r.6,
        alt_text: r.7,
        category: r.8,
        usage_count: r.9,
        created_at: r.10,
        updated_at: r.11,
        deleted_at: r.12,
    }
}

pub fn normalize_sha256(raw: &str) -> AppResult<String> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.len() != 64 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::validation(
            "sha256",
            "Hash SHA-256 wajib berupa 64 karakter heksadesimal",
        ));
    }
    Ok(clean)
}

pub fn sanitize_meta_text(raw: Option<&str>, max_len: usize) -> Option<String> {
    raw.map(|s| ammonia::clean(s.trim()))
        .map(|s| s.chars().take(max_len).collect::<String>())
        .filter(|s| !s.is_empty())
}

const USAGE_COUNT_SQL: &str = "(
    (SELECT COUNT(*) FROM tenants t WHERE t.id = m.tenant_id AND t.logo_asset_id = m.id) +
    (SELECT COUNT(*) FROM products p WHERE p.tenant_id = m.tenant_id AND p.image_asset_id = m.id AND p.deleted_at IS NULL) +
    (SELECT COUNT(*) FROM product_images pi JOIN products p2 ON p2.id = pi.product_id AND p2.tenant_id = pi.tenant_id AND p2.deleted_at IS NULL WHERE pi.tenant_id = m.tenant_id AND pi.media_asset_id = m.id) +
    (SELECT COUNT(*) FROM inventory_items ii WHERE ii.tenant_id = m.tenant_id AND ii.image_asset_id = m.id AND ii.deleted_at IS NULL) +
    (SELECT COUNT(*) FROM payment_methods pm WHERE pm.tenant_id = m.tenant_id AND pm.static_qris_asset_id = m.id AND pm.deleted_at IS NULL)
)";

/// `GET /api/v1/media` — Tenant public media library (isolated from `private_assets`).
pub async fn list_public_media(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListMediaQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PublicMediaAssetDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(24).clamp(1, 100);
    let offset = (page - 1) * per_page;
    let trashed = q.trashed.unwrap_or(false);
    let kind = match q.media_kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => {
            let up = k.to_ascii_uppercase();
            if !VALID_MEDIA_KINDS.contains(&up.as_str()) {
                return Err(AppError::validation("media_kind", "media_kind tidak valid"));
            }
            Some(up)
        }
        None => None,
    };
    let category = sanitize_meta_text(q.category.as_deref(), 80);
    let search = q
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", s.to_ascii_lowercase()));

    let (items, total) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let (total,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM public_media_assets m
                 WHERE m.tenant_id = $1
                   AND (($2::boolean = FALSE AND m.deleted_at IS NULL) OR ($2::boolean = TRUE AND m.deleted_at IS NOT NULL))
                   AND ($3::text IS NULL OR m.media_kind::text = $3)
                   AND ($4::text IS NULL OR LOWER(COALESCE(m.category, '')) = LOWER($4))
                   AND ($5::text IS NULL OR LOWER(COALESCE(m.title, '')) LIKE $5
                        OR LOWER(COALESCE(m.alt_text, '')) LIKE $5
                        OR LOWER(COALESCE(m.category, '')) LIKE $5
                        OR LOWER(m.object_key) LIKE $5)",
            )
            .bind(ctx.tenant_id)
            .bind(trashed)
            .bind(&kind)
            .bind(&category)
            .bind(&search)
            .fetch_one(&mut *tx)
            .await?;

            let list_sql = format!(
                "SELECT m.id, m.media_kind::text, m.public_url, m.mime_type, m.size_bytes,
                        m.sha256_hex, m.title, m.alt_text, m.category, {USAGE_COUNT_SQL} AS usage_count,
                        m.created_at, m.updated_at, m.deleted_at
                 FROM public_media_assets m
                 WHERE m.tenant_id = $1
                   AND (($2::boolean = FALSE AND m.deleted_at IS NULL) OR ($2::boolean = TRUE AND m.deleted_at IS NOT NULL))
                   AND ($3::text IS NULL OR m.media_kind::text = $3)
                   AND ($4::text IS NULL OR LOWER(COALESCE(m.category, '')) = LOWER($4))
                   AND ($5::text IS NULL OR LOWER(COALESCE(m.title, '')) LIKE $5
                        OR LOWER(COALESCE(m.alt_text, '')) LIKE $5
                        OR LOWER(COALESCE(m.category, '')) LIKE $5
                        OR LOWER(m.object_key) LIKE $5)
                 ORDER BY m.created_at DESC
                 LIMIT $6 OFFSET $7"
            );
            let rows: Vec<MediaRow> = sqlx::query_as(&list_sql)
                .bind(ctx.tenant_id)
                .bind(trashed)
                .bind(&kind)
                .bind(&category)
                .bind(&search)
                .bind(per_page)
                .bind(offset)
                .fetch_all(&mut *tx)
                .await?;
            Ok(((rows.into_iter().map(map_media).collect(), total), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta {
            current_page: page as u64,
            per_page: per_page as u64,
            total: total.max(0) as u64,
        },
        "Daftar galeri media publik tenant",
    )))
}

/// `GET /api/v1/media/check-duplicate?sha256=...` — Cross-session SHA-256 dedup guard.
pub async fn check_duplicate_media(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<DuplicateCheckQuery>,
) -> AppResult<Json<ApiEnvelope<DuplicateCheckDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let sha = normalize_sha256(&q.sha256)?;
    let matches = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql = format!(
                "SELECT m.id, m.media_kind::text, m.public_url, m.mime_type, m.size_bytes,
                        m.sha256_hex, m.title, m.alt_text, m.category, {USAGE_COUNT_SQL} AS usage_count,
                        m.created_at, m.updated_at, m.deleted_at
                 FROM public_media_assets m
                 WHERE m.tenant_id = $1 AND m.sha256_hex = $2 AND m.deleted_at IS NULL
                 ORDER BY m.created_at DESC
                 LIMIT 5"
            );
            let rows: Vec<MediaRow> = sqlx::query_as(&sql)
                .bind(ctx.tenant_id)
                .bind(&sha)
                .fetch_all(&mut *tx)
                .await?;
            Ok((rows.into_iter().map(map_media).collect::<Vec<_>>(), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        DuplicateCheckDto {
            duplicate: !matches.is_empty(),
            matches,
        },
        "Hasil pemeriksaan duplikasi media",
    )))
}

/// `PATCH /api/v1/media/{asset_id}` — Update metadata with anti-silent-reset semantics.
pub async fn update_public_media(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(asset_id): Path<Uuid>,
    Json(req): Json<UpdateMediaRequest>,
) -> AppResult<Json<ApiEnvelope<PublicMediaAssetDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let title = sanitize_meta_text(req.title.as_deref(), 200);
    let alt_text = sanitize_meta_text(req.alt_text.as_deref(), 500);
    let category = sanitize_meta_text(req.category.as_deref(), 80);
    let clear_cat = req.clear_category.unwrap_or(false);

    let updated = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql = format!(
                "UPDATE public_media_assets m SET
                    title = COALESCE($3, m.title),
                    alt_text = COALESCE($4, m.alt_text),
                    category = CASE WHEN $5::boolean THEN NULL ELSE COALESCE($6, m.category) END,
                    updated_at = NOW()
                 WHERE m.id = $1 AND m.tenant_id = $2 AND m.deleted_at IS NULL
                 RETURNING m.id, m.media_kind::text, m.public_url, m.mime_type, m.size_bytes,
                           m.sha256_hex, m.title, m.alt_text, m.category, {USAGE_COUNT_SQL} AS usage_count,
                           m.created_at, m.updated_at, m.deleted_at"
            );
            let row: Option<MediaRow> = sqlx::query_as(&sql)
                .bind(asset_id)
                .bind(ctx.tenant_id)
                .bind(&title)
                .bind(&alt_text)
                .bind(clear_cat)
                .bind(&category)
                .fetch_optional(&mut *tx)
                .await?;
            Ok((row, tx))
        },
    )
    .await?
    .ok_or_else(|| AppError::NotFound("Aset media tidak ditemukan".to_owned()))?;

    Ok(Json(ApiEnvelope::ok(
        map_media(updated),
        "Metadata media berhasil diperbarui",
    )))
}

/// `GET /api/v1/media/{asset_id}/usage` — Real database usage references for `AssetUsageModal`.
pub async fn get_public_media_usage(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(asset_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<Vec<AssetUsageDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let usages = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM public_media_assets WHERE id = $1 AND tenant_id = $2",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            if exists.is_none() {
                return Err(AppError::NotFound("Aset media tidak ditemukan".to_owned()));
            }

            let rows: Vec<(String, Uuid, String, String, String)> = sqlx::query_as(
                "SELECT 'TENANT_LOGO', id, business_name, '/settings/profile', 'logo_asset_id'
                 FROM tenants WHERE id = $1 AND logo_asset_id = $2
                 UNION ALL
                 SELECT 'PRODUCT', id, name, '/catalog/products/' || id::text || '/edit', 'image_asset_id'
                 FROM products WHERE tenant_id = $1 AND image_asset_id = $2 AND deleted_at IS NULL
                 UNION ALL
                 SELECT 'PRODUCT_GALLERY', p.id, p.name, '/catalog/products/' || p.id::text || '/edit', 'product_images'
                 FROM product_images pi
                 JOIN products p ON p.id = pi.product_id AND p.tenant_id = pi.tenant_id AND p.deleted_at IS NULL
                 WHERE pi.tenant_id = $1 AND pi.media_asset_id = $2
                 UNION ALL
                 SELECT 'INVENTORY_ITEM', id, name, '/catalog/items/' || id::text || '/edit', 'image_asset_id'
                 FROM inventory_items WHERE tenant_id = $1 AND image_asset_id = $2 AND deleted_at IS NULL
                 UNION ALL
                 SELECT 'PAYMENT_METHOD', id, name, '/masters/payment-methods/' || id::text || '/edit', 'static_qris_asset_id'
                 FROM payment_methods WHERE tenant_id = $1 AND static_qris_asset_id = $2 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .bind(asset_id)
            .fetch_all(&mut *tx)
            .await?;

            let out = rows
                .into_iter()
                .map(|r| AssetUsageDto {
                    entity_type: r.0,
                    entity_id: r.1,
                    entity_title: r.2,
                    entity_url: r.3,
                    reference_field: r.4,
                })
                .collect::<Vec<_>>();
            Ok((out, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(usages, "Daftar penggunaan aset media")))
}

/// `DELETE /api/v1/media/{asset_id}` — Soft-delete to Trash Bin; blocks `409 Conflict` if referenced.
pub async fn delete_public_media(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(asset_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let usage_sql = format!(
                "SELECT {USAGE_COUNT_SQL} FROM public_media_assets m
                 WHERE m.id = $1 AND m.tenant_id = $2 AND m.deleted_at IS NULL
                 FOR UPDATE"
            );
            let row: Option<(i64,)> = sqlx::query_as(&usage_sql)
                .bind(asset_id)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await?;
            let Some((usage_cnt,)) = row else {
                return Err(AppError::NotFound("Aset media tidak ditemukan".to_owned()));
            };
            if usage_cnt > 0 {
                return Err(AppError::Conflict(format!(
                    "Aset media masih digunakan oleh {usage_cnt} data aktif. Lepaskan relasi terlebih dahulu sebelum menghapus."
                )));
            }
            sqlx::query(
                "UPDATE public_media_assets SET deleted_at = NOW(), updated_at = NOW()
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(asset_id)
            .bind(ctx.tenant_id)
            .execute(&mut *tx)
            .await?;
            Ok(((), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "deleted": true }),
        "Aset media dipindahkan ke Kotak Sampah",
    )))
}

/// `POST /api/v1/media/{asset_id}/restore` — Restore a soft-deleted asset from Trash Bin.
pub async fn restore_public_media(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(asset_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<PublicMediaAssetDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let restored = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql = format!(
                "UPDATE public_media_assets m SET deleted_at = NULL, updated_at = NOW()
                 WHERE m.id = $1 AND m.tenant_id = $2 AND m.deleted_at IS NOT NULL
                 RETURNING m.id, m.media_kind::text, m.public_url, m.mime_type, m.size_bytes,
                           m.sha256_hex, m.title, m.alt_text, m.category, {USAGE_COUNT_SQL} AS usage_count,
                           m.created_at, m.updated_at, m.deleted_at"
            );
            let row: Option<MediaRow> = sqlx::query_as(&sql)
                .bind(asset_id)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await?;
            Ok((row, tx))
        },
    )
    .await?
    .ok_or_else(|| AppError::NotFound("Aset media di Kotak Sampah tidak ditemukan".to_owned()))?;

    Ok(Json(ApiEnvelope::ok(
        map_media(restored),
        "Aset media berhasil dipulihkan",
    )))
}
