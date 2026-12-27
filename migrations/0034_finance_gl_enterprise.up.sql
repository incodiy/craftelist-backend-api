-- 0034_finance_gl_enterprise.up.sql
-- Craftelist PostgreSQL 16 — Wave D: Enterprise Finance GL, Cutover, B2B AR, Depreciation & Gateway Clearing
-- SSOT: ADR-025, PRD-F-28, ERD.md Domain 10. PRIBADI strictly forbidden from business GL!

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'depreciation_method') THEN
        CREATE TYPE depreciation_method AS ENUM ('STRAIGHT_LINE');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'account_type') THEN
        CREATE TYPE account_type AS ENUM ('ASSET', 'LIABILITY', 'EQUITY', 'REVENUE', 'EXPENSE');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'normal_balance') THEN
        CREATE TYPE normal_balance AS ENUM ('DEBIT', 'CREDIT');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'fiscal_period_status') THEN
        CREATE TYPE fiscal_period_status AS ENUM ('OPEN', 'CLOSED');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'gl_cutover_status') THEN
        CREATE TYPE gl_cutover_status AS ENUM ('PENDING_CUTOVER', 'ACTIVE');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'journal_status') THEN
        CREATE TYPE journal_status AS ENUM ('DRAFT', 'POSTED', 'REVERSED');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'receivable_status') THEN
        CREATE TYPE receivable_status AS ENUM ('OPEN', 'PARTIAL', 'PAID', 'OVERDUE', 'WRITTEN_OFF');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'recurring_cadence') THEN
        CREATE TYPE recurring_cadence AS ENUM ('MONTHLY', 'QUARTERLY', 'YEARLY');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'settlement_item_kind') THEN
        CREATE TYPE settlement_item_kind AS ENUM ('PAYMENT', 'REFUND', 'CHARGEBACK', 'FEE_ADJUSTMENT');
    END IF;
END $$;

-- Extend tenant_customers for B2B AR (do NOT grant new columns to public/customer roles)
ALTER TABLE tenant_customers
    ADD COLUMN IF NOT EXISTS is_b2b BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS tax_id_npwp_encrypted BYTEA NULL,
    ADD COLUMN IF NOT EXISTS tax_id_npwp_hint VARCHAR(24) NULL,
    ADD COLUMN IF NOT EXISTS credit_limit NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (credit_limit >= 0),
    ADD COLUMN IF NOT EXISTS payment_term_days INT NOT NULL DEFAULT 0 CHECK (payment_term_days >= 0),
    ADD COLUMN IF NOT EXISTS billing_address TEXT NULL;

-- Extend capex_assets for straight-line depreciation
ALTER TABLE capex_assets
    ADD COLUMN IF NOT EXISTS useful_life_months INT NULL CHECK (useful_life_months IS NULL OR useful_life_months > 0),
    ADD COLUMN IF NOT EXISTS salvage_value NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (salvage_value >= 0),
    ADD COLUMN IF NOT EXISTS depreciation_method depreciation_method NOT NULL DEFAULT 'STRAIGHT_LINE',
    ADD COLUMN IF NOT EXISTS depreciation_start_date DATE NULL;

-- 1. chart_of_accounts
CREATE TABLE IF NOT EXISTS chart_of_accounts (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    code VARCHAR(32) NOT NULL,
    name VARCHAR(160) NOT NULL,
    account_type account_type NOT NULL,
    parent_id UUID NULL REFERENCES chart_of_accounts(id) ON DELETE RESTRICT,
    normal_balance normal_balance NOT NULL,
    is_system_account BOOLEAN NOT NULL DEFAULT FALSE,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL,
    UNIQUE (tenant_id, code)
);
CREATE INDEX IF NOT EXISTS idx_coa_tenant_id ON chart_of_accounts (tenant_id);
CREATE INDEX IF NOT EXISTS idx_coa_parent_id ON chart_of_accounts (parent_id) WHERE parent_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_coa_updated_at ON chart_of_accounts;
CREATE TRIGGER trg_coa_updated_at BEFORE UPDATE ON chart_of_accounts FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 2. account_mapping_rules (16 canonical events, zero hardcoded codes in posting engine)
CREATE TABLE IF NOT EXISTS account_mapping_rules (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    event_type VARCHAR(60) NOT NULL,
    outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    debit_account_id UUID NOT NULL REFERENCES chart_of_accounts(id) ON DELETE RESTRICT,
    credit_account_id UUID NOT NULL REFERENCES chart_of_accounts(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_amr_tenant_id ON account_mapping_rules (tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_amr_tenant_event_outlet
    ON account_mapping_rules (tenant_id, event_type, outlet_id) NULLS NOT DISTINCT;
DROP TRIGGER IF EXISTS trg_amr_updated_at ON account_mapping_rules;
CREATE TRIGGER trg_amr_updated_at BEFORE UPDATE ON account_mapping_rules FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 3. fiscal_periods (locks CLOSED periods & tracks gl_cutover_status PENDING_CUTOVER -> ACTIVE)
CREATE TABLE IF NOT EXISTS fiscal_periods (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    period_year INT NOT NULL CHECK (period_year >= 2020 AND period_year <= 2100),
    period_month INT NOT NULL CHECK (period_month >= 1 AND period_month <= 12),
    status fiscal_period_status NOT NULL DEFAULT 'OPEN',
    gl_cutover_status gl_cutover_status NOT NULL DEFAULT 'PENDING_CUTOVER',
    gl_cutover_date DATE NULL,
    closed_at TIMESTAMPTZ NULL,
    closed_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, period_year, period_month)
);
CREATE INDEX IF NOT EXISTS idx_fiscal_periods_tenant_id ON fiscal_periods (tenant_id);
DROP TRIGGER IF EXISTS trg_fiscal_periods_updated_at ON fiscal_periods;
CREATE TRIGGER trg_fiscal_periods_updated_at BEFORE UPDATE ON fiscal_periods FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 4. journal_entries (PRIBADI strictly forbidden at DB level!)
CREATE TABLE IF NOT EXISTS journal_entries (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    entry_no VARCHAR(60) NOT NULL,
    entry_date DATE NOT NULL,
    entry_source VARCHAR(60) NOT NULL CHECK (UPPER(entry_source) <> 'PRIBADI'),
    source_ref_id UUID NULL,
    status journal_status NOT NULL DEFAULT 'DRAFT',
    reversal_of_entry_id UUID NULL REFERENCES journal_entries(id) ON DELETE RESTRICT,
    description TEXT NOT NULL,
    idempotency_key VARCHAR(120) NOT NULL,
    posted_at TIMESTAMPTZ NULL,
    created_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_journal_entries_tenant_date ON journal_entries (tenant_id, entry_date);
CREATE INDEX IF NOT EXISTS idx_journal_entries_source_ref ON journal_entries (tenant_id, source_ref_id) WHERE source_ref_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_journal_entries_updated_at ON journal_entries;
CREATE TRIGGER trg_journal_entries_updated_at BEFORE UPDATE ON journal_entries FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 5. journal_lines
CREATE TABLE IF NOT EXISTS journal_lines (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    journal_entry_id UUID NOT NULL REFERENCES journal_entries(id) ON DELETE RESTRICT,
    account_id UUID NOT NULL REFERENCES chart_of_accounts(id) ON DELETE RESTRICT,
    outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    debit NUMERIC(18,4) NOT NULL DEFAULT 0,
    credit NUMERIC(18,4) NOT NULL DEFAULT 0,
    memo TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (debit >= 0 AND credit >= 0 AND NOT (debit > 0 AND credit > 0))
);
CREATE INDEX IF NOT EXISTS idx_journal_lines_tenant_id ON journal_lines (tenant_id);
CREATE INDEX IF NOT EXISTS idx_journal_lines_entry_id ON journal_lines (journal_entry_id);
CREATE INDEX IF NOT EXISTS idx_journal_lines_account_id ON journal_lines (account_id);
CREATE INDEX IF NOT EXISTS idx_journal_lines_outlet_id ON journal_lines (outlet_id) WHERE outlet_id IS NOT NULL;

-- Deferred balance constraint trigger (validates SUM(debit) == SUM(credit) whenever status = 'POSTED')
CREATE OR REPLACE FUNCTION check_journal_entry_balanced()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_entry_id UUID;
    v_status journal_status;
    v_dr NUMERIC(18,4);
    v_cr NUMERIC(18,4);
    v_cnt INT;
BEGIN
    IF TG_TABLE_NAME = 'journal_entries' THEN
        v_entry_id := NEW.id;
    ELSIF TG_OP = 'DELETE' THEN
        v_entry_id := OLD.journal_entry_id;
    ELSE
        v_entry_id := NEW.journal_entry_id;
    END IF;

    SELECT status INTO v_status FROM journal_entries WHERE id = v_entry_id;
    IF v_status = 'POSTED' THEN
        SELECT COUNT(*), COALESCE(SUM(debit), 0), COALESCE(SUM(credit), 0)
        INTO v_cnt, v_dr, v_cr
        FROM journal_lines
        WHERE journal_entry_id = v_entry_id;

        IF v_cnt < 2 OR v_dr <= 0 OR v_dr <> v_cr THEN
            RAISE EXCEPTION 'Jurnal POSTED (%) tidak seimbang: lines=%, debit=%, credit=%',
                v_entry_id, v_cnt, v_dr, v_cr
                USING ERRCODE = '23514';
        END IF;
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS trg_journal_lines_balanced ON journal_lines;
CREATE CONSTRAINT TRIGGER trg_journal_lines_balanced
    AFTER INSERT OR UPDATE OR DELETE ON journal_lines
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_journal_entry_balanced();

DROP TRIGGER IF EXISTS trg_journal_entries_balanced ON journal_entries;
CREATE CONSTRAINT TRIGGER trg_journal_entries_balanced
    AFTER INSERT OR UPDATE OF status ON journal_entries
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_journal_entry_balanced();

-- 6. year_end_closing_runs (append-only)
CREATE TABLE IF NOT EXISTS year_end_closing_runs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    fiscal_year INT NOT NULL CHECK (fiscal_year >= 2020 AND fiscal_year <= 2100),
    journal_entry_id UUID NOT NULL REFERENCES journal_entries(id) ON DELETE RESTRICT,
    net_income NUMERIC(18,4) NOT NULL,
    closed_by_user_id UUID NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, fiscal_year)
);
CREATE INDEX IF NOT EXISTS idx_year_end_closing_tenant_id ON year_end_closing_runs (tenant_id);

-- 7. asset_depreciation_runs (append-only)
CREATE TABLE IF NOT EXISTS asset_depreciation_runs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    capex_asset_id UUID NOT NULL REFERENCES capex_assets(id) ON DELETE RESTRICT,
    period_year INT NOT NULL,
    period_month INT NOT NULL CHECK (period_month >= 1 AND period_month <= 12),
    amount NUMERIC(18,4) NOT NULL CHECK (amount > 0),
    journal_entry_id UUID NULL REFERENCES journal_entries(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, capex_asset_id, period_year, period_month)
);
CREATE INDEX IF NOT EXISTS idx_asset_dep_tenant_id ON asset_depreciation_runs (tenant_id);
CREATE INDEX IF NOT EXISTS idx_asset_dep_asset_id ON asset_depreciation_runs (capex_asset_id);

-- 8. customer_receivables (B2B AR)
CREATE TABLE IF NOT EXISTS customer_receivables (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    customer_id UUID NOT NULL REFERENCES tenant_customers(id) ON DELETE RESTRICT,
    order_id UUID NULL REFERENCES orders(id) ON DELETE RESTRICT,
    invoice_no VARCHAR(60) NOT NULL,
    due_date DATE NOT NULL,
    total_amount NUMERIC(18,4) NOT NULL CHECK (total_amount > 0),
    paid_amount NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (paid_amount >= 0),
    status receivable_status NOT NULL DEFAULT 'OPEN',
    notes TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (paid_amount <= total_amount),
    UNIQUE (tenant_id, invoice_no)
);
CREATE INDEX IF NOT EXISTS idx_cust_rec_tenant_id ON customer_receivables (tenant_id);
CREATE INDEX IF NOT EXISTS idx_cust_rec_customer_id ON customer_receivables (customer_id);
DROP TRIGGER IF EXISTS trg_cust_rec_updated_at ON customer_receivables;
CREATE TRIGGER trg_cust_rec_updated_at BEFORE UPDATE ON customer_receivables FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 9. recurring_expenses
CREATE TABLE IF NOT EXISTS recurring_expenses (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    expense_category_id UUID NOT NULL REFERENCES expense_categories(id) ON DELETE RESTRICT,
    name VARCHAR(160) NOT NULL,
    amount NUMERIC(18,4) NOT NULL CHECK (amount > 0),
    cadence recurring_cadence NOT NULL DEFAULT 'MONTHLY',
    next_run_date DATE NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS idx_recurring_exp_tenant_id ON recurring_expenses (tenant_id);
CREATE INDEX IF NOT EXISTS idx_recurring_exp_outlet_id ON recurring_expenses (outlet_id) WHERE outlet_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_recurring_exp_updated_at ON recurring_expenses;
CREATE TRIGGER trg_recurring_exp_updated_at BEFORE UPDATE ON recurring_expenses FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 10. gateway_settlements (append-only clearing T+0 vs T+1/T+2)
CREATE TABLE IF NOT EXISTS gateway_settlements (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    provider payment_gateway_provider NOT NULL,
    payout_date DATE NOT NULL,
    bank_reference VARCHAR(120) NOT NULL,
    gross_amount NUMERIC(18,4) NOT NULL,
    total_mdr_fee NUMERIC(18,4) NOT NULL DEFAULT 0,
    total_ppn_fee NUMERIC(18,4) NOT NULL DEFAULT 0,
    variance_amount NUMERIC(18,4) NOT NULL DEFAULT 0,
    net_received NUMERIC(18,4) NOT NULL,
    journal_entry_id UUID NULL REFERENCES journal_entries(id) ON DELETE RESTRICT,
    idempotency_key VARCHAR(120) NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_gw_settle_tenant_id ON gateway_settlements (tenant_id);

-- 11. gateway_settlement_items (signed gross_amount supports negative refunds/chargebacks)
CREATE TABLE IF NOT EXISTS gateway_settlement_items (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    settlement_id UUID NOT NULL REFERENCES gateway_settlements(id) ON DELETE RESTRICT,
    order_payment_id UUID NULL REFERENCES order_payments(id) ON DELETE RESTRICT,
    item_kind settlement_item_kind NOT NULL,
    gross_amount NUMERIC(18,4) NOT NULL,
    fee_amount NUMERIC(18,4) NOT NULL DEFAULT 0,
    ppn_fee_amount NUMERIC(18,4) NOT NULL DEFAULT 0,
    memo TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_gw_settle_items_tenant_id ON gateway_settlement_items (tenant_id);
CREATE INDEX IF NOT EXISTS idx_gw_settle_items_settlement_id ON gateway_settlement_items (settlement_id);

-- RLS & Least-Privilege Grants (SUPERADMIN strictly has ZERO access to tenant GL/financial tables)
REVOKE ALL ON chart_of_accounts, account_mapping_rules, fiscal_periods, year_end_closing_runs,
    journal_entries, journal_lines, asset_depreciation_runs, customer_receivables,
    recurring_expenses, gateway_settlements, gateway_settlement_items
    FROM PUBLIC, craftelist_app_router, craftelist_role_superadmin;

DO $$
DECLARE
    t TEXT;
    tbls TEXT[] := ARRAY[
        'chart_of_accounts',
        'account_mapping_rules',
        'fiscal_periods',
        'year_end_closing_runs',
        'journal_entries',
        'journal_lines',
        'asset_depreciation_runs',
        'customer_receivables',
        'recurring_expenses',
        'gateway_settlements',
        'gateway_settlement_items'
    ];
BEGIN
    FOREACH t IN ARRAY tbls LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('DROP POLICY IF EXISTS tenant_isolation ON %I', t);
        EXECUTE format(
            'CREATE POLICY tenant_isolation ON %I FOR ALL TO craftelist_role_tenant '
            'USING (tenant_id = NULLIF(current_setting(''app.current_tenant_id'', true), '''')::uuid) '
            'WITH CHECK (tenant_id = NULLIF(current_setting(''app.current_tenant_id'', true), '''')::uuid)',
            t
        );
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE %I TO craftelist_role_tenant', t);
    END LOOP;
END $$;
