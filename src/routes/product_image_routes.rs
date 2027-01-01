use axum::extract::{Path, State};
use axum::routing::get;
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
use crate::services::catalog_service::insert_catalog_audit;
use crate::services::tenant_rbac_service::ensure_catalog_manage_in_tx;
use crate::AppState;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductImageDto {
    pub id: Uuid,
    pub product_id: Uuid,
    pub media_asset_id: Uuid,
    pub public_url: String,
    pub title: Option<String>,
    pub sort_order: i32,
    pub is_primary: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ProductImageInput {
    pub media_asset_id: Uuid,
    pub sort_order: Option<i32>,
    pub is_primary: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReplaceProductImagesRequest {
    pub items: Vec<ProductImageInput>,
}

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/products/{product_id}/images",
        get(list_product_images).put(replace_product_images),
    )
}

type ImgRow = (Uuid, Uuid, Uuid, String, Option<String>, i32, bool, DateTime<Utc>);
fn map_img(r: ImgRow) -> ProductImageDto {
    ProductImageDto {
        id: r.0,
        product_id: r.1,
        media_asset_id: r.2,
        public_url: r.3,
        title: r.4,
        sort_order: r.5,
        is_primary: r.6,
        created_at: r.7,
    }
}

async fn fetch_gallery(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: Uuid,
    product_id: Uuid,
) -> Result<Vec<ImgRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT pi.id, pi.product_id, pi.media_asset_id, m.public_url, m.title,
                pi.sort_order, pi.is_primary, pi.created_at
         FROM product_images pi
         JOIN public_media_assets m ON m.id = pi.media_asset_id AND m.tenant_id = pi.tenant_id AND m.deleted_at IS NULL
         WHERE pi.tenant_id = $1 AND pi.product_id = $2
         ORDER BY pi.is_primary DESC, pi.sort_order ASC, pi.created_at ASC",
    )
    .bind(tenant_id)
    .bind(product_id)
    .fetch_all(&mut **tx)
    .await
}

/// `GET /api/v1/products/{product_id}/images` — Gallery photos ordered by primary then sort order.
pub async fn list_product_images(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<Vec<ProductImageDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let rows = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let ok: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM products WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(product_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            if ok.is_none() {
                return Err(AppError::NotFound("Produk tidak ditemukan".to_owned()));
            }
            let out = fetch_gallery(&mut tx, ctx.tenant_id, product_id).await?;
            Ok((out, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        rows.into_iter().map(map_img).collect(),
        "Galeri foto produk",
    )))
}

/// `PUT /api/v1/products/{product_id}/images` — Replace gallery images atomically & sync `products.image_asset_id`.
pub async fn replace_product_images(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
    Json(req): Json<ReplaceProductImagesRequest>,
) -> AppResult<Json<ApiEnvelope<Vec<ProductImageDto>>>> {
    if req.items.len() > 12 {
        return Err(AppError::validation("items", "Maksimal 12 foto per galeri produk"));
    }

    let rows = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let ok: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM products WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(product_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await?;
            if ok.is_none() {
                return Err(AppError::NotFound("Produk tidak ditemukan".to_owned()));
            }

            let mut dedup: Vec<(Uuid, i32, bool)> = Vec::with_capacity(req.items.len());
            for (idx, it) in req.items.iter().enumerate() {
                if dedup.iter().any(|x| x.0 == it.media_asset_id) {
                    continue;
                }
                let asset_ok: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM public_media_assets
                     WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
                )
                .bind(it.media_asset_id)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await?;
                if asset_ok.is_none() {
                    return Err(AppError::validation(
                        "media_asset_id",
                        "Salah satu aset media tidak ditemukan pada tenant aktif",
                    ));
                }
                dedup.push((
                    it.media_asset_id,
                    it.sort_order.unwrap_or(idx as i32).max(0),
                    it.is_primary.unwrap_or(false),
                ));
            }

            if !dedup.is_empty() {
                let first_primary = dedup.iter().position(|x| x.2).unwrap_or(0);
                for (i, row) in dedup.iter_mut().enumerate() {
                    row.2 = i == first_primary;
                }
            }

            sqlx::query("DELETE FROM product_images WHERE tenant_id=$1 AND product_id=$2")
                .bind(ctx.tenant_id)
                .bind(product_id)
                .execute(&mut *tx)
                .await?;

            let mut primary_asset_id: Option<Uuid> = None;
            for (asset_id, sort_order, is_primary) in &dedup {
                if *is_primary {
                    primary_asset_id = Some(*asset_id);
                }
                sqlx::query(
                    "INSERT INTO product_images (id, tenant_id, product_id, media_asset_id, sort_order, is_primary)
                     VALUES ($1, $2, $3, $4, $5, $6)",
                )
                .bind(Uuid::now_v7())
                .bind(ctx.tenant_id)
                .bind(product_id)
                .bind(asset_id)
                .bind(sort_order)
                .bind(is_primary)
                .execute(&mut *tx)
                .await?;
            }

            sqlx::query(
                "UPDATE products SET image_asset_id=$3, updated_at=NOW()
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(product_id)
            .bind(ctx.tenant_id)
            .bind(primary_asset_id)
            .execute(&mut *tx)
            .await?;

            insert_catalog_audit(
                &mut tx,
                ctx.tenant_id,
                ctx.user.user_id,
                "CATALOG_PRODUCT_IMAGES_SET",
                "product_images",
                product_id,
                serde_json::json!({ "count": dedup.len(), "primary_asset_id": primary_asset_id }),
            )
            .await?;

            let out = fetch_gallery(&mut tx, ctx.tenant_id, product_id).await?;
            Ok((out, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        rows.into_iter().map(map_img).collect(),
        "Galeri foto produk berhasil disimpan",
    )))
}
