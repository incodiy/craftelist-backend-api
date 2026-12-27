-- 0027_enhance_public_media_assets.up.sql
-- Craftelist PostgreSQL 16 — Metadata, category, soft-delete (Trash Bin), and dedup index
-- for tenant public_media_assets (Cavadia Wave 2). Append-only migration (Invariant #5 & #6).
-- Note: craftelist_role_public retains its column-level SELECT grant from 0023 so
-- title, alt_text, category, and deleted_at remain private to authenticated tenant members.

ALTER TABLE public_media_assets
    ADD COLUMN IF NOT EXISTS title VARCHAR(200) NULL,
    ADD COLUMN IF NOT EXISTS alt_text TEXT NULL,
    ADD COLUMN IF NOT EXISTS category VARCHAR(80) NULL,
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD COLUMN IF NOT EXISTS deleted_at TIMESTAMPTZ NULL;

CREATE INDEX IF NOT EXISTS idx_public_media_assets_tenant_active
    ON public_media_assets (tenant_id, deleted_at, category, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_public_media_assets_tenant_sha256
    ON public_media_assets (tenant_id, sha256_hex)
    WHERE sha256_hex IS NOT NULL AND deleted_at IS NULL;
