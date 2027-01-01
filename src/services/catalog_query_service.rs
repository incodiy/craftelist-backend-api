use std::collections::HashMap;

use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;
use crate::routes::catalog_routes::{map_product, ProductDto, ProductRow};
use crate::routes::catalog_variant_routes::{fetch_variants_for_products_batch, ProductVariantDto};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::master_validation::normalize_search;
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Default, Deserialize)]
pub struct ListProductsQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub q: Option<String>,
    pub category_id: Option<Uuid>,
    pub barcode: Option<String>,
    pub fulfillment_mode: Option<String>,
    pub outlet_id: Option<Uuid>,
    pub in_stock_only: Option<bool>,
    pub is_published_storefront: Option<bool>,
    pub has_margin_erosion: Option<bool>,
}

fn norm_opt_trim(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn normalize_fulfillment_filter(raw: Option<&str>) -> Option<&'static str> {
    match raw.map(|s| s.trim().to_ascii_uppercase()).as_deref() {
        Some("WALK_IN") => Some("WALK_IN"),
        Some("PRE_ORDER") => Some("PRE_ORDER"),
        _ => None,
    }
}

fn variant_matches_mode(v: &ProductVariantDto, mode: &str) -> bool {
    match mode {
        "WALK_IN" => matches!(
            v.product_fulfillment_mode.as_str(),
            "MADE_TO_STOCK" | "HYBRID"
        ),
        "PRE_ORDER" => matches!(
            v.product_fulfillment_mode.as_str(),
            "MADE_TO_ORDER_PO" | "HYBRID"
        ),
        _ => true,
    }
}

async fn load_outlet_stock_map_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    item_ids: &[Uuid],
    today: NaiveDate,
) -> AppResult<HashMap<Uuid, (Decimal, bool)>> {
    if item_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, Decimal, bool)> = sqlx::query_as(
        "SELECT inventory_item_id, \
                COALESCE(SUM(qty_remaining), 0) AS qty, \
                COALESCE(BOOL_OR(expiry_date IS NOT NULL AND expiry_date <= ($3::date + 7)), false) AS expiring_soon \
         FROM inventory_lots \
         WHERE tenant_id=$1 AND outlet_id=$2 AND inventory_item_id = ANY($4) \
           AND deleted_at IS NULL AND has_negative_conflict = FALSE AND qty_remaining > 0 \
           AND (expiry_date IS NULL OR expiry_date >= $3::date) \
         GROUP BY inventory_item_id",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(today)
    .bind(item_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(rows.into_iter().map(|(id, qty, exp)| (id, (qty, exp))).collect())
}

/// Paginated, server-searchable product listing with optional barcode lookup,
/// fulfillment filtering, and batched FEFO available stock per `outlet_id`.
pub async fn list_products_filtered_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    include_cost: bool,
    q: &ListProductsQuery,
) -> AppResult<(Vec<ProductDto>, i64, u32, u32)> {
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let search = norm_opt_trim(q.q.as_deref());
    let like_q = normalize_search(q.q.as_deref());
    let barcode = norm_opt_trim(q.barcode.as_deref());
    let mode = normalize_fulfillment_filter(q.fulfillment_mode.as_deref());
    let pub_filter = q.is_published_storefront;
    let outlet_id = q.outlet_id;
    let in_stock_only = q.in_stock_only.unwrap_or(false) && outlet_id.is_some();
    let today = if outlet_id.is_some() {
        tenant_local_now_in_tx(tx, tenant_id).await?.0
    } else {
        chrono::Utc::now().date_naive()
    };

    let tot: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM products p \
         WHERE p.tenant_id=$1 AND p.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR p.category_id=$2) \
           AND ($3::text IS NULL OR p.name ILIKE $3 ESCAPE '\\' OR p.slug ILIKE $3 ESCAPE '\\' OR EXISTS ( \
                 SELECT 1 FROM product_variants pv \
                 WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                   AND (pv.sku_code ILIKE $3 ESCAPE '\\' OR pv.name ILIKE $3 ESCAPE '\\' OR LOWER(COALESCE(pv.barcode,'')) = LOWER($4)) \
               )) \
           AND ($5::text IS NULL OR EXISTS ( \
                 SELECT 1 FROM product_variants pv \
                 WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                   AND pv.is_active=TRUE \
                   AND (LOWER(COALESCE(pv.barcode,'')) = LOWER($5) OR LOWER(pv.sku_code) = LOWER($5)) \
               )) \
           AND ($6::text IS NULL OR ( \
                 ($6 = 'WALK_IN' AND p.is_ready_stock_enabled = TRUE AND EXISTS ( \
                   SELECT 1 FROM product_variants pv \
                   WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                     AND pv.is_active=TRUE AND pv.product_fulfillment_mode IN ('MADE_TO_STOCK','HYBRID') \
                 )) OR \
                 ($6 = 'PRE_ORDER' AND p.is_preorder_enabled = TRUE AND EXISTS ( \
                   SELECT 1 FROM product_variants pv \
                   WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                     AND pv.is_active=TRUE AND pv.product_fulfillment_mode IN ('MADE_TO_ORDER_PO','HYBRID') \
                 )) \
               )) \
           AND ($7::boolean = FALSE OR EXISTS ( \
                 SELECT 1 FROM product_variants pv \
                 JOIN inventory_lots il ON il.tenant_id=pv.tenant_id \
                   AND il.inventory_item_id=pv.linked_inventory_item_id \
                 WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                   AND pv.is_active=TRUE AND il.outlet_id=$8 AND il.deleted_at IS NULL \
                   AND il.has_negative_conflict=FALSE AND il.qty_remaining > 0 \
                   AND (il.expiry_date IS NULL OR il.expiry_date >= $9::date) \
               )) \
           AND ($10::boolean IS NULL OR p.is_published_storefront = $10)",
    )
    .bind(tenant_id)
    .bind(q.category_id)
    .bind(&like_q)
    .bind(search.as_deref().unwrap_or(""))
    .bind(&barcode)
    .bind(mode)
    .bind(in_stock_only)
    .bind(outlet_id)
    .bind(today)
    .bind(pub_filter)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let rows: Vec<ProductRow> = sqlx::query_as(
        "SELECT p.id, p.category_id, p.name, p.slug, p.description, \
                p.is_preorder_enabled, p.is_ready_stock_enabled, \
                p.is_published_storefront, p.image_asset_id, m.public_url \
         FROM products p \
         LEFT JOIN public_media_assets m \
           ON m.id = p.image_asset_id AND m.tenant_id = p.tenant_id AND m.deleted_at IS NULL \
         WHERE p.tenant_id=$1 AND p.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR p.category_id=$2) \
           AND ($3::text IS NULL OR p.name ILIKE $3 ESCAPE '\\' OR p.slug ILIKE $3 ESCAPE '\\' OR EXISTS ( \
                 SELECT 1 FROM product_variants pv \
                 WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                   AND (pv.sku_code ILIKE $3 ESCAPE '\\' OR pv.name ILIKE $3 ESCAPE '\\' OR LOWER(COALESCE(pv.barcode,'')) = LOWER($4)) \
               )) \
           AND ($5::text IS NULL OR EXISTS ( \
                 SELECT 1 FROM product_variants pv \
                 WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                   AND pv.is_active=TRUE \
                   AND (LOWER(COALESCE(pv.barcode,'')) = LOWER($5) OR LOWER(pv.sku_code) = LOWER($5)) \
               )) \
           AND ($6::text IS NULL OR ( \
                 ($6 = 'WALK_IN' AND p.is_ready_stock_enabled = TRUE AND EXISTS ( \
                   SELECT 1 FROM product_variants pv \
                   WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                     AND pv.is_active=TRUE AND pv.product_fulfillment_mode IN ('MADE_TO_STOCK','HYBRID') \
                 )) OR \
                 ($6 = 'PRE_ORDER' AND p.is_preorder_enabled = TRUE AND EXISTS ( \
                   SELECT 1 FROM product_variants pv \
                   WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                     AND pv.is_active=TRUE AND pv.product_fulfillment_mode IN ('MADE_TO_ORDER_PO','HYBRID') \
                 )) \
               )) \
           AND ($7::boolean = FALSE OR EXISTS ( \
                 SELECT 1 FROM product_variants pv \
                 JOIN inventory_lots il ON il.tenant_id=pv.tenant_id \
                   AND il.inventory_item_id=pv.linked_inventory_item_id \
                 WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
                   AND pv.is_active=TRUE AND il.outlet_id=$8 AND il.deleted_at IS NULL \
                   AND il.has_negative_conflict=FALSE AND il.qty_remaining > 0 \
                   AND (il.expiry_date IS NULL OR il.expiry_date >= $9::date) \
               )) \
           AND ($10::boolean IS NULL OR p.is_published_storefront = $10) \
         ORDER BY \
           CASE WHEN $8::uuid IS NOT NULL AND EXISTS ( \
             SELECT 1 FROM product_variants pv \
             JOIN inventory_lots il ON il.tenant_id=pv.tenant_id \
               AND il.inventory_item_id=pv.linked_inventory_item_id \
             WHERE pv.tenant_id=p.tenant_id AND pv.product_id=p.id AND pv.deleted_at IS NULL \
               AND pv.is_active=TRUE AND il.outlet_id=$8 AND il.deleted_at IS NULL \
               AND il.has_negative_conflict=FALSE AND il.qty_remaining > 0 \
               AND (il.expiry_date IS NULL OR il.expiry_date >= $9::date) \
           ) THEN 0 ELSE 1 END ASC, \
           p.created_at DESC LIMIT $11 OFFSET $12",
    )
    .bind(tenant_id)
    .bind(q.category_id)
    .bind(&like_q)
    .bind(search.as_deref().unwrap_or(""))
    .bind(&barcode)
    .bind(mode)
    .bind(in_stock_only)
    .bind(outlet_id)
    .bind(today)
    .bind(pub_filter)
    .bind(i64::from(per_page))
    .bind(i64::from(offset))
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let prod_ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
    let mut vars_map =
        fetch_variants_for_products_batch(tx, tenant_id, &prod_ids, include_cost).await?;
    let plan_rows: Vec<(Uuid, Uuid)> = if prod_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "SELECT DISTINCT ON (launched_product_id) launched_product_id, id \
             FROM product_plans \
             WHERE tenant_id=$1 AND launched_product_id = ANY($2) AND deleted_at IS NULL \
             ORDER BY launched_product_id, updated_at DESC",
        )
        .bind(tenant_id)
        .bind(&prod_ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?
    };
    let plan_map: HashMap<Uuid, Uuid> = plan_rows.into_iter().collect();

    let mut out = Vec::with_capacity(rows.len());
    let mut item_ids: Vec<Uuid> = Vec::new();
    for r in rows {
        let mut vars = vars_map.remove(&r.0).unwrap_or_default();
        if let Some(m) = mode {
            vars.retain(|v| variant_matches_mode(v, m));
        }
        if let Some(ref b) = barcode {
            let b_low = b.to_ascii_lowercase();
            vars.retain(|v| {
                v.barcode.as_deref().is_some_and(|vb| vb.to_ascii_lowercase() == b_low)
                    || v.sku_code.to_ascii_lowercase() == b_low
            });
        }
        for v in &vars {
            if !item_ids.contains(&v.linked_inventory_item_id) {
                item_ids.push(v.linked_inventory_item_id);
            }
        }
        let mut dto = map_product(r, vars);
        dto.source_plan_id = plan_map.get(&dto.id).copied();
        out.push(dto);
    }

    if let Some(oid) = outlet_id {
        let stock_map = load_outlet_stock_map_in_tx(tx, tenant_id, oid, &item_ids, today).await?;
        let min_rows: Vec<(Uuid, Option<Decimal>)> = if item_ids.is_empty() {
            Vec::new()
        } else {
            sqlx::query_as(
                "SELECT id, min_stock_alert FROM inventory_items \
                 WHERE tenant_id=$1 AND id = ANY($2)",
            )
            .bind(tenant_id)
            .bind(&item_ids)
            .fetch_all(&mut **tx)
            .await
            .map_err(map_db_err)?
        };
        let min_map: HashMap<Uuid, Option<Decimal>> = min_rows.into_iter().collect();

        for prod in &mut out {
            for v in &mut prod.variants {
                if let Some((qty, exp)) = stock_map.get(&v.linked_inventory_item_id) {
                    v.available_qty = Some(round_scale4(*qty).to_string());
                    v.has_expiring_soon = *exp;
                } else {
                    v.available_qty = Some("0.0000".to_owned());
                    v.has_expiring_soon = false;
                }
                if let Some(Some(min_alert)) = min_map.get(&v.linked_inventory_item_id) {
                    v.min_stock_alert = Some(round_scale4(*min_alert).to_string());
                }
            }
        }
    }

    let mut total_count = tot.0;
    if q.has_margin_erosion == Some(true) && include_cost {
        out.retain(|p| p.variants.iter().any(|v| v.is_margin_eroded));
        total_count = out.len() as i64;
    }

    Ok((out, total_count, page, per_page))
}
