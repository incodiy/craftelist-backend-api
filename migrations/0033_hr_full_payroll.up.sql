-- 0033_hr_full_payroll.up.sql
-- Craftelist PostgreSQL 16 — Wave C: HR FULL, Leaves, Overtime, Cash Advances & PP 58/2023 Payroll (ADR-024, PRD-F-30)
-- IMPORTANT: ALTER TYPE ... ADD VALUE runs outside explicit transactions and is NOT referenced in DML here.

ALTER TYPE private_asset_kind ADD VALUE IF NOT EXISTS 'LEAVE_ATTACHMENT';
ALTER TYPE private_asset_kind ADD VALUE IF NOT EXISTS 'PAYSLIP_PDF';
ALTER TYPE cash_entry_kind ADD VALUE IF NOT EXISTS 'EMPLOYEE_CASH_ADVANCE';
ALTER TYPE cash_entry_kind ADD VALUE IF NOT EXISTS 'PAYROLL_EXPENSE';

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'leave_request_status') THEN
        CREATE TYPE leave_request_status AS ENUM ('PENDING', 'APPROVED', 'REJECTED', 'CANCELLED');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'overtime_request_status') THEN
        CREATE TYPE overtime_request_status AS ENUM ('PENDING', 'APPROVED', 'REJECTED');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'cash_advance_status') THEN
        CREATE TYPE cash_advance_status AS ENUM ('PENDING', 'DISBURSED', 'REPAID', 'CANCELLED');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'payroll_component_type') THEN
        CREATE TYPE payroll_component_type AS ENUM ('EARNING', 'DEDUCTION', 'COMPANY_CONTRIBUTION');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'ter_category') THEN
        CREATE TYPE ter_category AS ENUM ('A', 'B', 'C');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'payroll_run_kind') THEN
        CREATE TYPE payroll_run_kind AS ENUM ('REGULAR', 'ADJUSTMENT');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'payroll_run_status') THEN
        CREATE TYPE payroll_run_status AS ENUM ('DRAFT', 'APPROVED', 'PAID');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'payroll_posting_mode') THEN
        CREATE TYPE payroll_posting_mode AS ENUM ('NONE', 'CASH_LEDGER', 'DOUBLE_ENTRY_GL');
    END IF;
END $$;

-- 1. leave_types
CREATE TABLE IF NOT EXISTS leave_types (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    code VARCHAR(40) NOT NULL,
    name VARCHAR(120) NOT NULL,
    is_paid BOOLEAN NOT NULL DEFAULT TRUE,
    annual_quota_days INT NOT NULL DEFAULT 0 CHECK (annual_quota_days >= 0),
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS idx_leave_types_tenant_id ON leave_types (tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_leave_types_tenant_code_active
    ON leave_types (tenant_id, code) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_leave_types_updated_at ON leave_types;
CREATE TRIGGER trg_leave_types_updated_at
    BEFORE UPDATE ON leave_types FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 2. leave_requests
CREATE TABLE IF NOT EXISTS leave_requests (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE RESTRICT,
    leave_type_id UUID NOT NULL REFERENCES leave_types(id) ON DELETE RESTRICT,
    start_date DATE NOT NULL,
    end_date DATE NOT NULL,
    total_days NUMERIC(6,2) NOT NULL CHECK (total_days > 0),
    status leave_request_status NOT NULL DEFAULT 'PENDING',
    reason TEXT NULL,
    approved_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    approved_at TIMESTAMPTZ NULL,
    attachment_asset_id UUID NULL REFERENCES private_assets(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (end_date >= start_date)
);
CREATE INDEX IF NOT EXISTS idx_leave_requests_tenant_id ON leave_requests (tenant_id);
CREATE INDEX IF NOT EXISTS idx_leave_requests_employee_id ON leave_requests (employee_id);
CREATE INDEX IF NOT EXISTS idx_leave_requests_leave_type_id ON leave_requests (leave_type_id);
CREATE INDEX IF NOT EXISTS idx_leave_requests_approved_by ON leave_requests (approved_by_user_id) WHERE approved_by_user_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_leave_requests_attachment ON leave_requests (attachment_asset_id) WHERE attachment_asset_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_leave_requests_updated_at ON leave_requests;
CREATE TRIGGER trg_leave_requests_updated_at
    BEFORE UPDATE ON leave_requests FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 3. overtime_requests
CREATE TABLE IF NOT EXISTS overtime_requests (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE RESTRICT,
    work_date DATE NOT NULL,
    hours NUMERIC(6,2) NOT NULL CHECK (hours > 0),
    multiplier NUMERIC(6,2) NOT NULL DEFAULT 1.50 CHECK (multiplier >= 1),
    status overtime_request_status NOT NULL DEFAULT 'PENDING',
    notes TEXT NULL,
    approved_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    approved_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_overtime_requests_tenant_id ON overtime_requests (tenant_id);
CREATE INDEX IF NOT EXISTS idx_overtime_requests_employee_id ON overtime_requests (employee_id);
CREATE INDEX IF NOT EXISTS idx_overtime_requests_work_date ON overtime_requests (tenant_id, work_date);
DROP TRIGGER IF EXISTS trg_overtime_requests_updated_at ON overtime_requests;
CREATE TRIGGER trg_overtime_requests_updated_at
    BEFORE UPDATE ON overtime_requests FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 4. employee_cash_advances (Kasbon: disbursement = Piutang Karyawan, NOT salary expense!)
CREATE TABLE IF NOT EXISTS employee_cash_advances (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE RESTRICT,
    outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    amount NUMERIC(18,4) NOT NULL CHECK (amount > 0),
    remaining_balance NUMERIC(18,4) NOT NULL CHECK (remaining_balance >= 0),
    installment_amount NUMERIC(18,4) NOT NULL CHECK (installment_amount > 0),
    disbursed_at DATE NULL,
    status cash_advance_status NOT NULL DEFAULT 'PENDING',
    notes TEXT NULL,
    idempotency_key VARCHAR(120) NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (remaining_balance <= amount),
    UNIQUE (tenant_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_cash_advances_tenant_id ON employee_cash_advances (tenant_id);
CREATE INDEX IF NOT EXISTS idx_cash_advances_employee_id ON employee_cash_advances (employee_id);
CREATE INDEX IF NOT EXISTS idx_cash_advances_outlet_id ON employee_cash_advances (outlet_id) WHERE outlet_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_cash_advances_updated_at ON employee_cash_advances;
CREATE TRIGGER trg_cash_advances_updated_at
    BEFORE UPDATE ON employee_cash_advances FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 5. payroll_components (dynamic BPJS rates, wage caps & effective dates — zero hardcoded rates)
CREATE TABLE IF NOT EXISTS payroll_components (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    code VARCHAR(40) NOT NULL,
    name VARCHAR(120) NOT NULL,
    component_type payroll_component_type NOT NULL,
    is_taxable BOOLEAN NOT NULL DEFAULT TRUE,
    is_jht_or_jp_deduction BOOLEAN NOT NULL DEFAULT FALSE,
    rate_percent NUMERIC(7,4) NULL CHECK (rate_percent IS NULL OR rate_percent >= 0),
    fixed_amount NUMERIC(18,4) NULL CHECK (fixed_amount IS NULL OR fixed_amount >= 0),
    wage_cap_amount NUMERIC(18,4) NULL CHECK (wage_cap_amount IS NULL OR wage_cap_amount >= 0),
    basis_components JSONB NOT NULL DEFAULT '[]'::jsonb,
    effective_from DATE NOT NULL,
    effective_to DATE NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL,
    CHECK (effective_to IS NULL OR effective_to >= effective_from)
);
CREATE INDEX IF NOT EXISTS idx_payroll_components_tenant_id ON payroll_components (tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_payroll_components_tenant_code_eff
    ON payroll_components (tenant_id, code, effective_from) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_payroll_components_updated_at ON payroll_components;
CREATE TRIGGER trg_payroll_components_updated_at
    BEFORE UPDATE ON payroll_components FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 6. tax_ter_brackets (tenant_id NULL = official national PP 58/2023 reference table)
CREATE TABLE IF NOT EXISTS tax_ter_brackets (
    id UUID PRIMARY KEY,
    tenant_id UUID NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    ter_category ter_category NOT NULL,
    gross_min NUMERIC(18,4) NOT NULL CHECK (gross_min >= 0),
    gross_max NUMERIC(18,4) NULL CHECK (gross_max IS NULL OR gross_max >= gross_min),
    rate_percent NUMERIC(7,4) NOT NULL CHECK (rate_percent >= 0),
    effective_from DATE NOT NULL,
    effective_to DATE NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK (effective_to IS NULL OR effective_to >= effective_from)
);
CREATE INDEX IF NOT EXISTS idx_tax_ter_brackets_lookup
    ON tax_ter_brackets (ter_category, gross_min, effective_from);
CREATE INDEX IF NOT EXISTS idx_tax_ter_brackets_tenant_id
    ON tax_ter_brackets (tenant_id) WHERE tenant_id IS NOT NULL;

-- Seed official PP 58/2023 Lampiran TER A, B, C brackets (0%..10%, idempotent)
INSERT INTO tax_ter_brackets (id, tenant_id, ter_category, gross_min, gross_max, rate_percent, effective_from)
VALUES
    -- Category A (TK/0, TK/1, K/0)
    ('01950000-0000-7000-a001-000000000001', NULL, 'A', 0, 5400000, 0.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000002', NULL, 'A', 5400000, 5650000, 0.2500, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000003', NULL, 'A', 5650000, 5950000, 0.5000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000004', NULL, 'A', 5950000, 6300000, 0.7500, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000005', NULL, 'A', 6300000, 6750000, 1.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000006', NULL, 'A', 6750000, 7500000, 1.2500, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000007', NULL, 'A', 7500000, 8550000, 1.5000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000008', NULL, 'A', 8550000, 9650000, 1.7500, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000009', NULL, 'A', 9650000, 10050000, 2.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000010', NULL, 'A', 10050000, 10350000, 2.2500, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000011', NULL, 'A', 10350000, 10700000, 2.5000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000012', NULL, 'A', 10700000, 11050000, 3.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000013', NULL, 'A', 11050000, 11600000, 3.5000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000014', NULL, 'A', 11600000, 12500000, 4.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000015', NULL, 'A', 12500000, 13750000, 5.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000016', NULL, 'A', 13750000, 15100000, 6.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000017', NULL, 'A', 15100000, 16950000, 7.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000018', NULL, 'A', 16950000, 19750000, 8.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000019', NULL, 'A', 19750000, 24150000, 9.0000, '2024-01-01'),
    ('01950000-0000-7000-a001-000000000020', NULL, 'A', 24150000, 26450000, 10.0000, '2024-01-01'),
    -- Category B (TK/2, TK/3, K/1, K/2)
    ('01950000-0000-7000-b001-000000000001', NULL, 'B', 0, 6200000, 0.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000002', NULL, 'B', 6200000, 6500000, 0.2500, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000003', NULL, 'B', 6500000, 6850000, 0.5000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000004', NULL, 'B', 6850000, 7300000, 0.7500, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000005', NULL, 'B', 7300000, 9200000, 1.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000006', NULL, 'B', 9200000, 10750000, 1.2500, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000007', NULL, 'B', 10750000, 11250000, 1.5000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000008', NULL, 'B', 11250000, 11600000, 1.7500, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000009', NULL, 'B', 11600000, 12600000, 2.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000010', NULL, 'B', 12600000, 13600000, 2.2500, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000011', NULL, 'B', 13600000, 14950000, 2.5000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000012', NULL, 'B', 14950000, 16400000, 3.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000013', NULL, 'B', 16400000, 18450000, 3.5000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000014', NULL, 'B', 18450000, 21850000, 4.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000015', NULL, 'B', 21850000, 26000000, 5.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000016', NULL, 'B', 26000000, 27700000, 6.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000017', NULL, 'B', 27700000, 30400000, 7.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000018', NULL, 'B', 30400000, 33900000, 8.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000019', NULL, 'B', 33900000, 37900000, 9.0000, '2024-01-01'),
    ('01950000-0000-7000-b001-000000000020', NULL, 'B', 37900000, 40900000, 10.0000, '2024-01-01'),
    -- Category C (K/3)
    ('01950000-0000-7000-c001-000000000001', NULL, 'C', 0, 6600000, 0.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000002', NULL, 'C', 6600000, 6950000, 0.2500, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000003', NULL, 'C', 6950000, 7350000, 0.5000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000004', NULL, 'C', 7350000, 7800000, 0.7500, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000005', NULL, 'C', 7800000, 8850000, 1.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000006', NULL, 'C', 8850000, 9800000, 1.2500, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000007', NULL, 'C', 9800000, 10950000, 1.5000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000008', NULL, 'C', 10950000, 11200000, 1.7500, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000009', NULL, 'C', 11200000, 12050000, 2.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000010', NULL, 'C', 12050000, 12950000, 2.2500, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000011', NULL, 'C', 12950000, 14150000, 2.5000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000012', NULL, 'C', 14150000, 15550000, 3.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000013', NULL, 'C', 15550000, 17050000, 3.5000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000014', NULL, 'C', 17050000, 19500000, 4.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000015', NULL, 'C', 19500000, 22700000, 5.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000016', NULL, 'C', 22700000, 26600000, 6.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000017', NULL, 'C', 26600000, 29800000, 7.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000018', NULL, 'C', 29800000, 33200000, 8.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000019', NULL, 'C', 33200000, 37200000, 9.0000, '2024-01-01'),
    ('01950000-0000-7000-c001-000000000020', NULL, 'C', 37200000, 40200000, 10.0000, '2024-01-01')
ON CONFLICT DO NOTHING;

-- 7. payroll_runs (append-only once PAID; posting_mode_snapshot frozen at APPROVED)
CREATE TABLE IF NOT EXISTS payroll_runs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    period_year INT NOT NULL CHECK (period_year >= 2020 AND period_year <= 2100),
    period_month INT NOT NULL CHECK (period_month >= 1 AND period_month <= 12),
    run_kind payroll_run_kind NOT NULL DEFAULT 'REGULAR',
    adjustment_of_run_id UUID NULL REFERENCES payroll_runs(id) ON DELETE RESTRICT,
    status payroll_run_status NOT NULL DEFAULT 'DRAFT',
    posting_mode_snapshot payroll_posting_mode NOT NULL DEFAULT 'NONE',
    total_gross NUMERIC(18,4) NOT NULL DEFAULT 0,
    total_deductions NUMERIC(18,4) NOT NULL DEFAULT 0,
    total_company_contributions NUMERIC(18,4) NOT NULL DEFAULT 0,
    total_net_pay NUMERIC(18,4) NOT NULL DEFAULT 0,
    notes TEXT NULL,
    approved_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    approved_at TIMESTAMPTZ NULL,
    paid_at TIMESTAMPTZ NULL,
    idempotency_key VARCHAR(120) NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_payroll_runs_tenant_id ON payroll_runs (tenant_id);
CREATE INDEX IF NOT EXISTS idx_payroll_runs_period ON payroll_runs (tenant_id, period_year, period_month);
CREATE INDEX IF NOT EXISTS idx_payroll_runs_adj_of ON payroll_runs (adjustment_of_run_id) WHERE adjustment_of_run_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_payroll_runs_updated_at ON payroll_runs;
CREATE TRIGGER trg_payroll_runs_updated_at
    BEFORE UPDATE ON payroll_runs FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 8. payroll_items
CREATE TABLE IF NOT EXISTS payroll_items (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    payroll_run_id UUID NOT NULL REFERENCES payroll_runs(id) ON DELETE RESTRICT,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE RESTRICT,
    cost_center_outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    base_salary_snapshot NUMERIC(18,4) NOT NULL DEFAULT 0,
    overtime_pay NUMERIC(18,4) NOT NULL DEFAULT 0,
    other_earnings NUMERIC(18,4) NOT NULL DEFAULT 0,
    gross_pay NUMERIC(18,4) NOT NULL DEFAULT 0,
    bpjs_company NUMERIC(18,4) NOT NULL DEFAULT 0,
    bpjs_employee NUMERIC(18,4) NOT NULL DEFAULT 0,
    pph21_ter NUMERIC(18,4) NOT NULL DEFAULT 0,
    cash_advance_deduction NUMERIC(18,4) NOT NULL DEFAULT 0,
    other_deductions NUMERIC(18,4) NOT NULL DEFAULT 0,
    net_pay NUMERIC(18,4) NOT NULL DEFAULT 0,
    is_true_up_period BOOLEAN NOT NULL DEFAULT FALSE,
    tax_method VARCHAR(32) NOT NULL DEFAULT 'PP58_TER',
    applied_ter_rate NUMERIC(7,4) NOT NULL DEFAULT 0,
    breakdown_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    payslip_asset_id UUID NULL REFERENCES private_assets(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, payroll_run_id, employee_id)
);
CREATE INDEX IF NOT EXISTS idx_payroll_items_tenant_id ON payroll_items (tenant_id);
CREATE INDEX IF NOT EXISTS idx_payroll_items_run_id ON payroll_items (payroll_run_id);
CREATE INDEX IF NOT EXISTS idx_payroll_items_employee_id ON payroll_items (employee_id);
CREATE INDEX IF NOT EXISTS idx_payroll_items_cost_center ON payroll_items (cost_center_outlet_id) WHERE cost_center_outlet_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_payroll_items_updated_at ON payroll_items;
CREATE TRIGGER trg_payroll_items_updated_at
    BEFORE UPDATE ON payroll_items FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- RLS & Least-Privilege Grants (SUPERADMIN strictly has ZERO access to HR/Payroll tables)
REVOKE ALL ON leave_types, leave_requests, overtime_requests, employee_cash_advances,
    payroll_components, tax_ter_brackets, payroll_runs, payroll_items
    FROM PUBLIC, craftelist_app_router, craftelist_role_superadmin;

DO $$
DECLARE
    t TEXT;
    tbls TEXT[] := ARRAY[
        'leave_types',
        'leave_requests',
        'overtime_requests',
        'employee_cash_advances',
        'payroll_components',
        'payroll_runs',
        'payroll_items'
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

ALTER TABLE tax_ter_brackets ENABLE ROW LEVEL SECURITY;
ALTER TABLE tax_ter_brackets FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_read_ter ON tax_ter_brackets;
CREATE POLICY tenant_read_ter ON tax_ter_brackets
    FOR SELECT TO craftelist_role_tenant
    USING (
        tenant_id IS NULL
        OR tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid
    );

DROP POLICY IF EXISTS tenant_write_ter ON tax_ter_brackets;
CREATE POLICY tenant_write_ter ON tax_ter_brackets
    FOR INSERT TO craftelist_role_tenant
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS tenant_delete_ter ON tax_ter_brackets;
CREATE POLICY tenant_delete_ter ON tax_ter_brackets
    FOR DELETE TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

GRANT SELECT, INSERT, DELETE ON TABLE tax_ter_brackets TO craftelist_role_tenant;
