use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

/// Records a security/operational audit entry for catalog mutations inside the active tenant tx.
pub async fn insert_catalog_audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    action: &str,
    entity_table: &str,
    entity_id: Uuid,
    metadata: serde_json::Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
            (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1, $2, $3, $4, $5, $6, 'ALLOW'::audit_result, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(action)
    .bind(entity_table)
    .bind(entity_id)
    .bind(metadata)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(())
}

/// Ensures an optional `public_media_assets` ID exists and belongs to the active tenant.
pub async fn ensure_media_asset_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    asset_id: Option<Uuid>,
) -> AppResult<()> {
    let Some(id) = asset_id else {
        return Ok(());
    };
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM public_media_assets \
         WHERE id = $1 AND tenant_id = $2 AND media_kind = 'PRODUCT_IMAGE' AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if ok.is_none() {
        return Err(AppError::validation(
            "image_asset_id",
            "Foto produk tidak ditemukan atau bukan milik tenant ini",
        ));
    }
    Ok(())
}

/// Ensures an inventory category belongs to the active tenant and is not soft-deleted.
pub async fn ensure_category_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    category_id: Uuid,
) -> AppResult<()> {
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM categories WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(category_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if ok.is_none() {
        return Err(AppError::validation(
            "category_id",
            "Kategori tidak ditemukan atau tidak aktif",
        ));
    }
    Ok(())
}

/// Ensures a unit belongs to the active tenant and is not soft-deleted.
pub async fn ensure_unit_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    unit_id: Uuid,
    field: &str,
) -> AppResult<()> {
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM units WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(unit_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if ok.is_none() {
        return Err(AppError::validation(
            field,
            "Satuan tidak ditemukan atau tidak aktif",
        ));
    }
    Ok(())
}

/// Ensures an optional storage location belongs to the active tenant.
pub async fn ensure_storage_location_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    location_id: Option<Uuid>,
) -> AppResult<()> {
    let Some(id) = location_id else {
        return Ok(());
    };
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM storage_locations WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if ok.is_none() {
        return Err(AppError::validation(
            "default_storage_location_id",
            "Lokasi simpan tidak ditemukan atau tidak aktif",
        ));
    }
    Ok(())
}

/// Ensures an inventory item belongs to the active tenant and is not soft-deleted.
pub async fn ensure_inventory_item_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
    field: &str,
) -> AppResult<()> {
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM inventory_items WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(item_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if ok.is_none() {
        return Err(AppError::validation(
            field,
            "Item persediaan tidak ditemukan atau bukan milik tenant ini",
        ));
    }
    Ok(())
}

/// Ensures a modifier group belongs to the active tenant and is not soft-deleted.
pub async fn ensure_modifier_group_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    group_id: Uuid,
) -> AppResult<()> {
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM modifier_groups WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(group_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if ok.is_none() {
        return Err(AppError::validation(
            "modifier_group_id",
            "Grup modifier tidak ditemukan atau bukan milik tenant ini",
        ));
    }
    Ok(())
}

/// Blocks soft-deleting an inventory item referenced by active variants, recipes, modifiers, or live stock lots.
pub async fn guard_delete_inventory_item(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
) -> AppResult<()> {
    let (var_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_variants \
         WHERE tenant_id = $1 AND linked_inventory_item_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if var_cnt > 0 {
        return Err(AppError::Conflict(
            "Item masih dipakai oleh varian produk aktif".to_owned(),
        ));
    }

    let (rec_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM recipe_ingredients ri \
         JOIN recipes r ON r.id = ri.recipe_id AND r.tenant_id = ri.tenant_id \
         WHERE ri.tenant_id = $1 AND ri.inventory_item_id = $2 \
           AND ri.deleted_at IS NULL AND r.deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if rec_cnt > 0 {
        return Err(AppError::Conflict(
            "Item masih terpakai di komposisi resep aktif".to_owned(),
        ));
    }

    let (mod_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_modifiers \
         WHERE tenant_id = $1 AND linked_inventory_item_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if mod_cnt > 0 {
        return Err(AppError::Conflict(
            "Item masih ditautkan ke opsi modifier aktif".to_owned(),
        ));
    }

    let (lot_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM inventory_lots \
         WHERE tenant_id = $1 AND inventory_item_id = $2 \
           AND deleted_at IS NULL AND qty_remaining > $3",
    )
    .bind(tenant_id)
    .bind(item_id)
    .bind(Decimal::ZERO)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if lot_cnt > 0 {
        return Err(AppError::Conflict(
            "Item masih memiliki lot stok aktif (> 0). Habiskan atau write-off stok terlebih dahulu".to_owned(),
        ));
    }

    let (plan_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_plan_lines ppl \
         JOIN product_plan_scenarios pps ON pps.id = ppl.scenario_id AND pps.tenant_id = ppl.tenant_id \
         JOIN product_plans pp ON pp.id = pps.plan_id AND pp.tenant_id = ppl.tenant_id \
         WHERE ppl.tenant_id = $1 AND ppl.inventory_item_id = $2 \
           AND ppl.deleted_at IS NULL AND pps.deleted_at IS NULL AND pp.deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if plan_cnt > 0 {
        return Err(AppError::Conflict(
            "Item masih dipakai pada baris Rencana Produk (Product Studio) aktif".to_owned(),
        ));
    }

    let (po_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM purchase_order_items poi \
         JOIN purchase_orders po ON po.id = poi.purchase_order_id AND po.tenant_id = poi.tenant_id \
         WHERE poi.tenant_id = $1 AND poi.inventory_item_id = $2 \
           AND poi.deleted_at IS NULL AND po.deleted_at IS NULL \
           AND po.status = 'DRAFT'::purchase_order_status",
    )
    .bind(tenant_id)
    .bind(item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if po_cnt > 0 {
        return Err(AppError::Conflict(
            "Item masih terdaftar pada Purchase Order berstatus DRAFT".to_owned(),
        ));
    }

    let (trf_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM stock_transfer_items sti \
         JOIN stock_transfers st ON st.id = sti.stock_transfer_id AND st.tenant_id = sti.tenant_id \
         JOIN inventory_lots il ON il.id = sti.source_lot_id AND il.tenant_id = sti.tenant_id \
         WHERE sti.tenant_id = $1 AND il.inventory_item_id = $2 \
           AND sti.deleted_at IS NULL AND st.deleted_at IS NULL \
           AND st.status IN ('DRAFT'::stock_transfer_status, 'IN_TRANSIT'::stock_transfer_status)",
    )
    .bind(tenant_id)
    .bind(item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if trf_cnt > 0 {
        return Err(AppError::Conflict(
            "Item sedang terlibat dalam transfer stok antar-outlet yang belum selesai".to_owned(),
        ));
    }
    Ok(())
}

/// Validates clean URL-safe lowercase storefront slugs (`^[a-z0-9]+(-[a-z0-9]+)*$`).
pub fn validate_product_slug(raw: &str) -> AppResult<String> {
    let slug = raw.trim().to_ascii_lowercase();
    let valid_chars = !slug.is_empty()
        && slug.len() <= 120
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid_chars {
        return Err(AppError::validation(
            "slug",
            "Slug hanya boleh huruf kecil, angka, dan tanda hubung tunggal (contoh: brownies-fudge-20)",
        ));
    }
    Ok(slug)
}

/// Keeps `product_images` primary photo synchronized whenever `products.image_asset_id` changes.
pub async fn sync_primary_product_image_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    product_id: Uuid,
    image_asset_id: Option<Uuid>,
) -> AppResult<()> {
    match image_asset_id {
        None => {
            sqlx::query(
                "UPDATE product_images SET is_primary = FALSE \
                 WHERE tenant_id = $1 AND product_id = $2 AND is_primary = TRUE",
            )
            .bind(tenant_id)
            .bind(product_id)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
        Some(asset_id) => {
            sqlx::query(
                "UPDATE product_images SET is_primary = FALSE \
                 WHERE tenant_id = $1 AND product_id = $2 AND is_primary = TRUE AND media_asset_id <> $3",
            )
            .bind(tenant_id)
            .bind(product_id)
            .bind(asset_id)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
            sqlx::query(
                "INSERT INTO product_images (id, tenant_id, product_id, media_asset_id, sort_order, is_primary) \
                 VALUES ($1, $2, $3, $4, 0, TRUE) \
                 ON CONFLICT (tenant_id, product_id, media_asset_id) DO UPDATE \
                   SET is_primary = TRUE, sort_order = 0",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(product_id)
            .bind(asset_id)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
    }
    Ok(())
}

/// Blocks soft-deleting a modifier option referenced by non-final active orders.
pub async fn guard_delete_modifier(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    modifier_id: Uuid,
) -> AppResult<()> {
    let (active_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM order_item_modifiers oim \
         JOIN order_items oi ON oi.id = oim.order_item_id AND oi.tenant_id = oim.tenant_id \
         JOIN orders o ON o.id = oi.order_id AND o.tenant_id = oi.tenant_id \
         WHERE oim.tenant_id = $1 AND oim.product_modifier_id = $2 \
           AND o.status::text NOT IN ('COMPLETED', 'VOIDED', 'REFUNDED', 'EXPIRED', 'CANCELLED')",
    )
    .bind(tenant_id)
    .bind(modifier_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if active_cnt > 0 {
        return Err(AppError::Conflict(
            "Opsi modifier masih dipakai oleh pesanan aktif yang belum selesai".to_owned(),
        ));
    }
    Ok(())
}

/// Blocks soft-deleting a product or variant referenced by non-final active orders.
pub async fn guard_delete_product(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    product_id: Uuid,
) -> AppResult<()> {
    let (active_orders,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM order_items oi \
         JOIN orders o ON o.id = oi.order_id AND o.tenant_id = oi.tenant_id \
         JOIN product_variants pv ON pv.id = oi.product_variant_id AND pv.tenant_id = oi.tenant_id \
         WHERE oi.tenant_id = $1 AND pv.product_id = $2 \
           AND o.status::text NOT IN ('COMPLETED', 'VOIDED', 'REFUNDED', 'EXPIRED', 'CANCELLED')",
    )
    .bind(tenant_id)
    .bind(product_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if active_orders > 0 {
        return Err(AppError::Conflict(
            "Produk masih memiliki pesanan aktif yang belum selesai".to_owned(),
        ));
    }
    Ok(())
}

pub async fn guard_delete_variant(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    variant_id: Uuid,
) -> AppResult<()> {
    let (active_orders,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM order_items oi \
         JOIN orders o ON o.id = oi.order_id AND o.tenant_id = oi.tenant_id \
         WHERE oi.tenant_id = $1 AND oi.product_variant_id = $2 \
           AND o.status::text NOT IN ('COMPLETED', 'VOIDED', 'REFUNDED', 'EXPIRED', 'CANCELLED')",
    )
    .bind(tenant_id)
    .bind(variant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if active_orders > 0 {
        return Err(AppError::Conflict(
            "Varian masih memiliki pesanan aktif yang belum selesai".to_owned(),
        ));
    }
    Ok(())
}

pub async fn guard_delete_modifier_group(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    group_id: Uuid,
) -> AppResult<()> {
    let (opt_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_modifiers \
         WHERE tenant_id = $1 AND modifier_group_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(group_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if opt_cnt > 0 {
        return Err(AppError::Conflict(
            "Grup modifier masih memiliki opsi aktif. Hapus opsi di dalamnya terlebih dahulu".to_owned(),
        ));
    }
    let (link_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_modifier_group_links \
         WHERE tenant_id = $1 AND modifier_group_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(group_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if link_cnt > 0 {
        return Err(AppError::Conflict(
            "Grup modifier masih ditautkan ke produk aktif. Lepas tautan terlebih dahulu".to_owned(),
        ));
    }
    Ok(())
}
