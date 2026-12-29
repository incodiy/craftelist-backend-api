-- 0043_product_plan_image_asset.down.sql
-- Reverts Enh-14.1 product plan image asset column cleanly.

DROP INDEX IF EXISTS idx_product_plans_image_asset_id;

ALTER TABLE product_plans
    DROP CONSTRAINT IF EXISTS fk_product_plans_image_asset;

ALTER TABLE product_plans
    DROP COLUMN IF EXISTS image_asset_id;
