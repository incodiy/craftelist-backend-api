-- 0048_catalog_integrity_and_rls.down.sql
-- Reverts 0048_catalog_integrity_and_rls.up.sql safely for UP -> DOWN -> UP rollback drills.

DROP POLICY IF EXISTS public_product_variants_read ON product_variants;
CREATE POLICY public_product_variants_read ON product_variants
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = TRUE
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

DROP POLICY IF EXISTS public_read_product_images ON product_images;
CREATE POLICY public_read_product_images ON product_images
    FOR SELECT TO craftelist_role_public
    USING (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

ALTER TABLE product_modifiers
    DROP CONSTRAINT IF EXISTS chk_product_modifiers_price_non_neg;
ALTER TABLE products
    DROP CONSTRAINT IF EXISTS chk_products_slug_format;
ALTER TABLE modifier_groups
    DROP CONSTRAINT IF EXISTS chk_modifier_groups_bounds;

DROP INDEX IF EXISTS uq_product_variants_sku_active;
CREATE UNIQUE INDEX uq_product_variants_sku_active
    ON product_variants (tenant_id, sku_code)
    WHERE deleted_at IS NULL;

DROP INDEX IF EXISTS uq_inventory_items_sku_active;
CREATE UNIQUE INDEX uq_inventory_items_sku_active
    ON inventory_items (tenant_id, sku_code)
    WHERE deleted_at IS NULL;

DROP INDEX IF EXISTS uq_product_images_primary;
