use axum::extract::{Path, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::ApiEnvelope;
use crate::routes::catalog_routes::{map_product, ProductDto, ProductRow};
use crate::routes::catalog_variant_routes::fetch_variants_for_product;
use crate::services::catalog_service::{ensure_modifier_group_owned, insert_catalog_audit};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_service::{can_view_catalog_costs_in_tx, ensure_catalog_manage_in_tx};
use crate::AppState;

#[derive(Debug, Serialize, ToSchema)]
pub struct ProductModifierGroupLinksDto {
    pub product_id: Uuid,
    pub modifier_group_ids: Vec<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetProductModifierGroupsRequest {
    pub modifier_group_ids: Vec<Uuid>,
}

/// Deduplicates modifier group IDs while preserving client display order.
pub fn dedup_group_ids(ids: &[Uuid]) -> Vec<Uuid> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if !out.contains(id) {
            out.push(*id);
        }
    }
    out
}

/// `GET /api/v1/products/{product_id}` — Fetches a single product with variants & cost guard.
pub async fn get_product(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductDto>>> {
    let dto: Option<ProductDto> = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let include_cost = can_view_catalog_costs_in_tx(
                &mut tx,
                ctx.tenant_id,
                &ctx.role,
                ctx.user.is_superadmin,
            )
            .await?;
            let row: Option<ProductRow> = sqlx::query_as(
                "SELECT p.id, p.category_id, p.name, p.slug, p.description, \
                        p.is_preorder_enabled, p.is_ready_stock_enabled, \
                        p.is_published_storefront, p.image_asset_id, m.public_url \
                 FROM products p \
                 LEFT JOIN public_media_assets m \
                   ON m.id = p.image_asset_id AND m.tenant_id = p.tenant_id AND m.deleted_at IS NULL \
                 WHERE p.id = $1 AND p.tenant_id = $2 AND p.deleted_at IS NULL",
            )
            .bind(product_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some(r) = row else {
                return Ok((None, tx));
            };
            let vars = fetch_variants_for_product(&mut tx, ctx.tenant_id, r.0, include_cost).await?;
            Ok((Some(map_product(r, vars)), tx))
        },
    )
    .await?;

    let Some(res) = dto else {
        return Err(AppError::NotFound("Produk tidak ditemukan".to_owned()));
    };
    Ok(Json(ApiEnvelope::ok(res, "Detail produk")))
}

/// `GET /api/v1/products/{product_id}/modifier-groups` — Lists active modifier group IDs linked to a product.
pub async fn get_product_modifier_groups(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductModifierGroupLinksDto>>> {
    let ids = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM products WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(product_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if exists.is_none() {
                return Err(AppError::NotFound("Produk tidak ditemukan".to_owned()));
            }
            let rows: Vec<(Uuid,)> = sqlx::query_as(
                "SELECT modifier_group_id FROM product_modifier_group_links \
                 WHERE tenant_id = $1 AND product_id = $2 AND deleted_at IS NULL \
                 ORDER BY sort_order ASC, created_at ASC",
            )
            .bind(ctx.tenant_id)
            .bind(product_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((rows.into_iter().map(|r| r.0).collect::<Vec<_>>(), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        ProductModifierGroupLinksDto {
            product_id,
            modifier_group_ids: ids,
        },
        "Daftar tautan grup modifier produk",
    )))
}

/// `PUT /api/v1/products/{product_id}/modifier-groups` — Atomically replaces active product-to-modifier-group links.
pub async fn set_product_modifier_groups(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
    Json(req): Json<SetProductModifierGroupsRequest>,
) -> AppResult<Json<ApiEnvelope<ProductModifierGroupLinksDto>>> {
    let unique_ids = dedup_group_ids(&req.modifier_group_ids);
    let saved_ids = unique_ids.clone();

    with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM products WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(product_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if exists.is_none() {
                return Err(AppError::NotFound("Produk tidak ditemukan".to_owned()));
            }
            for gid in &unique_ids {
                ensure_modifier_group_owned(&mut tx, ctx.tenant_id, *gid).await?;
            }

            sqlx::query(
                "UPDATE product_modifier_group_links \
                 SET deleted_at = NOW(), updated_at = NOW() \
                 WHERE tenant_id = $1 AND product_id = $2 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .bind(product_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            for (idx, gid) in unique_ids.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO product_modifier_group_links \
                        (id, tenant_id, product_id, modifier_group_id, sort_order, deleted_at) \
                     VALUES ($1, $2, $3, $4, $5, NULL) \
                     ON CONFLICT (tenant_id, product_id, modifier_group_id) DO UPDATE \
                       SET sort_order = EXCLUDED.sort_order, deleted_at = NULL, updated_at = NOW()",
                )
                .bind(Uuid::now_v7())
                .bind(ctx.tenant_id)
                .bind(product_id)
                .bind(*gid)
                .bind((idx + 1) as i32)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
            }

            insert_catalog_audit(
                &mut tx,
                ctx.tenant_id,
                ctx.user.user_id,
                "CATALOG_PRODUCT_MODIFIERS_SET",
                "product_modifier_group_links",
                product_id,
                serde_json::json!({ "modifier_group_ids": unique_ids }),
            )
            .await?;

            Ok(((), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        ProductModifierGroupLinksDto {
            product_id,
            modifier_group_ids: saved_ids,
        },
        "Tautan grup modifier produk diperbarui",
    )))
}
