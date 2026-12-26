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
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::{non_empty, page_meta};
use crate::services::catalog_service::{
    ensure_category_owned, ensure_media_asset_owned, ensure_storage_location_owned,
    ensure_unit_owned, guard_delete_inventory_item, insert_catalog_audit,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec, parse_pos_dec};
use crate::AppState;

const VALID_ITEM_TYPES: &[&str] = &["RAW_MATERIAL", "PACKAGING", "SUB_RECIPE", "FINISHED_GOOD"];

const SELECT_ITEM_SQL: &str =
    "SELECT ii.id, ii.sku_code, ii.name, ii.item_type::text AS item_type, ii.category_id, \
            ii.base_unit_id, ii.purchase_unit_id, ii.pack_size_base_qty, \
            ii.reference_unit_cost, ii.min_stock_alert, ii.default_shelf_life_days, \
            ii.default_storage_location_id, ii.substitution_group, ii.image_asset_id, \
            COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
            u.code AS base_unit_code, u.name AS base_unit_name \
     FROM inventory_items ii \
     JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
     LEFT JOIN public_media_assets pma_item \
       ON pma_item.id = ii.image_asset_id AND pma_item.tenant_id = ii.tenant_id \
     LEFT JOIN LATERAL ( \
         SELECT p.image_asset_id FROM product_variants pv \
         JOIN products p ON p.id = pv.product_id AND p.tenant_id = pv.tenant_id AND p.deleted_at IS NULL \
         WHERE pv.linked_inventory_item_id = ii.id AND pv.tenant_id = ii.tenant_id \
           AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
         ORDER BY pv.created_at ASC LIMIT 1 \
     ) lp ON TRUE \
     LEFT JOIN public_media_assets pma_prod \
       ON pma_prod.id = lp.image_asset_id AND pma_prod.tenant_id = ii.tenant_id ";

#[derive(sqlx::FromRow)]
struct InventoryItemRow {
    id: Uuid,
    sku_code: String,
    name: String,
    item_type: String,
    category_id: Uuid,
    base_unit_id: Uuid,
    purchase_unit_id: Option<Uuid>,
    pack_size_base_qty: Decimal,
    reference_unit_cost: Decimal,
    min_stock_alert: Decimal,
    default_shelf_life_days: Option<i32>,
    default_storage_location_id: Option<Uuid>,
    substitution_group: Option<String>,
    image_asset_id: Option<Uuid>,
    image_url: Option<String>,
    base_unit_code: String,
    base_unit_name: String,
}

#[derive(Debug, Deserialize)]
pub struct InventoryItemQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub item_type: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InventoryItemDto {
    pub id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub item_type: String,
    pub category_id: Uuid,
    pub base_unit_id: Uuid,
    pub base_unit_code: String,
    pub base_unit_name: String,
    pub purchase_unit_id: Option<Uuid>,
    pub pack_size_base_qty: String,
    pub reference_unit_cost: String,
    pub min_stock_alert: String,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub image_asset_id: Option<Uuid>,
    pub image_url: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateInventoryItemRequest {
    pub sku_code: String,
    pub name: String,
    pub item_type: String,
    pub category_id: Uuid,
    pub base_unit_id: Uuid,
    pub purchase_unit_id: Option<Uuid>,
    pub pack_size_base_qty: Option<String>,
    pub reference_unit_cost: String,
    pub min_stock_alert: Option<String>,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub image_asset_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateInventoryItemRequest {
    pub sku_code: Option<String>,
    pub name: Option<String>,
    pub item_type: Option<String>,
    pub category_id: Option<Uuid>,
    pub base_unit_id: Option<Uuid>,
    pub purchase_unit_id: Option<Uuid>,
    pub pack_size_base_qty: Option<String>,
    pub reference_unit_cost: Option<String>,
    pub min_stock_alert: Option<String>,
    pub default_shelf_life_days: Option<i32>,
    pub default_storage_location_id: Option<Uuid>,
    pub substitution_group: Option<String>,
    pub image_asset_id: Option<Uuid>,
    #[serde(default)]
    pub clear_image: Option<bool>,
}

fn map_row(r: InventoryItemRow) -> InventoryItemDto {
    InventoryItemDto {
        id: r.id,
        sku_code: r.sku_code,
        name: r.name,
        item_type: r.item_type,
        category_id: r.category_id,
        base_unit_id: r.base_unit_id,
        purchase_unit_id: r.purchase_unit_id,
        pack_size_base_qty: r.pack_size_base_qty.to_string(),
        reference_unit_cost: r.reference_unit_cost.to_string(),
        min_stock_alert: r.min_stock_alert.to_string(),
        default_shelf_life_days: r.default_shelf_life_days,
        default_storage_location_id: r.default_storage_location_id,
        substitution_group: r.substitution_group,
        image_asset_id: r.image_asset_id,
        image_url: r.image_url,
        base_unit_code: r.base_unit_code,
        base_unit_name: r.base_unit_name,
    }
}

fn validate_item_type(raw: &str) -> AppResult<String> {
    let upper = raw.trim().to_ascii_uppercase();
    if VALID_ITEM_TYPES.contains(&upper.as_str()) {
        Ok(upper)
    } else {
        Err(AppError::validation(
            "item_type",
            "Tipe item harus RAW_MATERIAL, PACKAGING, SUB_RECIPE, atau FINISHED_GOOD",
        ))
    }
}

fn normalize_opt_text(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub async fn list_inventory_items(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<InventoryItemQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<InventoryItemDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let p = q.page.unwrap_or(1).max(1);
    let pp = q.per_page.unwrap_or(20).clamp(1, 100);
    let off = (p - 1) * pp;
    let type_filter = match q.item_type.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(validate_item_type(raw)?),
        _ => None,
    };

    let (rows, tot): (Vec<InventoryItemRow>, i64) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM inventory_items \
                 WHERE tenant_id = $1 AND deleted_at IS NULL \
                   AND ($2::text IS NULL OR item_type::text = $2)",
            )
            .bind(ctx.tenant_id)
            .bind(type_filter.as_deref())
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let sql = format!(
                "{SELECT_ITEM_SQL} WHERE ii.tenant_id = $1 AND ii.deleted_at IS NULL \
                 AND ($2::text IS NULL OR ii.item_type::text = $2) \
                 ORDER BY ii.sku_code ASC LIMIT $3 OFFSET $4"
            );
            let rows = sqlx::query_as(&sql)
                .bind(ctx.tenant_id)
                .bind(type_filter.as_deref())
                .bind(i64::from(pp))
                .bind(i64::from(off))
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?;
            Ok(((rows, tot.0), tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_row).collect(),
        page_meta(p, pp, tot),
        "Daftar item persediaan",
    )))
}

pub async fn get_inventory_item(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(item_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<InventoryItemDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let row: Option<InventoryItemRow> = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql = format!(
                "{SELECT_ITEM_SQL} WHERE ii.id = $1 AND ii.tenant_id = $2 AND ii.deleted_at IS NULL"
            );
            let r = sqlx::query_as(&sql)
                .bind(item_id)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;
    let Some(r) = row else {
        return Err(AppError::NotFound(
            "Item persediaan tidak ditemukan".to_owned(),
        ));
    };
    Ok(Json(ApiEnvelope::ok(map_row(r), "Detail item persediaan")))
}

pub async fn create_inventory_item(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateInventoryItemRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<InventoryItemDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let sku = non_empty("sku_code", &req.sku_code)?;
    let name = non_empty("name", &req.name)?;
    let item_type = validate_item_type(&req.item_type)?;
    let pack_qty = match req.pack_size_base_qty.as_deref() {
        Some(raw) if !raw.trim().is_empty() => parse_pos_dec("pack_size_base_qty", raw)?,
        _ => Decimal::ONE,
    };
    let unit_cost = parse_non_neg_dec("reference_unit_cost", &req.reference_unit_cost)?;
    let min_alert = match req.min_stock_alert.as_deref() {
        Some(raw) if !raw.trim().is_empty() => parse_non_neg_dec("min_stock_alert", raw)?,
        _ => Decimal::ZERO,
    };
    if req.default_shelf_life_days.is_some_and(|d| d < 0) {
        return Err(AppError::validation(
            "default_shelf_life_days",
            "Umur simpan tidak boleh negatif",
        ));
    }
    let sub_group = normalize_opt_text(req.substitution_group);
    let id = Uuid::now_v7();

    let row: InventoryItemRow = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_category_owned(&mut tx, ctx.tenant_id, req.category_id).await?;
            ensure_unit_owned(&mut tx, ctx.tenant_id, req.base_unit_id, "base_unit_id").await?;
            if let Some(pu) = req.purchase_unit_id {
                ensure_unit_owned(&mut tx, ctx.tenant_id, pu, "purchase_unit_id").await?;
            }
            ensure_storage_location_owned(&mut tx, ctx.tenant_id, req.default_storage_location_id).await?;
            ensure_media_asset_owned(&mut tx, ctx.tenant_id, req.image_asset_id).await?;

            sqlx::query(
                "INSERT INTO inventory_items \
                    (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, \
                     purchase_unit_id, pack_size_base_qty, reference_unit_cost, min_stock_alert, \
                     default_shelf_life_days, default_storage_location_id, substitution_group, image_asset_id) \
                 VALUES ($1,$2,$3,$4,$5::inventory_item_type,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)",
            )
            .bind(id)
            .bind(ctx.tenant_id)
            .bind(&sku)
            .bind(&name)
            .bind(&item_type)
            .bind(req.category_id)
            .bind(req.base_unit_id)
            .bind(req.purchase_unit_id)
            .bind(pack_qty)
            .bind(unit_cost)
            .bind(min_alert)
            .bind(req.default_shelf_life_days)
            .bind(req.default_storage_location_id)
            .bind(&sub_group)
            .bind(req.image_asset_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;

            insert_catalog_audit(
                &mut tx,
                ctx.tenant_id,
                ctx.user.user_id,
                "CATALOG_ITEM_CREATE",
                "inventory_items",
                id,
                serde_json::json!({ "sku_code": sku, "item_type": item_type }),
            )
            .await?;

            let sql = format!("{SELECT_ITEM_SQL} WHERE ii.id = $1 AND ii.tenant_id = $2");
            let r = sqlx::query_as(&sql)
                .bind(id)
                .bind(ctx.tenant_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;
            Ok((r, tx))
        },
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(map_row(row), "Item persediaan dibuat")),
    ))
}

pub async fn update_inventory_item(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(item_id): Path<Uuid>,
    Json(req): Json<UpdateInventoryItemRequest>,
) -> AppResult<Json<ApiEnvelope<InventoryItemDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if req.default_shelf_life_days.is_some_and(|d| d < 0) {
        return Err(AppError::validation(
            "default_shelf_life_days",
            "Umur simpan tidak boleh negatif",
        ));
    }
    let next_sku = match req.sku_code.as_deref() {
        Some(s) => Some(non_empty("sku_code", s)?),
        None => None,
    };
    let next_name = match req.name.as_deref() {
        Some(s) => Some(non_empty("name", s)?),
        None => None,
    };
    let next_type = match req.item_type.as_deref() {
        Some(s) => Some(validate_item_type(s)?),
        None => None,
    };
    let next_pack = match req.pack_size_base_qty.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_pos_dec("pack_size_base_qty", s)?),
        _ => None,
    };
    let next_cost = match req.reference_unit_cost.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_non_neg_dec("reference_unit_cost", s)?),
        _ => None,
    };
    let next_min = match req.min_stock_alert.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_non_neg_dec("min_stock_alert", s)?),
        _ => None,
    };
    let clear_image = req.clear_image.unwrap_or(false);
    let next_sub = req.substitution_group.map(|s| s.trim().to_owned()).map(|s| if s.is_empty() { None } else { Some(s) });

    let row: Option<InventoryItemRow> = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let sql_get = format!("{SELECT_ITEM_SQL} WHERE ii.id = $1 AND ii.tenant_id = $2 AND ii.deleted_at IS NULL");
            let existing: Option<InventoryItemRow> = sqlx::query_as(&sql_get)
                .bind(item_id)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
            let Some(ex) = existing else {
                return Ok((None, tx));
            };

            let cat_id = req.category_id.unwrap_or(ex.category_id);
            let base_uid = req.base_unit_id.unwrap_or(ex.base_unit_id);
            let pur_uid = req.purchase_unit_id.or(ex.purchase_unit_id);
            let loc_id = req.default_storage_location_id.or(ex.default_storage_location_id);
            let img_id = if clear_image { None } else { req.image_asset_id.or(ex.image_asset_id) };

            if req.category_id.is_some() { ensure_category_owned(&mut tx, ctx.tenant_id, cat_id).await?; }
            if req.base_unit_id.is_some() { ensure_unit_owned(&mut tx, ctx.tenant_id, base_uid, "base_unit_id").await?; }
            if let Some(pu) = req.purchase_unit_id { ensure_unit_owned(&mut tx, ctx.tenant_id, pu, "purchase_unit_id").await?; }
            if req.default_storage_location_id.is_some() { ensure_storage_location_owned(&mut tx, ctx.tenant_id, loc_id).await?; }
            if req.image_asset_id.is_some() { ensure_media_asset_owned(&mut tx, ctx.tenant_id, img_id).await?; }

            let sku = next_sku.unwrap_or(ex.sku_code);
            let name = next_name.unwrap_or(ex.name);
            let item_type = next_type.unwrap_or(ex.item_type);
            let pack = next_pack.unwrap_or(ex.pack_size_base_qty);
            let cost = next_cost.unwrap_or(ex.reference_unit_cost);
            let min_alert = next_min.unwrap_or(ex.min_stock_alert);
            let shelf = req.default_shelf_life_days.or(ex.default_shelf_life_days);
            let sub = next_sub.unwrap_or(ex.substitution_group);

            sqlx::query(
                "UPDATE inventory_items \
                 SET sku_code=$3, name=$4, item_type=$5::inventory_item_type, \
                     category_id=$6, base_unit_id=$7, purchase_unit_id=$8, \
                     pack_size_base_qty=$9, reference_unit_cost=$10, min_stock_alert=$11, \
                     default_shelf_life_days=$12, default_storage_location_id=$13, \
                     substitution_group=$14, image_asset_id=$15, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(item_id).bind(ctx.tenant_id).bind(&sku).bind(&name).bind(&item_type)
            .bind(cat_id).bind(base_uid).bind(pur_uid).bind(pack).bind(cost).bind(min_alert)
            .bind(shelf).bind(loc_id).bind(&sub).bind(img_id)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            insert_catalog_audit(
                &mut tx, ctx.tenant_id, ctx.user.user_id,
                "CATALOG_ITEM_UPDATE", "inventory_items", item_id,
                serde_json::json!({ "sku_code": sku }),
            ).await?;

            let refreshed = sqlx::query_as(&sql_get)
                .bind(item_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            Ok((refreshed, tx))
        },
    ).await?;

    let Some(r) = row else {
        return Err(AppError::NotFound("Item persediaan tidak ditemukan".to_owned()));
    };
    Ok(Json(ApiEnvelope::ok(map_row(r), "Item persediaan diperbarui")))
}

pub async fn delete_inventory_item(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(item_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let affected = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            guard_delete_inventory_item(&mut tx, ctx.tenant_id, item_id).await?;
            let res = sqlx::query(
                "UPDATE inventory_items SET deleted_at = NOW(), updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(item_id).bind(ctx.tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
            if res.rows_affected() > 0 {
                insert_catalog_audit(
                    &mut tx, ctx.tenant_id, ctx.user.user_id,
                    "CATALOG_ITEM_DELETE", "inventory_items", item_id, serde_json::json!({}),
                ).await?;
            }
            Ok((res.rows_affected(), tx))
        },
    ).await?;
    if affected == 0 {
        return Err(AppError::NotFound("Item persediaan tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "deleted": true }), "Item persediaan dihapus")))
}
