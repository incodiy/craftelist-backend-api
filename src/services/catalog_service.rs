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
         WHERE id = $1 AND tenant_id = $2 AND media_kind = 'PRODUCT_IMAGE'",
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
