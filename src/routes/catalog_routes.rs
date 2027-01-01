use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::ApiEnvelope;
use crate::routes::catalog_variant_routes::{
    fetch_variants_for_product, validate_fulfillment_mode, ProductVariantDto,
};
use crate::routes::master_routes::{non_empty, page_meta};
use crate::routes::recipe_dto::insert_recipe_ingredients;
use crate::services::catalog_query_service::{list_products_filtered_in_tx, ListProductsQuery};
use crate::services::catalog_service::{
    ensure_category_owned, ensure_media_asset_owned, ensure_modifier_group_owned,
    ensure_unit_owned, guard_delete_product, insert_catalog_audit,
    sync_primary_product_image_in_tx, validate_product_slug,
};
use crate::services::recipe_hpp_types::{
    map_db_err, norm_opt_str, parse_non_neg_dec, parse_opt_dec, parse_pct, parse_pos_dec,
    validate_recipe_ingredients_depth, RecipeIngredientInput,
};
use crate::services::tenant_rbac_service::{can_view_catalog_costs_in_tx, ensure_catalog_manage_in_tx};
use crate::AppState;

pub(crate) type ProductRow = (
    Uuid,
    Uuid,
    String,
    String,
    Option<String>,
    bool,
    bool,
    bool,
    Option<Uuid>,
    Option<String>,
);

#[derive(Debug, Serialize, ToSchema)]
pub struct ProductDto {
    pub id: Uuid,
    pub category_id: Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub is_preorder_enabled: bool,
    pub is_ready_stock_enabled: bool,
    pub is_published_storefront: bool,
    pub image_asset_id: Option<Uuid>,
    pub image_public_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_plan_id: Option<Uuid>,
    pub variants: Vec<ProductVariantDto>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateProductRequest {
    pub category_id: Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    pub is_preorder_enabled: Option<bool>,
    pub is_ready_stock_enabled: Option<bool>,
    pub is_published_storefront: Option<bool>,
    pub image_asset_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateProductRequest {
    pub category_id: Option<Uuid>,
    pub name: Option<String>,
    pub slug: Option<String>,
    pub description: Option<String>,
    pub is_preorder_enabled: Option<bool>,
    pub is_ready_stock_enabled: Option<bool>,
    pub is_published_storefront: Option<bool>,
    pub image_asset_id: Option<Uuid>,
    #[serde(default)]
    pub clear_image: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct InlineRecipeInput {
    pub name: String,
    pub base_recipe_multiplier: Option<String>,
    pub expected_yield_qty: String,
    pub labor_low_pct: Option<String>,
    pub labor_high_pct: Option<String>,
    pub ops_low_pct: Option<String>,
    pub ops_high_pct: Option<String>,
    pub risk_pct: Option<String>,
    pub profit_low_pct: Option<String>,
    pub profit_high_pct: Option<String>,
    pub bake_loss_pct: Option<String>,
    pub ingredients: Vec<RecipeIngredientInput>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateProductWithRecipeRequest {
    pub product: CreateProductRequest,
    pub sku_code: String,
    pub variant_name: String,
    pub base_unit_id: Uuid,
    pub selling_price: String,
    pub barcode: Option<String>,
    pub weight_gram: Option<String>,
    pub prep_time_minutes: Option<i32>,
    pub po_lead_time_hours: Option<i32>,
    pub modifier_group_ids: Option<Vec<Uuid>>,
    pub product_fulfillment_mode: Option<String>,
    pub po_quota_weight: Option<i32>,
    pub recipe: InlineRecipeInput,
}

fn sanitize_description(raw: Option<&str>) -> Option<String> {
    raw.map(|html| ammonia::clean(html.trim()))
        .filter(|s| !s.is_empty())
}

pub(crate) fn map_product(r: ProductRow, variants: Vec<ProductVariantDto>) -> ProductDto {
    ProductDto {
        id: r.0,
        category_id: r.1,
        name: r.2,
        slug: r.3,
        description: r.4,
        is_preorder_enabled: r.5,
        is_ready_stock_enabled: r.6,
        is_published_storefront: r.7,
        image_asset_id: r.8,
        image_public_url: r.9,
        source_plan_id: None,
        variants,
    }
}

pub async fn list_products(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListProductsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ProductDto>>>> {
    let (dtos, tot, p, pp) = with_tenant_tx(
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
            let res = list_products_filtered_in_tx(&mut tx, ctx.tenant_id, include_cost, &q).await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        dtos,
        page_meta(p, pp, tot),
        "Daftar produk katalog",
    )))
}

pub async fn create_product(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateProductRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductDto>>)> {
    let name = non_empty("name", &req.name)?;
    let slug = validate_product_slug(&req.slug)?;
    let desc = sanitize_description(req.description.as_deref());
    let id = Uuid::now_v7();
    let row: ProductRow = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            ensure_category_owned(&mut tx, ctx.tenant_id, req.category_id).await?;
            ensure_media_asset_owned(&mut tx, ctx.tenant_id, req.image_asset_id).await?;
            let mut r: ProductRow = sqlx::query_as(
                "INSERT INTO products \
                    (id, tenant_id, category_id, name, slug, description, \
                     is_preorder_enabled, is_ready_stock_enabled, is_published_storefront, image_asset_id) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) \
                 RETURNING id, category_id, name, slug, description, is_preorder_enabled, \
                           is_ready_stock_enabled, is_published_storefront, image_asset_id, NULL::text",
            )
            .bind(id).bind(ctx.tenant_id).bind(req.category_id).bind(&name).bind(&slug).bind(desc)
            .bind(req.is_preorder_enabled.unwrap_or(true))
            .bind(req.is_ready_stock_enabled.unwrap_or(true))
            .bind(req.is_published_storefront.unwrap_or(false))
            .bind(req.image_asset_id)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            sync_primary_product_image_in_tx(&mut tx, ctx.tenant_id, id, req.image_asset_id).await?;
            if let Some(asset_id) = r.8 {
                let media: Option<(String,)> = sqlx::query_as(
                    "SELECT public_url FROM public_media_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
                )
                .bind(asset_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
                r.9 = media.map(|m| m.0);
            }
            insert_catalog_audit(
                &mut tx, ctx.tenant_id, ctx.user.user_id,
                "CATALOG_PRODUCT_CREATE", "products", id,
                serde_json::json!({ "slug": slug }),
            ).await?;
            Ok((r, tx))
        },
    ).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(map_product(row, vec![]), "Produk dibuat"))))
}

pub async fn update_product(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
    Json(req): Json<UpdateProductRequest>,
) -> AppResult<Json<ApiEnvelope<ProductDto>>> {
    let next_name = match req.name.as_deref() {
        Some(s) => Some(non_empty("name", s)?),
        None => None,
    };
    let next_slug = match req.slug.as_deref() {
        Some(s) => Some(validate_product_slug(s)?),
        None => None,
    };
    let clear_image = req.clear_image.unwrap_or(false);
    let dto: Option<ProductDto> = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let include_cost = can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let existing: Option<ProductRow> = sqlx::query_as(
                "SELECT p.id, p.category_id, p.name, p.slug, p.description, \
                        p.is_preorder_enabled, p.is_ready_stock_enabled, \
                        p.is_published_storefront, p.image_asset_id, m.public_url \
                 FROM products p \
                 LEFT JOIN public_media_assets m \
                   ON m.id = p.image_asset_id AND m.tenant_id = p.tenant_id AND m.deleted_at IS NULL \
                 WHERE p.id=$1 AND p.tenant_id=$2 AND p.deleted_at IS NULL",
            )
            .bind(product_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            let Some(ex) = existing else {
                return Ok((None, tx));
            };

            let cat_id = req.category_id.unwrap_or(ex.1);
            let name = next_name.unwrap_or(ex.2);
            let slug = next_slug.unwrap_or(ex.3);
            let desc = match req.description {
                Some(raw) => sanitize_description(Some(&raw)),
                None => ex.4,
            };
            let pre = req.is_preorder_enabled.unwrap_or(ex.5);
            let ready = req.is_ready_stock_enabled.unwrap_or(ex.6);
            let pub_sf = req.is_published_storefront.unwrap_or(ex.7);
            let img_changed = clear_image || req.image_asset_id.is_some();
            let img_id = if clear_image { None } else { req.image_asset_id.or(ex.8) };

            if req.category_id.is_some() { ensure_category_owned(&mut tx, ctx.tenant_id, cat_id).await?; }
            if !clear_image && req.image_asset_id.is_some() { ensure_media_asset_owned(&mut tx, ctx.tenant_id, img_id).await?; }

            let mut row: ProductRow = sqlx::query_as(
                "UPDATE products \
                 SET category_id=$3, name=$4, slug=$5, description=$6, \
                     is_preorder_enabled=$7, is_ready_stock_enabled=$8, \
                     is_published_storefront=$9, image_asset_id=$10, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL \
                 RETURNING id, category_id, name, slug, description, is_preorder_enabled, \
                           is_ready_stock_enabled, is_published_storefront, image_asset_id, NULL::text",
            )
            .bind(product_id).bind(ctx.tenant_id).bind(cat_id).bind(&name).bind(&slug)
            .bind(desc).bind(pre).bind(ready).bind(pub_sf).bind(img_id)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;

            if img_changed {
                sync_primary_product_image_in_tx(&mut tx, ctx.tenant_id, product_id, img_id).await?;
            }
            if let Some(asset_id) = row.8 {
                let media: Option<(String,)> = sqlx::query_as(
                    "SELECT public_url FROM public_media_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
                )
                .bind(asset_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
                row.9 = media.map(|m| m.0);
            }
            insert_catalog_audit(
                &mut tx, ctx.tenant_id, ctx.user.user_id,
                "CATALOG_PRODUCT_UPDATE", "products", product_id,
                serde_json::json!({ "slug": slug, "is_published_storefront": pub_sf }),
            ).await?;
            let vars = fetch_variants_for_product(&mut tx, ctx.tenant_id, row.0, include_cost).await?;
            Ok((Some(map_product(row, vars)), tx))
        },
    ).await?;
    let Some(res) = dto else {
        return Err(AppError::NotFound("Produk tidak ditemukan".to_owned()));
    };
    Ok(Json(ApiEnvelope::ok(res, "Produk diperbarui")))
}

pub async fn delete_product(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    let n = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            guard_delete_product(&mut tx, ctx.tenant_id, product_id).await?;
            let res = sqlx::query(
                "UPDATE products SET deleted_at=NOW(), updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(product_id).bind(ctx.tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
            if res.rows_affected() > 0 {
                sqlx::query(
                    "UPDATE product_variants SET deleted_at=NOW(), is_active=false, updated_at=NOW() \
                     WHERE tenant_id=$1 AND product_id=$2 AND deleted_at IS NULL",
                )
                .bind(ctx.tenant_id).bind(product_id).execute(&mut *tx).await.map_err(map_db_err)?;
                insert_catalog_audit(
                    &mut tx, ctx.tenant_id, ctx.user.user_id,
                    "CATALOG_PRODUCT_DELETE", "products", product_id, serde_json::json!({}),
                ).await?;
            }
            Ok((res.rows_affected(), tx))
        },
    ).await?;
    if n == 0 {
        return Err(AppError::NotFound("Produk tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "deleted": true }), "Produk dihapus")))
}

/// Atomic single-transaction wizard: FINISHED_GOOD + Product (ammonia) + Variant + Recipe.
pub async fn create_product_with_recipe(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateProductWithRecipeRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductDto>>)> {
    let prod_name = non_empty("product.name", &req.product.name)?;
    let slug = validate_product_slug(&req.product.slug)?;
    let desc = sanitize_description(req.product.description.as_deref());
    let sku = non_empty("sku_code", &req.sku_code)?;
    let var_name = non_empty("variant_name", &req.variant_name)?;
    let rec_name = non_empty("recipe.name", &req.recipe.name)?;
    let sell = parse_non_neg_dec("selling_price", &req.selling_price)?;
    let barcode = norm_opt_str(req.barcode);
    let w_gram = parse_opt_dec("weight_gram", req.weight_gram.as_deref())?;
    let prep_time = req.prep_time_minutes.unwrap_or(0);
    if !(0..=1440).contains(&prep_time) {
        return Err(AppError::validation("prep_time_minutes", "Estimasi waktu saji harus 0..=1440 menit"));
    }
    let po_lead = req.po_lead_time_hours.unwrap_or(0);
    if !(0..=720).contains(&po_lead) {
        return Err(AppError::validation("po_lead_time_hours", "Lead time PO harus 0..=720 jam"));
    }
    let mode = validate_fulfillment_mode(req.product_fulfillment_mode.as_deref())?;
    let po_w = req.po_quota_weight.unwrap_or(1);
    if po_w < 1 {
        return Err(AppError::validation("po_quota_weight", "Minimal 1"));
    }
    let mult = parse_pos_dec("recipe.base_recipe_multiplier", req.recipe.base_recipe_multiplier.as_deref().unwrap_or("1"))?;
    let yld = parse_pos_dec("recipe.expected_yield_qty", &req.recipe.expected_yield_qty)?;
    let bake_loss = parse_pct("bake_loss_pct", req.recipe.bake_loss_pct.as_deref(), Decimal::ZERO)?;
    if bake_loss >= Decimal::from(100) {
        return Err(AppError::validation("bake_loss_pct", "Susut panggang harus kurang dari 100%"));
    }
    let l_lo = parse_pct("labor_low_pct", req.recipe.labor_low_pct.as_deref(), Decimal::from(20))?;
    let l_hi = parse_pct("labor_high_pct", req.recipe.labor_high_pct.as_deref(), Decimal::from(30))?;
    let o_lo = parse_pct("ops_low_pct", req.recipe.ops_low_pct.as_deref(), Decimal::from(10))?;
    let o_hi = parse_pct("ops_high_pct", req.recipe.ops_high_pct.as_deref(), Decimal::from(20))?;
    let risk = parse_pct("risk_pct", req.recipe.risk_pct.as_deref(), Decimal::from(5))?;
    let p_lo = parse_pct("profit_low_pct", req.recipe.profit_low_pct.as_deref(), Decimal::from(30))?;
    let p_hi = parse_pct("profit_high_pct", req.recipe.profit_high_pct.as_deref(), Decimal::from(50))?;
    let mod_group_ids = req.modifier_group_ids.unwrap_or_default();
    let (fg_id, prod_id, var_id, rec_id) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());

    let dto: ProductDto = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let include_cost = can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            ensure_category_owned(&mut tx, ctx.tenant_id, req.product.category_id).await?;
            ensure_unit_owned(&mut tx, ctx.tenant_id, req.base_unit_id, "base_unit_id").await?;
            ensure_media_asset_owned(&mut tx, ctx.tenant_id, req.product.image_asset_id).await?;
            validate_recipe_ingredients_depth(&mut tx, ctx.tenant_id, fg_id, "FINISHED_GOOD", &req.recipe.ingredients).await?;

            sqlx::query(
                "INSERT INTO inventory_items \
                    (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, \
                     pack_size_base_qty, reference_unit_cost, min_stock_alert, image_asset_id) \
                 VALUES ($1,$2,$3,$4,'FINISHED_GOOD'::inventory_item_type,$5,$6,1,0,0,$7)",
            )
            .bind(fg_id).bind(ctx.tenant_id).bind(&sku).bind(&prod_name)
            .bind(req.product.category_id).bind(req.base_unit_id).bind(req.product.image_asset_id)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            let mut prow: ProductRow = sqlx::query_as(
                "INSERT INTO products \
                    (id, tenant_id, category_id, name, slug, description, \
                     is_preorder_enabled, is_ready_stock_enabled, is_published_storefront, image_asset_id) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) \
                 RETURNING id, category_id, name, slug, description, is_preorder_enabled, \
                           is_ready_stock_enabled, is_published_storefront, image_asset_id, NULL::text",
            )
            .bind(prod_id).bind(ctx.tenant_id).bind(req.product.category_id).bind(&prod_name)
            .bind(&slug).bind(desc)
            .bind(req.product.is_preorder_enabled.unwrap_or(true))
            .bind(req.product.is_ready_stock_enabled.unwrap_or(true))
            .bind(req.product.is_published_storefront.unwrap_or(false))
            .bind(req.product.image_asset_id)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;

            sync_primary_product_image_in_tx(&mut tx, ctx.tenant_id, prod_id, req.product.image_asset_id).await?;
            if let Some(asset_id) = prow.8 {
                let media: Option<(String,)> = sqlx::query_as(
                    "SELECT public_url FROM public_media_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
                )
                .bind(asset_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
                prow.9 = media.map(|m| m.0);
            }

            sqlx::query(
                "INSERT INTO product_variants \
                    (id, tenant_id, product_id, sku_code, name, barcode, linked_inventory_item_id, \
                     product_fulfillment_mode, po_quota_weight, selling_price, weight_gram, \
                     prep_time_minutes, po_lead_time_hours, is_active) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8::product_fulfillment_mode,$9,$10,$11,$12,$13,true)",
            )
            .bind(var_id).bind(ctx.tenant_id).bind(prod_id).bind(&sku).bind(&var_name).bind(barcode)
            .bind(fg_id).bind(&mode).bind(po_w).bind(sell).bind(w_gram).bind(prep_time).bind(po_lead)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            sqlx::query(
                "INSERT INTO recipes \
                    (id, tenant_id, output_inventory_item_id, name, version, is_active, \
                     base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
                     ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
                     estimated_prep_minutes, bake_loss_pct) \
                 VALUES ($1,$2,$3,$4,1,true,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)",
            )
            .bind(rec_id).bind(ctx.tenant_id).bind(fg_id).bind(&rec_name)
            .bind(mult).bind(yld).bind(l_lo).bind(l_hi).bind(o_lo).bind(o_hi)
            .bind(risk).bind(p_lo).bind(p_hi).bind(prep_time).bind(bake_loss)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            insert_recipe_ingredients(&mut tx, ctx.tenant_id, rec_id, &req.recipe.ingredients).await?;
            for (idx, gid) in mod_group_ids.iter().enumerate() {
                ensure_modifier_group_owned(&mut tx, ctx.tenant_id, *gid).await?;
                sqlx::query(
                    "INSERT INTO product_modifier_group_links \
                        (id, tenant_id, product_id, modifier_group_id, sort_order, deleted_at) \
                     VALUES ($1,$2,$3,$4,$5,NULL) \
                     ON CONFLICT (tenant_id, product_id, modifier_group_id) DO UPDATE \
                        SET sort_order=EXCLUDED.sort_order, deleted_at=NULL, updated_at=NOW()",
                )
                .bind(Uuid::now_v7()).bind(ctx.tenant_id).bind(prod_id).bind(*gid).bind((idx + 1) as i32)
                .execute(&mut *tx).await.map_err(map_db_err)?;
            }
            insert_catalog_audit(
                &mut tx, ctx.tenant_id, ctx.user.user_id,
                "CATALOG_PRODUCT_WITH_RECIPE_CREATE", "products", prod_id,
                serde_json::json!({ "sku_code": sku, "recipe_id": rec_id }),
            ).await?;
            let vars = fetch_variants_for_product(&mut tx, ctx.tenant_id, prod_id, include_cost).await?;
            Ok((map_product(prow, vars), tx))
        },
    ).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Produk beserta resep berhasil dibuat"))))
}
