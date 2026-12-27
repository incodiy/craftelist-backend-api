-- 0027_enhance_public_media_assets.down.sql
-- Rollback for Cavadia Wave 2 public_media_assets metadata & soft-delete columns.

DROP INDEX IF EXISTS idx_public_media_assets_tenant_sha256;
DROP INDEX IF EXISTS idx_public_media_assets_tenant_active;

ALTER TABLE public_media_assets
    DROP COLUMN IF EXISTS deleted_at,
    DROP COLUMN IF EXISTS updated_at,
    DROP COLUMN IF EXISTS category,
    DROP COLUMN IF EXISTS alt_text,
    DROP COLUMN IF EXISTS title;
