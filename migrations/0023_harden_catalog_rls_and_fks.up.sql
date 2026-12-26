-- Migration 0023 (UP): Harden Catalog composite tenant FKs & column-level public grants (PRD-F-04, ADR-016)
-- 1. Enforces composite (tenant_id, id) FKs across catalog tables because PostgreSQL FK checks bypass RLS.
-- 2. Replaces table-level SELECT for craftelist_role_public with explicit column-level GRANT SELECT (...)
--    so future internal/cost columns are never auto-exposed to public endpoints.

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_categories_tenant_id') THEN
        ALTER TABLE categories ADD CONSTRAINT uq_categories_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_units_tenant_id') THEN
        ALTER TABLE units ADD CONSTRAINT uq_units_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_storage_locations_tenant_id') THEN
        ALTER TABLE storage_locations ADD CONSTRAINT uq_storage_locations_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_public_media_assets_tenant_id') THEN
        ALTER TABLE public_media_assets ADD CONSTRAINT uq_public_media_assets_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_inventory_items_tenant_id') THEN
        ALTER TABLE inventory_items ADD CONSTRAINT uq_inventory_items_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_products_tenant_id') THEN
        ALTER TABLE products ADD CONSTRAINT uq_products_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_modifier_groups_tenant_id') THEN
        ALTER TABLE modifier_groups ADD CONSTRAINT uq_modifier_groups_tenant_id UNIQUE (tenant_id, id);
    END IF;
END $$;

-- inventory_items composite tenant FKs
ALTER TABLE inventory_items
    DROP CONSTRAINT IF EXISTS inventory_items_category_id_fkey,
    DROP CONSTRAINT IF EXISTS inventory_items_base_unit_id_fkey,
    DROP CONSTRAINT IF EXISTS inventory_items_purchase_unit_id_fkey,
    DROP CONSTRAINT IF EXISTS inventory_items_default_storage_location_id_fkey,
    DROP CONSTRAINT IF EXISTS inventory_items_image_asset_id_fkey;

ALTER TABLE inventory_items
    ADD CONSTRAINT inventory_items_category_id_fkey
        FOREIGN KEY (tenant_id, category_id) REFERENCES categories (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT inventory_items_base_unit_id_fkey
        FOREIGN KEY (tenant_id, base_unit_id) REFERENCES units (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT inventory_items_purchase_unit_id_fkey
        FOREIGN KEY (tenant_id, purchase_unit_id) REFERENCES units (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT inventory_items_default_storage_location_id_fkey
        FOREIGN KEY (tenant_id, default_storage_location_id) REFERENCES storage_locations (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT inventory_items_image_asset_id_fkey
        FOREIGN KEY (tenant_id, image_asset_id) REFERENCES public_media_assets (tenant_id, id) ON DELETE RESTRICT;

-- products composite tenant FKs
ALTER TABLE products
    DROP CONSTRAINT IF EXISTS products_category_id_fkey,
    DROP CONSTRAINT IF EXISTS products_image_asset_id_fkey;

ALTER TABLE products
    ADD CONSTRAINT products_category_id_fkey
        FOREIGN KEY (tenant_id, category_id) REFERENCES categories (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT products_image_asset_id_fkey
        FOREIGN KEY (tenant_id, image_asset_id) REFERENCES public_media_assets (tenant_id, id) ON DELETE RESTRICT;

-- product_variants composite tenant FKs
ALTER TABLE product_variants
    DROP CONSTRAINT IF EXISTS product_variants_product_id_fkey,
    DROP CONSTRAINT IF EXISTS product_variants_linked_inventory_item_id_fkey;

ALTER TABLE product_variants
    ADD CONSTRAINT product_variants_product_id_fkey
        FOREIGN KEY (tenant_id, product_id) REFERENCES products (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT product_variants_linked_inventory_item_id_fkey
        FOREIGN KEY (tenant_id, linked_inventory_item_id) REFERENCES inventory_items (tenant_id, id) ON DELETE RESTRICT;

-- product_modifiers composite tenant FKs
ALTER TABLE product_modifiers
    DROP CONSTRAINT IF EXISTS product_modifiers_modifier_group_id_fkey,
    DROP CONSTRAINT IF EXISTS product_modifiers_linked_inventory_item_id_fkey;

ALTER TABLE product_modifiers
    ADD CONSTRAINT product_modifiers_modifier_group_id_fkey
        FOREIGN KEY (tenant_id, modifier_group_id) REFERENCES modifier_groups (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT product_modifiers_linked_inventory_item_id_fkey
        FOREIGN KEY (tenant_id, linked_inventory_item_id) REFERENCES inventory_items (tenant_id, id) ON DELETE RESTRICT;

-- product_modifier_group_links composite tenant FKs
ALTER TABLE product_modifier_group_links
    DROP CONSTRAINT IF EXISTS product_modifier_group_links_product_id_fkey,
    DROP CONSTRAINT IF EXISTS product_modifier_group_links_modifier_group_id_fkey;

ALTER TABLE product_modifier_group_links
    ADD CONSTRAINT product_modifier_group_links_product_id_fkey
        FOREIGN KEY (tenant_id, product_id) REFERENCES products (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT product_modifier_group_links_modifier_group_id_fkey
        FOREIGN KEY (tenant_id, modifier_group_id) REFERENCES modifier_groups (tenant_id, id) ON DELETE RESTRICT;

-- Replace table-level SELECT for craftelist_role_public with strict column-level SELECT
REVOKE SELECT ON TABLE
    products,
    product_variants,
    modifier_groups,
    product_modifiers,
    product_modifier_group_links,
    public_media_assets
FROM craftelist_role_public;

GRANT SELECT (
    id, tenant_id, category_id, name, slug, description,
    is_preorder_enabled, is_ready_stock_enabled, is_published_storefront,
    image_asset_id, created_at, updated_at, deleted_at
) ON products TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, product_id, sku_code, name, barcode,
    linked_inventory_item_id, product_fulfillment_mode, po_quota_weight,
    selling_price, weight_gram, is_active, created_at, updated_at, deleted_at
) ON product_variants TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, name, selection_mode, min_select, max_select,
    is_required, created_at, updated_at, deleted_at
) ON modifier_groups TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, modifier_group_id, name, price_delta,
    linked_inventory_item_id, linked_qty_base, deduction_trigger,
    created_at, updated_at, deleted_at
) ON product_modifiers TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, product_id, modifier_group_id, sort_order,
    created_at, updated_at, deleted_at
) ON product_modifier_group_links TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, media_kind, storage_bucket, object_key,
    public_url, mime_type, size_bytes, sha256_hex, created_at
) ON public_media_assets TO craftelist_role_public;
