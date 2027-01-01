//! Summary & live uniqueness check endpoints for Inventory Items, Products & Modifiers (Enh-20).

use axum::extract::{Path, Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::catalog_variant_routes::fetch_variants_for_products_batch;
use crate::routes::modifier_routes::{
    map_group, map_mod_enriched, ModifierDto, ModifierGroupDto,
};
use crate::services::catalog_service::validate_product_slug;
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_service::can_view_catalog_costs_in_tx;
use crate::AppState;

#[derive(Debug, Serialize, ToSchema)]
pub struct InventoryItemSummaryDto {
    pub total: i64,
    pub raw_material: i64,
    pub packaging: i64,
    pub sub_recipe: i64,
    pub finished_good: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProductSummaryDto {
    pub total: i64,
    pub published: i64,
    pub draft: i64,
    pub variants_total: i64,
    pub margin_eroded: i64,
    pub preorder: i64,
    pub ready_stock: i64,
    pub cost_visible: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ModifierSummaryDto {
    pub groups_total: i64,
    pub modifiers_total: i64,
    pub stock_linked_total: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AvailabilityCheckDto {
    pub value: String,
    pub is_available: bool,
    pub conflict_label: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CheckSkuQuery {
    pub sku: String,
    pub exclude_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct CheckSlugQuery {
    pub slug: String,
    pub exclude_id: Option<Uuid>,
}

/// `GET /api/v1/inventory-items/summary` — Global item counts unaffected by table filters.
pub async fn get_inventory_items_summary(
    State(st): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<InventoryItemSummaryDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let row: (i64, i64, i64, i64, i64) = sqlx::query_as(
                "SELECT COUNT(*), \
                        COUNT(*) FILTER (WHERE item_type = 'RAW_MATERIAL'::inventory_item_type), \
                        COUNT(*) FILTER (WHERE item_type = 'PACKAGING'::inventory_item_type), \
                        COUNT(*) FILTER (WHERE item_type = 'SUB_RECIPE'::inventory_item_type), \
                        COUNT(*) FILTER (WHERE item_type = 'FINISHED_GOOD'::inventory_item_type) \
                 FROM inventory_items \
                 WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((
                InventoryItemSummaryDto {
                    total: row.0,
                    raw_material: row.1,
                    packaging: row.2,
                    sub_recipe: row.3,
                    finished_good: row.4,
                },
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan item persediaan")))
}

/// `GET /api/v1/inventory-items/check-sku` — Live case-insensitive SKU uniqueness check.
pub async fn check_inventory_item_sku(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CheckSkuQuery>,
) -> AppResult<Json<ApiEnvelope<AvailabilityCheckDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let sku = q.sku.trim().to_ascii_uppercase();
    if sku.is_empty() {
        return Err(AppError::validation("sku", "Kode SKU wajib diisi"));
    }
    let exclude_id = q.exclude_id;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let hit: Option<(String,)> = sqlx::query_as(
                "SELECT name FROM inventory_items \
                 WHERE tenant_id = $1 AND UPPER(sku_code) = $2 AND deleted_at IS NULL \
                   AND ($3::uuid IS NULL OR id <> $3) \
                 LIMIT 1",
            )
            .bind(ctx.tenant_id)
            .bind(&sku)
            .bind(exclude_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((
                AvailabilityCheckDto {
                    value: sku,
                    is_available: hit.is_none(),
                    conflict_label: hit.map(|(n,)| n),
                },
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Hasil pengecekan SKU")))
}

/// `GET /api/v1/products/summary` — Global product KPI counts with RBAC cost-visibility guard.
pub async fn get_products_summary(
    State(st): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<ProductSummaryDto>>> {
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cost_ok = can_view_catalog_costs_in_tx(
                &mut tx,
                ctx.tenant_id,
                &ctx.role,
                ctx.user.is_superadmin,
            )
            .await?;
            let row: (i64, i64, i64, i64, i64) = sqlx::query_as(
                "SELECT COUNT(*), \
                        COUNT(*) FILTER (WHERE is_published_storefront = TRUE), \
                        COUNT(*) FILTER (WHERE is_published_storefront = FALSE), \
                        COUNT(*) FILTER (WHERE is_preorder_enabled = TRUE), \
                        COUNT(*) FILTER (WHERE is_ready_stock_enabled = TRUE) \
                 FROM products WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let (variants_total,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM product_variants pv \
                 JOIN products p ON p.id = pv.product_id AND p.tenant_id = pv.tenant_id \
                 WHERE pv.tenant_id = $1 AND pv.deleted_at IS NULL AND p.deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let margin_eroded = if cost_ok {
                let prod_ids: Vec<Uuid> = sqlx::query_scalar(
                    "SELECT id FROM products WHERE tenant_id = $1 AND deleted_at IS NULL",
                )
                .bind(ctx.tenant_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?;
                let vmap = fetch_variants_for_products_batch(
                    &mut tx,
                    ctx.tenant_id,
                    &prod_ids,
                    true,
                )
                .await?;
                vmap.values()
                    .filter(|vars| vars.iter().any(|v| v.is_margin_eroded))
                    .count() as i64
            } else {
                0
            };

            Ok((
                ProductSummaryDto {
                    total: row.0,
                    published: row.1,
                    draft: row.2,
                    variants_total,
                    margin_eroded,
                    preorder: row.3,
                    ready_stock: row.4,
                    cost_visible: cost_ok,
                },
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan produk katalog")))
}

/// `GET /api/v1/products/check-slug` — Live slug validation & uniqueness check.
pub async fn check_product_slug(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CheckSlugQuery>,
) -> AppResult<Json<ApiEnvelope<AvailabilityCheckDto>>> {
    let slug = validate_product_slug(&q.slug)?;
    let exclude_id = q.exclude_id;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let hit: Option<(String,)> = sqlx::query_as(
                "SELECT name FROM products \
                 WHERE tenant_id = $1 AND slug = $2 AND deleted_at IS NULL \
                   AND ($3::uuid IS NULL OR id <> $3) \
                 LIMIT 1",
            )
            .bind(ctx.tenant_id)
            .bind(&slug)
            .bind(exclude_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((
                AvailabilityCheckDto {
                    value: slug,
                    is_available: hit.is_none(),
                    conflict_label: hit.map(|(n,)| n),
                },
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Hasil pengecekan slug")))
}

/// `GET /api/v1/modifiers/summary` — Global counts for modifier groups & options.
pub async fn get_modifiers_summary(
    State(st): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<ModifierSummaryDto>>> {
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let (groups_total,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM modifier_groups WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let row: (i64, i64) = sqlx::query_as(
                "SELECT COUNT(*), COUNT(*) FILTER (WHERE deduction_trigger IS NOT NULL) \
                 FROM product_modifiers WHERE tenant_id = $1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((
                ModifierSummaryDto {
                    groups_total,
                    modifiers_total: row.0,
                    stock_linked_total: row.1,
                },
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan modifier")))
}

/// `GET /api/v1/modifiers/groups/{group_id}` — Fetch single modifier group for edit/deep-link.
pub async fn get_modifier_group(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(group_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ModifierGroupDto>>> {
    let row = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let r: Option<(Uuid, String, String, i32, i32, bool)> = sqlx::query_as(
                "SELECT id, name, selection_mode::text, min_select, max_select, is_required \
                 FROM modifier_groups WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(group_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;
    let Some(r) = row else {
        return Err(AppError::NotFound("Grup modifier tidak ditemukan".to_owned()));
    };
    Ok(Json(ApiEnvelope::ok(map_group(r), "Detail grup modifier")))
}

/// `GET /api/v1/modifiers/{modifier_id}` — Fetch single modifier with linked unit & RBAC cost info.
pub async fn get_modifier(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(modifier_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ModifierDto>>> {
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cost_ok = can_view_catalog_costs_in_tx(
                &mut tx,
                ctx.tenant_id,
                &ctx.role,
                ctx.user.is_superadmin,
            )
            .await?;
            let r: Option<crate::routes::modifier_routes::ModEnrichedRow> = sqlx::query_as(
                "SELECT pm.id, pm.modifier_group_id, pm.name, pm.price_delta, \
                        pm.linked_inventory_item_id, pm.linked_qty_base, pm.deduction_trigger::text, \
                        ii.sku_code, ii.name, u.code, ii.reference_unit_cost \
                 FROM product_modifiers pm \
                 LEFT JOIN inventory_items ii ON ii.id = pm.linked_inventory_item_id AND ii.tenant_id = pm.tenant_id AND ii.deleted_at IS NULL \
                 LEFT JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
                 WHERE pm.id = $1 AND pm.tenant_id = $2 AND pm.deleted_at IS NULL",
            )
            .bind(modifier_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((r.map(|row| map_mod_enriched(row, cost_ok)), tx))
        },
    )
    .await?;
    let Some(res) = dto else {
        return Err(AppError::NotFound("Modifier tidak ditemukan".to_owned()));
    };
    Ok(Json(ApiEnvelope::ok(res, "Detail modifier")))
}
