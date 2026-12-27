-- 0028_product_images_and_media_versions.down.sql
-- Rollback for multi-image product gallery & public media asset versioning.

DROP TABLE IF EXISTS public_media_asset_versions;
DROP TABLE IF EXISTS product_images;
