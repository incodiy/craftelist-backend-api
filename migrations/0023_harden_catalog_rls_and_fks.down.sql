-- Migration 0023 (DOWN): Revert Catalog composite tenant FKs & restore table-level public grants

GRANT SELECT ON TABLE
    products,
    product_variants,
    modifier_groups,
    product_modifiers,
    product_modifier_group_links,
    public_media_assets
TO craftelist_role_public;

ALTER TABLE product_modifier_group_links
    DROP CONSTRAINT IF EXISTS product_modifier_group_links_product_id_fkey,
    DROP CONSTRAINT IF EXISTS product_modifier_group_links_modifier_group_id_fkey;

ALTER TABLE product_modifier_group_links
    ADD CONSTRAINT product_modifier_group_links_product_id_fkey
        FOREIGN KEY (product_id) REFERENCES products (id) ON DELETE RESTRICT,
    ADD CONSTRAINT product_modifier_group_links_modifier_group_id_fkey
        FOREIGN KEY (modifier_group_id) REFERENCES modifier_groups (id) ON DELETE RESTRICT;

ALTER TABLE product_modifiers
    DROP CONSTRAINT IF EXISTS product_modifiers_modifier_group_id_fkey,
    DROP CONSTRAINT IF EXISTS product_modifiers_linked_inventory_item_id_fkey;

ALTER TABLE product_modifiers
    ADD CONSTRAINT product_modifiers_modifier_group_id_fkey
        FOREIGN KEY (modifier_group_id) REFERENCES modifier_groups (id) ON DELETE RESTRICT,
    ADD CONSTRAINT product_modifiers_linked_inventory_item_id_fkey
        FOREIGN KEY (linked_inventory_item_id) REFERENCES inventory_items (id) ON DELETE RESTRICT;

ALTER TABLE product_variants
    DROP CONSTRAINT IF EXISTS product_variants_product_id_fkey,
    DROP CONSTRAINT IF EXISTS product_variants_linked_inventory_item_id_fkey;

ALTER TABLE product_variants
    ADD CONSTRAINT product_variants_product_id_fkey
        FOREIGN KEY (product_id) REFERENCES products (id) ON DELETE RESTRICT,
    ADD CONSTRAINT product_variants_linked_inventory_item_id_fkey
        FOREIGN KEY (linked_inventory_item_id) REFERENCES inventory_items (id) ON DELETE RESTRICT;

ALTER TABLE products
    DROP CONSTRAINT IF EXISTS products_category_id_fkey,
    DROP CONSTRAINT IF EXISTS products_image_asset_id_fkey;

ALTER TABLE products
    ADD CONSTRAINT products_category_id_fkey
        FOREIGN KEY (category_id) REFERENCES categories (id) ON DELETE RESTRICT,
    ADD CONSTRAINT products_image_asset_id_fkey
        FOREIGN KEY (image_asset_id) REFERENCES public_media_assets (id) ON DELETE RESTRICT;

ALTER TABLE inventory_items
    DROP CONSTRAINT IF EXISTS inventory_items_category_id_fkey,
    DROP CONSTRAINT IF EXISTS inventory_items_base_unit_id_fkey,
    DROP CONSTRAINT IF EXISTS inventory_items_purchase_unit_id_fkey,
    DROP CONSTRAINT IF EXISTS inventory_items_default_storage_location_id_fkey,
    DROP CONSTRAINT IF EXISTS inventory_items_image_asset_id_fkey;

ALTER TABLE inventory_items
    ADD CONSTRAINT inventory_items_category_id_fkey
        FOREIGN KEY (category_id) REFERENCES categories (id) ON DELETE RESTRICT,
    ADD CONSTRAINT inventory_items_base_unit_id_fkey
        FOREIGN KEY (base_unit_id) REFERENCES units (id) ON DELETE RESTRICT,
    ADD CONSTRAINT inventory_items_purchase_unit_id_fkey
        FOREIGN KEY (purchase_unit_id) REFERENCES units (id) ON DELETE RESTRICT,
    ADD CONSTRAINT inventory_items_default_storage_location_id_fkey
        FOREIGN KEY (default_storage_location_id) REFERENCES storage_locations (id) ON DELETE RESTRICT,
    ADD CONSTRAINT inventory_items_image_asset_id_fkey
        FOREIGN KEY (image_asset_id) REFERENCES public_media_assets (id) ON DELETE RESTRICT;

ALTER TABLE modifier_groups DROP CONSTRAINT IF EXISTS uq_modifier_groups_tenant_id;
ALTER TABLE products DROP CONSTRAINT IF EXISTS uq_products_tenant_id;
ALTER TABLE inventory_items DROP CONSTRAINT IF EXISTS uq_inventory_items_tenant_id;
ALTER TABLE public_media_assets DROP CONSTRAINT IF EXISTS uq_public_media_assets_tenant_id;
ALTER TABLE storage_locations DROP CONSTRAINT IF EXISTS uq_storage_locations_tenant_id;
ALTER TABLE units DROP CONSTRAINT IF EXISTS uq_units_tenant_id;
ALTER TABLE categories DROP CONSTRAINT IF EXISTS uq_categories_tenant_id;
