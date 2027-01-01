-- Enh-28: CapEx & ROI Hardening, Dynamic Asset Categories, Lifecycle FSM & Append-Only Depreciation
-- UP -> DOWN -> UP safe.

DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'capex_status') THEN
    CREATE TYPE capex_status AS ENUM ('ACTIVE', 'UNDER_MAINTENANCE', 'DISPOSED');
  END IF;
END $$;

-- 1. Dynamic master entity for CapEx asset categories (INV-9)
CREATE TABLE IF NOT EXISTS capex_categories (
  id UUID PRIMARY KEY,
  tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
  code VARCHAR(40) NOT NULL,
  name VARCHAR(120) NOT NULL,
  default_useful_life_months INTEGER NULL CHECK (default_useful_life_months IS NULL OR (default_useful_life_months BETWEEN 1 AND 600)),
  default_salvage_pct NUMERIC(5,2) NOT NULL DEFAULT 0 CHECK (default_salvage_pct >= 0 AND default_salvage_pct <= 100),
  is_active BOOLEAN NOT NULL DEFAULT TRUE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  deleted_at TIMESTAMPTZ NULL
);

CREATE INDEX IF NOT EXISTS idx_capex_categories_tenant_id
  ON capex_categories (tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_capex_categories_tenant_code
  ON capex_categories (tenant_id, UPPER(code))
  WHERE deleted_at IS NULL;

ALTER TABLE capex_categories ENABLE ROW LEVEL SECURITY;
ALTER TABLE capex_categories FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation ON capex_categories;
CREATE POLICY tenant_isolation ON capex_categories
  FOR ALL TO craftelist_role_tenant
  USING (tenant_id = (NULLIF(current_setting('app.current_tenant_id', true), ''))::uuid)
  WITH CHECK (tenant_id = (NULLIF(current_setting('app.current_tenant_id', true), ''))::uuid);

REVOKE ALL ON TABLE capex_categories FROM PUBLIC, craftelist_role_public, craftelist_role_customer;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE capex_categories TO craftelist_role_tenant;

-- 2. Extend capex_assets with metadata, lifecycle FSM, proof link, idempotency & audit columns
ALTER TABLE capex_assets
  ADD COLUMN IF NOT EXISTS category_id UUID NULL REFERENCES capex_categories(id) ON DELETE RESTRICT,
  ADD COLUMN IF NOT EXISTS asset_code VARCHAR(64) NULL,
  ADD COLUMN IF NOT EXISTS serial_number VARCHAR(120) NULL,
  ADD COLUMN IF NOT EXISTS vendor_name VARCHAR(160) NULL,
  ADD COLUMN IF NOT EXISTS warranty_until DATE NULL,
  ADD COLUMN IF NOT EXISTS status capex_status NOT NULL DEFAULT 'ACTIVE',
  ADD COLUMN IF NOT EXISTS proof_asset_id UUID NULL REFERENCES private_assets(id) ON DELETE RESTRICT,
  ADD COLUMN IF NOT EXISTS cash_ledger_entry_id UUID NULL REFERENCES cash_ledger_entries(id) ON DELETE RESTRICT,
  ADD COLUMN IF NOT EXISTS created_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
  ADD COLUMN IF NOT EXISTS idempotency_key VARCHAR(128) NULL,
  ADD COLUMN IF NOT EXISTS payload_hash TEXT NULL,
  ADD COLUMN IF NOT EXISTS disposed_at TIMESTAMPTZ NULL,
  ADD COLUMN IF NOT EXISTS disposal_proceeds NUMERIC(18,4) NULL,
  ADD COLUMN IF NOT EXISTS disposal_reason TEXT NULL;

-- Repair any pre-existing rows where salvage_value > acquisition_cost before enforcing CHECK
UPDATE capex_assets
SET salvage_value = 0, updated_at = NOW()
WHERE salvage_value > acquisition_cost;

ALTER TABLE capex_assets
  DROP CONSTRAINT IF EXISTS chk_capex_assets_salvage_lte_cost;
ALTER TABLE capex_assets
  ADD CONSTRAINT chk_capex_assets_salvage_lte_cost CHECK (salvage_value <= acquisition_cost);

ALTER TABLE capex_assets
  DROP CONSTRAINT IF EXISTS chk_capex_assets_disposal_proceeds;
ALTER TABLE capex_assets
  ADD CONSTRAINT chk_capex_assets_disposal_proceeds CHECK (disposal_proceeds IS NULL OR disposal_proceeds >= 0);

CREATE UNIQUE INDEX IF NOT EXISTS uq_capex_assets_tenant_code
  ON capex_assets (tenant_id, UPPER(asset_code))
  WHERE deleted_at IS NULL AND asset_code IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uq_capex_assets_tenant_idem
  ON capex_assets (tenant_id, idempotency_key)
  WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_capex_assets_category_id
  ON capex_assets (category_id) WHERE category_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_capex_assets_proof_asset_id
  ON capex_assets (proof_asset_id) WHERE proof_asset_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_capex_assets_cash_ledger_entry_id
  ON capex_assets (cash_ledger_entry_id) WHERE cash_ledger_entry_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_capex_assets_created_by
  ON capex_assets (created_by_user_id) WHERE created_by_user_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_capex_assets_tenant_status
  ON capex_assets (tenant_id, status) WHERE deleted_at IS NULL;

-- Backfill cash_ledger_entry_id for any existing CAPEX_OUT linked rows
UPDATE capex_assets ca
SET cash_ledger_entry_id = c.id
FROM cash_ledger_entries c
WHERE c.tenant_id = ca.tenant_id
  AND c.ref_table = 'capex_assets'
  AND c.ref_id = ca.id
  AND c.entry_kind = 'CAPEX_OUT'::cash_entry_kind
  AND c.reversal_of_id IS NULL
  AND ca.cash_ledger_entry_id IS NULL;

-- 3. Enforce true append-only immutability on asset_depreciation_runs
CREATE OR REPLACE FUNCTION trg_fn_block_asset_dep_mutation()
RETURNS TRIGGER AS $$
BEGIN
  RAISE EXCEPTION 'asset_depreciation_runs is append-only (create a reversing journal entry instead)'
    USING ERRCODE = '42501';
END;
$$ LANGUAGE plpgsql;

DROP TRIGGER IF EXISTS trg_asset_dep_runs_append_only ON asset_depreciation_runs;
CREATE TRIGGER trg_asset_dep_runs_append_only
  BEFORE UPDATE OR DELETE ON asset_depreciation_runs
  FOR EACH ROW
  EXECUTE FUNCTION trg_fn_block_asset_dep_mutation();

REVOKE UPDATE, DELETE ON TABLE asset_depreciation_runs FROM craftelist_role_tenant;
GRANT SELECT, INSERT ON TABLE asset_depreciation_runs TO craftelist_role_tenant;
