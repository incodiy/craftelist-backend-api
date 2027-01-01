-- 0048_catalog_integrity_and_rls.up.sql
-- Craftelist PostgreSQL 16 — Bahan, Katalog & Modifier Integrity Hardening (Enh-20 / PRD-F-04)
-- Append-only migration (Invariant #5, #6, #7).

-- 1. Ensure at most one primary gallery photo per product
CREATE UNIQUE INDEX IF NOT EXISTS uq_product_images_primary
    ON product_images (tenant_id, product_id)
    WHERE is_primary = TRUE;

-- 2. Backfill product_images primary rows for products that already have products.image_asset_id
INSERT INTO product_images (id, tenant_id, product_id, media_asset_id, sort_order, is_primary)
SELECT gen_random_uuid(), p.tenant_id, p.id, p.image_asset_id, 0, TRUE
FROM products p
JOIN public_media_assets m
  ON m.id = p.image_asset_id
 AND m.tenant_id = p.tenant_id
 AND m.deleted_at IS NULL
WHERE p.deleted_at IS NULL
  AND p.image_asset_id IS NOT NULL
  AND NOT EXISTS (
      SELECT 1 FROM product_images pi
      WHERE pi.tenant_id = p.tenant_id
        AND pi.product_id = p.id
        AND pi.is_primary = TRUE
  )
ON CONFLICT (tenant_id, product_id, media_asset_id) DO UPDATE
    SET is_primary = TRUE, sort_order = 0;

-- 3. Case-insensitive unique SKU indexes for active inventory items & product variants
DROP INDEX IF EXISTS uq_inventory_items_sku_active;
CREATE UNIQUE INDEX uq_inventory_items_sku_active
    ON inventory_items (tenant_id, UPPER(sku_code))
    WHERE deleted_at IS NULL;

DROP INDEX IF EXISTS uq_product_variants_sku_active;
CREATE UNIQUE INDEX uq_product_variants_sku_active
    ON product_variants (tenant_id, UPPER(sku_code))
    WHERE deleted_at IS NULL;

-- 4. CHECK constraints for modifier bounds, non-negative modifier price_delta, and clean URL slugs
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'chk_modifier_groups_bounds'
          AND conrelid = 'public.modifier_groups'::regclass
    ) THEN
        ALTER TABLE modifier_groups
            ADD CONSTRAINT chk_modifier_groups_bounds
            CHECK (max_select >= min_select AND (selection_mode <> 'SINGLE' OR max_select <= 1));
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'chk_products_slug_format'
          AND conrelid = 'public.products'::regclass
    ) THEN
        ALTER TABLE products
            ADD CONSTRAINT chk_products_slug_format
            CHECK (slug ~ '^[a-z0-9]+(-[a-z0-9]+)*$');
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'chk_product_modifiers_price_non_neg'
          AND conrelid = 'public.product_modifiers'::regclass
    ) THEN
        ALTER TABLE product_modifiers
            ADD CONSTRAINT chk_product_modifiers_price_non_neg
            CHECK (price_delta >= 0);
    END IF;
END $$;

-- 5. Tighten public RLS policies so draft/deleted products never expose variants or gallery rows
DROP POLICY IF EXISTS public_read_product_images ON product_images;
CREATE POLICY public_read_product_images ON product_images
    FOR SELECT TO craftelist_role_public
    USING (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND EXISTS (
            SELECT 1 FROM products p
            WHERE p.id = product_images.product_id
              AND p.tenant_id = product_images.tenant_id
              AND p.deleted_at IS NULL
              AND p.is_published_storefront = TRUE
        )
    );

DROP POLICY IF EXISTS public_product_variants_read ON product_variants;
CREATE POLICY public_product_variants_read ON product_variants
    FOR SELECT TO craftelist_role_public
    USING (
        deleted_at IS NULL
        AND is_active = TRUE
        AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND EXISTS (
            SELECT 1 FROM products p
            WHERE p.id = product_variants.product_id
              AND p.tenant_id = product_variants.tenant_id
              AND p.deleted_at IS NULL
              AND p.is_published_storefront = TRUE
        )
    );
