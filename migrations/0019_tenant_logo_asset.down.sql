-- Migration 0019 (DOWN): Rollback tenants.logo_asset_id

REVOKE SELECT (logo_asset_id) ON TABLE tenants FROM craftelist_role_public;
DROP INDEX IF EXISTS idx_tenants_logo_asset_id;
ALTER TABLE tenants DROP COLUMN IF EXISTS logo_asset_id;
