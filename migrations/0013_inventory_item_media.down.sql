-- 0013_inventory_item_media.down.sql
-- Removes optional media asset link from inventory_items.

DROP INDEX IF EXISTS idx_inventory_items_image_asset_id;

ALTER TABLE inventory_items
    DROP COLUMN IF EXISTS image_asset_id;
