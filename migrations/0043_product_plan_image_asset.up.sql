-- 0043_product_plan_image_asset.up.sql
-- Craftelist PostgreSQL 16 — Product Plan Draft Photo Asset Link (Enh-14.1)
-- SSOT: PRD-F-04, PRD-F-05, ERD.md §7. Inherits FORCE RLS and strict public/non-tenant denial on product_plans.

ALTER TABLE product_plans
    ADD COLUMN IF NOT EXISTS image_asset_id UUID NULL;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'fk_product_plans_image_asset'
    ) THEN
        ALTER TABLE product_plans
            ADD CONSTRAINT fk_product_plans_image_asset
            FOREIGN KEY (tenant_id, image_asset_id) REFERENCES public_media_assets(tenant_id, id) ON DELETE RESTRICT;
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_product_plans_image_asset_id
    ON product_plans (image_asset_id) WHERE image_asset_id IS NOT NULL;
