-- 0013_inventory_item_media.up.sql
-- Adds optional product/ingredient media asset link on inventory_items (raw materials, packaging, sub-recipes).
-- Finished goods fall back cleanly to linked products.image_asset_id when inventory_items.image_asset_id is NULL.

ALTER TABLE inventory_items
    ADD COLUMN IF NOT EXISTS image_asset_id UUID NULL REFERENCES public_media_assets(id) ON DELETE RESTRICT;

CREATE INDEX IF NOT EXISTS idx_inventory_items_image_asset_id
    ON inventory_items (image_asset_id)
    WHERE image_asset_id IS NOT NULL;
