-- Rollback Enh-28: restore pre-0055 capex_assets and asset_depreciation_runs grants.

DROP TRIGGER IF EXISTS trg_asset_dep_runs_append_only ON asset_depreciation_runs;
DROP FUNCTION IF EXISTS trg_fn_block_asset_dep_mutation();
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE asset_depreciation_runs TO craftelist_role_tenant;

DROP INDEX IF EXISTS idx_capex_assets_tenant_status;
DROP INDEX IF EXISTS idx_capex_assets_created_by;
DROP INDEX IF EXISTS idx_capex_assets_cash_ledger_entry_id;
DROP INDEX IF EXISTS idx_capex_assets_proof_asset_id;
DROP INDEX IF EXISTS idx_capex_assets_category_id;
DROP INDEX IF EXISTS uq_capex_assets_tenant_idem;
DROP INDEX IF EXISTS uq_capex_assets_tenant_code;

ALTER TABLE capex_assets
  DROP CONSTRAINT IF EXISTS chk_capex_assets_disposal_proceeds,
  DROP CONSTRAINT IF EXISTS chk_capex_assets_salvage_lte_cost,
  DROP COLUMN IF EXISTS disposal_reason,
  DROP COLUMN IF EXISTS disposal_proceeds,
  DROP COLUMN IF EXISTS disposed_at,
  DROP COLUMN IF EXISTS payload_hash,
  DROP COLUMN IF EXISTS idempotency_key,
  DROP COLUMN IF EXISTS created_by_user_id,
  DROP COLUMN IF EXISTS cash_ledger_entry_id,
  DROP COLUMN IF EXISTS proof_asset_id,
  DROP COLUMN IF EXISTS status,
  DROP COLUMN IF EXISTS warranty_until,
  DROP COLUMN IF EXISTS vendor_name,
  DROP COLUMN IF EXISTS serial_number,
  DROP COLUMN IF EXISTS asset_code,
  DROP COLUMN IF EXISTS category_id;

DROP TABLE IF EXISTS capex_categories;
DROP TYPE IF EXISTS capex_status;
