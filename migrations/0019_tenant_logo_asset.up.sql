-- Migration 0019 (UP): Deterministic tenant logo asset link on tenants (PRD-F-01, PRD-F-11, PRD-F-19)
-- Allows /settings/profile to attach or explicitly clear TENANT_LOGO without relying on created_at guessing.

ALTER TABLE tenants
    ADD COLUMN IF NOT EXISTS logo_asset_id UUID NULL REFERENCES public_media_assets(id) ON DELETE RESTRICT;

CREATE INDEX IF NOT EXISTS idx_tenants_logo_asset_id
    ON tenants (logo_asset_id)
    WHERE logo_asset_id IS NOT NULL;

GRANT SELECT (logo_asset_id) ON TABLE tenants TO craftelist_role_public;
