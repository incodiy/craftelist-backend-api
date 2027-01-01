use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
pub use crate::routes::inventory_item_dto::{
    CreateInventoryItemRequest, InventoryItemDto, InventoryItemFilter, InventoryItemQuery,
    UpdateInventoryItemRequest,
};
use crate::routes::inventory_item_dto::{
    map_item_row, parse_inventory_item_filter, validate_item_type_value, InventoryItemRow,
    SELECT_ITEM_SQL,
};
use crate::routes::master_routes::{non_empty, page_meta};
use crate::services::catalog_service::{
    ensure_category_owned, ensure_media_asset_owned, ensure_storage_location_owned,
    ensure_unit_owned, guard_delete_inventory_item, insert_catalog_audit,
};
use crate::services::item_substitution_service::{
    list_memberships_for_items, sync_item_memberships, sync_single_default_membership,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec, parse_pos_dec};
use crate::services::substitution_group_service::resolve_dual_sub_group;
use crate::services::supplier_price_service::{
    compute_unit_price_base, ensure_supplier_owned, upsert_preferred_quote_in_tx,
};
use crate::services::tenant_rbac_service::{can_view_catalog_costs_in_tx, ensure_catalog_manage_in_tx};
use crate::AppState;

fn validate_item_type(raw: &str) -> AppResult<String> {
    validate_item_type_value("item_type", raw)
}

pub async fn list_inventory_items_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant_id: Uuid,
    filter: &InventoryItemFilter,
    page: u32,
    per_page: u32,
    include_cost: bool,
) -> AppResult<(Vec<InventoryItemDto>, i64)> {
    let off = (page - 1) * per_page;
    let where_clause = "WHERE ii.tenant_id = $1 AND ii.deleted_at IS NULL \
        AND ($2::text IS NULL OR ii.item_type::text = $2) \
        AND ($3::text IS NULL OR ii.item_type::text <> $3) \
        AND ($4::uuid IS NULL OR ii.category_id = $4) \
        AND ($5::text IS NULL OR ii.sku_code ILIKE $5 ESCAPE '\\' OR ii.name ILIKE $5 ESCAPE '\\') \
        AND ($6::uuid[] IS NULL OR ii.id = ANY($6))";
    let ids_slice = filter.ids.as_deref();
    let count_sql = format!("SELECT COUNT(*) FROM inventory_items ii {where_clause}");
    let tot: (i64,) = sqlx::query_as(&count_sql)
        .bind(tenant_id).bind(filter.type_filter.as_deref()).bind(filter.exclude_type.as_deref())
        .bind(filter.category_id).bind(filter.search_like.as_deref()).bind(ids_slice)
        .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let list_sql = format!("{SELECT_ITEM_SQL} {where_clause} ORDER BY ii.sku_code ASC LIMIT $7 OFFSET $8");
    let rows: Vec<InventoryItemRow> = sqlx::query_as(&list_sql)
        .bind(tenant_id).bind(filter.type_filter.as_deref()).bind(filter.exclude_type.as_deref())
        .bind(filter.category_id).bind(filter.search_like.as_deref()).bind(ids_slice)
        .bind(i64::from(per_page)).bind(i64::from(off))
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;
    let row_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut ms_map = list_memberships_for_items(tx, tenant_id, &row_ids).await?;
    let items = rows.into_iter().map(|r| {
        let id = r.id;
        let mut dto = map_item_row(r, include_cost);
        dto.substitution_groups = ms_map.remove(&id).unwrap_or_default();
        dto
    }).collect();
    Ok((items, tot.0))
}

pub async fn list_inventory_items(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<InventoryItemQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<InventoryItemDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let p = q.page.unwrap_or(1).max(1);
    let pp = q.per_page.unwrap_or(20).clamp(1, 100);
    let filter = parse_inventory_item_filter(&q)?;
    let (items, tot) = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            let cost_ok = can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let out = list_inventory_items_in_tx(&mut tx, ctx.tenant_id, &filter, p, pp, cost_ok).await?;
            Ok((out, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok_paginated(items, page_meta(p, pp, tot), "Daftar item persediaan")))
}

pub async fn get_inventory_item(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(item_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<InventoryItemDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let res: Option<(
        InventoryItemRow,
        Vec<crate::services::item_substitution_service::ItemSubstitutionMembershipDto>,
        bool,
    )> = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cost_ok = can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let sql = format!(
                "{SELECT_ITEM_SQL} WHERE ii.id = $1 AND ii.tenant_id = $2 AND ii.deleted_at IS NULL"
            );
            let r: Option<InventoryItemRow> = sqlx::query_as(&sql)
                .bind(item_id)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
            let out = match r {
                Some(row) => {
                    let mut map = list_memberships_for_items(&mut tx, ctx.tenant_id, &[row.id]).await?;
                    Some((row, map.remove(&item_id).unwrap_or_default(), cost_ok))
                }
                None => None,
            };
            Ok((out, tx))
        },
    )
    .await?;
    let Some((r, mships, cost_ok)) = res else {
        return Err(AppError::NotFound(
            "Item persediaan tidak ditemukan".to_owned(),
        ));
    };
    let mut dto = map_item_row(r, cost_ok);
    dto.substitution_groups = mships;
    Ok(Json(ApiEnvelope::ok(dto, "Detail item persediaan")))
}

pub async fn create_inventory_item(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateInventoryItemRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<InventoryItemDto>>)> {
    let sku = non_empty("sku_code", &req.sku_code)?;
    let name = non_empty("name", &req.name)?;
    let item_type = validate_item_type(&req.item_type)?;
    let pack_qty = match req.pack_size_base_qty.as_deref() {
        Some(raw) if !raw.trim().is_empty() => parse_pos_dec("pack_size_base_qty", raw)?,
        _ => Decimal::ONE,
    };
    let pack_price_opt = match req.pack_price.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(parse_non_neg_dec("pack_price", raw)?),
        _ => None,
    };
    let unit_cost = match pack_price_opt {
        Some(pp) => compute_unit_price_base(pp, pack_qty)?,
        None => parse_non_neg_dec("reference_unit_cost", &req.reference_unit_cost)?,
    };
    let sync_quote = req.sync_supplier_quote.unwrap_or(false);
    let memberships_in = req.substitution_memberships;
    let min_alert = match req.min_stock_alert.as_deref() {
        Some(raw) if !raw.trim().is_empty() => parse_non_neg_dec("min_stock_alert", raw)?,
        _ => Decimal::ZERO,
    };
    let grams_unit = match req.grams_per_base_unit.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(parse_pos_dec("grams_per_base_unit", raw)?),
        _ => None,
    };
    if req.default_shelf_life_days.is_some_and(|d| d < 0) {
        return Err(AppError::validation(
            "default_shelf_life_days",
            "Umur simpan tidak boleh negatif",
        ));
    }
    let id = Uuid::now_v7();

    let row: (
        InventoryItemRow,
        Vec<crate::services::item_substitution_service::ItemSubstitutionMembershipDto>,
        bool,
    ) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let cost_ok = can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            ensure_category_owned(&mut tx, ctx.tenant_id, req.category_id).await?;
            ensure_unit_owned(&mut tx, ctx.tenant_id, req.base_unit_id, "base_unit_id").await?;
            if let Some(pu) = req.purchase_unit_id {
                ensure_unit_owned(&mut tx, ctx.tenant_id, pu, "purchase_unit_id").await?;
            }
            if let Some(sup_id) = req.preferred_supplier_id {
                ensure_supplier_owned(&mut tx, ctx.tenant_id, sup_id, "preferred_supplier_id").await?;
            }
            ensure_storage_location_owned(&mut tx, ctx.tenant_id, req.default_storage_location_id).await?;
            ensure_media_asset_owned(&mut tx, ctx.tenant_id, req.image_asset_id).await?;
            let (sg_id, sg_code) = if memberships_in.is_some() {
                (None, None)
            } else {
                resolve_dual_sub_group(
                    &mut tx,
                    ctx.tenant_id,
                    req.substitution_group_id,
                    req.substitution_group.as_deref(),
                )
                .await?
            };

            sqlx::query(
                "INSERT INTO inventory_items \
                    (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, \
                     purchase_unit_id, pack_size_base_qty, reference_unit_cost, min_stock_alert, \
                     default_shelf_life_days, default_storage_location_id, substitution_group, \
                     substitution_group_id, grams_per_base_unit, preferred_supplier_id, image_asset_id) \
                 VALUES ($1,$2,$3,$4,$5::inventory_item_type,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)",
            )
            .bind(id).bind(ctx.tenant_id).bind(&sku).bind(&name).bind(&item_type)
            .bind(req.category_id).bind(req.base_unit_id).bind(req.purchase_unit_id)
            .bind(pack_qty).bind(unit_cost).bind(min_alert).bind(req.default_shelf_life_days)
            .bind(req.default_storage_location_id).bind(&sg_code).bind(sg_id)
            .bind(grams_unit).bind(req.preferred_supplier_id).bind(req.image_asset_id)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            if let Some(ref list) = memberships_in {
                let (def_id, def_code) = sync_item_memberships(&mut tx, ctx.tenant_id, id, list).await?;
                sqlx::query("UPDATE inventory_items SET substitution_group_id = $3, substitution_group = $4 WHERE id = $1 AND tenant_id = $2")
                    .bind(id).bind(ctx.tenant_id).bind(def_id).bind(&def_code).execute(&mut *tx).await.map_err(map_db_err)?;
            } else if sg_id.is_some() {
                sync_single_default_membership(&mut tx, ctx.tenant_id, id, sg_id).await?;
            }
            if sync_quote {
                if let (Some(sup_id), Some(pp)) = (req.preferred_supplier_id, pack_price_opt) {
                    let _ = upsert_preferred_quote_in_tx(&mut tx, ctx.tenant_id, sup_id, id, req.purchase_unit_id, pack_qty, pp).await?;
                }
            }

            insert_catalog_audit(
                &mut tx, ctx.tenant_id, ctx.user.user_id, "CATALOG_ITEM_CREATE",
                "inventory_items", id, serde_json::json!({ "sku_code": sku, "item_type": item_type }),
            ).await?;

            let sql = format!("{SELECT_ITEM_SQL} WHERE ii.id = $1 AND ii.tenant_id = $2");
            let r: InventoryItemRow = sqlx::query_as(&sql).bind(id).bind(ctx.tenant_id).fetch_one(&mut *tx).await.map_err(map_db_err)?;
            let mut m_map = list_memberships_for_items(&mut tx, ctx.tenant_id, &[id]).await?;
            Ok(((r, m_map.remove(&id).unwrap_or_default(), cost_ok), tx))
        },
    )
    .await?;

    let mut dto = map_item_row(row.0, row.2);
    dto.substitution_groups = row.1;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Item persediaan dibuat")),
    ))
}

pub async fn update_inventory_item(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(item_id): Path<Uuid>,
    Json(req): Json<UpdateInventoryItemRequest>,
) -> AppResult<Json<ApiEnvelope<InventoryItemDto>>> {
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
    let next_pack_price = match req.pack_price.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_non_neg_dec("pack_price", s)?),
        _ => None,
    };
    let next_cost = match req.reference_unit_cost.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_non_neg_dec("reference_unit_cost", s)?),
        _ => None,
    };
    let sync_quote = req.sync_supplier_quote.unwrap_or(false);
    let memberships_in = req.substitution_memberships;
    let next_min = match req.min_stock_alert.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_non_neg_dec("min_stock_alert", s)?),
        _ => None,
    };
    let next_grams = match req.grams_per_base_unit.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_pos_dec("grams_per_base_unit", s)?),
        _ => None,
    };
    let clear_image = req.clear_image.unwrap_or(false);
    let clear_sg = req.clear_substitution_group.unwrap_or(false);
    let clear_grams = req.clear_grams_per_base_unit.unwrap_or(false);
    let clear_pref = req.clear_preferred_supplier.unwrap_or(false);
    let clear_shelf = req.clear_shelf_life.unwrap_or(false);
    let clear_loc = req.clear_storage_location.unwrap_or(false);
    let clear_pu = req.clear_purchase_unit.unwrap_or(false);

    let row: Option<(
        InventoryItemRow,
        Vec<crate::services::item_substitution_service::ItemSubstitutionMembershipDto>,
        bool,
    )> = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let cost_ok = can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let sql_get = format!("{SELECT_ITEM_SQL} WHERE ii.id = $1 AND ii.tenant_id = $2 AND ii.deleted_at IS NULL");
            let existing: Option<InventoryItemRow> = sqlx::query_as(&sql_get)
                .bind(item_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            let Some(ex) = existing else {
                return Ok((None, tx));
            };

            let cat_id = req.category_id.unwrap_or(ex.category_id);
            let base_uid = req.base_unit_id.unwrap_or(ex.base_unit_id);
            let pur_uid = if clear_pu { None } else { req.purchase_unit_id.or(ex.purchase_unit_id) };
            let loc_id = if clear_loc { None } else { req.default_storage_location_id.or(ex.default_storage_location_id) };
            let img_id = if clear_image { None } else { req.image_asset_id.or(ex.image_asset_id) };
            let pref_sup = if clear_pref { None } else { req.preferred_supplier_id.or(ex.preferred_supplier_id) };
            let grams = if clear_grams { None } else { next_grams.or(ex.grams_per_base_unit) };

            if req.category_id.is_some() { ensure_category_owned(&mut tx, ctx.tenant_id, cat_id).await?; }
            if req.base_unit_id.is_some() { ensure_unit_owned(&mut tx, ctx.tenant_id, base_uid, "base_unit_id").await?; }
            if let Some(pu) = req.purchase_unit_id { ensure_unit_owned(&mut tx, ctx.tenant_id, pu, "purchase_unit_id").await?; }
            if let Some(sp) = req.preferred_supplier_id { ensure_supplier_owned(&mut tx, ctx.tenant_id, sp, "preferred_supplier_id").await?; }
            if !clear_loc && req.default_storage_location_id.is_some() { ensure_storage_location_owned(&mut tx, ctx.tenant_id, loc_id).await?; }
            if !clear_image && req.image_asset_id.is_some() { ensure_media_asset_owned(&mut tx, ctx.tenant_id, img_id).await?; }

            let (sg_id, sg_code) = if let Some(ref list) = memberships_in {
                sync_item_memberships(&mut tx, ctx.tenant_id, item_id, list).await?
            } else if clear_sg {
                sync_single_default_membership(&mut tx, ctx.tenant_id, item_id, None).await?;
                (None, None)
            } else if req.substitution_group_id.is_some() || req.substitution_group.is_some() {
                let pair = resolve_dual_sub_group(&mut tx, ctx.tenant_id, req.substitution_group_id, req.substitution_group.as_deref()).await?;
                sync_single_default_membership(&mut tx, ctx.tenant_id, item_id, pair.0).await?;
                pair
            } else {
                (ex.substitution_group_id, ex.substitution_group)
            };

            let old_cost = ex.reference_unit_cost;
            let sku = next_sku.unwrap_or(ex.sku_code);
            let name = next_name.unwrap_or(ex.name);
            let item_type = next_type.unwrap_or(ex.item_type);
            let pack = next_pack.unwrap_or(ex.pack_size_base_qty);
            let cost = match next_pack_price {
                Some(pp) => compute_unit_price_base(pp, pack)?,
                None => next_cost.unwrap_or(old_cost),
            };
            let min_alert = next_min.unwrap_or(ex.min_stock_alert);
            let shelf = if clear_shelf { None } else { req.default_shelf_life_days.or(ex.default_shelf_life_days) };

            sqlx::query(
                "UPDATE inventory_items \
                 SET sku_code=$3, name=$4, item_type=$5::inventory_item_type, \
                     category_id=$6, base_unit_id=$7, purchase_unit_id=$8, \
                     pack_size_base_qty=$9, reference_unit_cost=$10, min_stock_alert=$11, \
                     default_shelf_life_days=$12, default_storage_location_id=$13, \
                     substitution_group=$14, substitution_group_id=$15, \
                     grams_per_base_unit=$16, preferred_supplier_id=$17, \
                     image_asset_id=$18, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(item_id).bind(ctx.tenant_id).bind(&sku).bind(&name).bind(&item_type)
            .bind(cat_id).bind(base_uid).bind(pur_uid).bind(pack).bind(cost).bind(min_alert)
            .bind(shelf).bind(loc_id).bind(&sg_code).bind(sg_id).bind(grams).bind(pref_sup).bind(img_id)
            .execute(&mut *tx).await.map_err(map_db_err)?;

            if sync_quote {
                if let (Some(sup_id), Some(pp)) = (pref_sup, next_pack_price) {
                    let _ = upsert_preferred_quote_in_tx(&mut tx, ctx.tenant_id, sup_id, item_id, pur_uid, pack, pp).await?;
                }
            }

            let m_count = memberships_in.as_ref().map(|l| l.len()).unwrap_or(0);
            insert_catalog_audit(
                &mut tx, ctx.tenant_id, ctx.user.user_id, "CATALOG_ITEM_UPDATE",
                "inventory_items", item_id,
                serde_json::json!({
                    "sku_code": sku,
                    "old_cost": old_cost.normalize().to_string(),
                    "new_cost": cost.normalize().to_string(),
                    "substitution_group_count": m_count
                }),
            ).await?;

            let refreshed: Option<InventoryItemRow> = sqlx::query_as(&sql_get)
                .bind(item_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            let out = match refreshed {
                Some(r) => {
                    let mut m_map = list_memberships_for_items(&mut tx, ctx.tenant_id, &[item_id]).await?;
                    Some((r, m_map.remove(&item_id).unwrap_or_default(), cost_ok))
                }
                None => None,
            };
            Ok((out, tx))
        },
    ).await?;

    let Some((r, mships, cost_ok)) = row else {
        return Err(AppError::NotFound("Item persediaan tidak ditemukan".to_owned()));
    };
    let mut dto = map_item_row(r, cost_ok);
    dto.substitution_groups = mships;
    Ok(Json(ApiEnvelope::ok(dto, "Item persediaan diperbarui")))
}

pub async fn delete_inventory_item(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(item_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    let affected = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            guard_delete_inventory_item(&mut tx, ctx.tenant_id, item_id).await?;
            let res = sqlx::query(
                "UPDATE inventory_items SET deleted_at = NOW(), updated_at = NOW() \
                 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(item_id).bind(ctx.tenant_id).execute(&mut *tx).await.map_err(map_db_err)?;
            if res.rows_affected() > 0 {
                insert_catalog_audit(
                    &mut tx, ctx.tenant_id, ctx.user.user_id, "CATALOG_ITEM_DELETE",
                    "inventory_items", item_id, serde_json::json!({}),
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
