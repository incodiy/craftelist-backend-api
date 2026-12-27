-- 0032_hr_lite_kiosk.up.sql
-- Craftelist PostgreSQL 16 — Wave B: HR LITE & Scoped Browser Kiosk (ADR-024, PRD-F-30)
-- IMPORTANT: ALTER TYPE ... ADD VALUE runs outside explicit transactions and is NOT referenced in DML here.

ALTER TYPE private_asset_kind ADD VALUE IF NOT EXISTS 'ATTENDANCE_SELFIE';

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'employee_status') THEN
        CREATE TYPE employee_status AS ENUM ('ACTIVE', 'RESIGNED', 'INACTIVE');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'attendance_source') THEN
        CREATE TYPE attendance_source AS ENUM ('WEB', 'KIOSK_PIN', 'KIOSK_QR', 'SUPERVISOR_MANUAL', 'BIOMETRIC_IMPORT');
    END IF;
END $$;

-- 1. departments
CREATE TABLE IF NOT EXISTS departments (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    code VARCHAR(40) NOT NULL,
    name VARCHAR(120) NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS idx_departments_tenant_id ON departments (tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_departments_tenant_code_active
    ON departments (tenant_id, code) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_departments_updated_at ON departments;
CREATE TRIGGER trg_departments_updated_at
    BEFORE UPDATE ON departments FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 2. job_positions
CREATE TABLE IF NOT EXISTS job_positions (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    department_id UUID NOT NULL REFERENCES departments(id) ON DELETE RESTRICT,
    code VARCHAR(40) NOT NULL,
    name VARCHAR(120) NOT NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS idx_job_positions_tenant_id ON job_positions (tenant_id);
CREATE INDEX IF NOT EXISTS idx_job_positions_department_id ON job_positions (department_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_job_positions_tenant_code_active
    ON job_positions (tenant_id, code) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_job_positions_updated_at ON job_positions;
CREATE TRIGGER trg_job_positions_updated_at
    BEFORE UPDATE ON job_positions FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 3. employees (PII envelope encrypted with AES-256-GCM; user_id nullable; cost_center NULL = HQ)
CREATE TABLE IF NOT EXISTS employees (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    home_outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    cost_center_outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    department_id UUID NOT NULL REFERENCES departments(id) ON DELETE RESTRICT,
    job_position_id UUID NOT NULL REFERENCES job_positions(id) ON DELETE RESTRICT,
    employee_code VARCHAR(40) NOT NULL,
    full_name VARCHAR(160) NOT NULL,
    employment_status employee_status NOT NULL DEFAULT 'ACTIVE',
    joined_date DATE NOT NULL,
    resigned_date DATE NULL,
    ptkp_status VARCHAR(10) NOT NULL DEFAULT 'TK/0',
    base_salary NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (base_salary >= 0),
    ytd_prior_gross NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (ytd_prior_gross >= 0),
    ytd_prior_tax_paid NUMERIC(18,4) NOT NULL DEFAULT 0 CHECK (ytd_prior_tax_paid >= 0),
    nik_encrypted BYTEA NULL,
    npwp_encrypted BYTEA NULL,
    bank_account_encrypted BYTEA NULL,
    nik_hint VARCHAR(24) NULL,
    npwp_hint VARCHAR(24) NULL,
    bank_account_hint VARCHAR(24) NULL,
    kiosk_pin_hash VARCHAR(255) NULL,
    kiosk_qr_token_hash CHAR(64) NULL,
    failed_pin_attempts INT NOT NULL DEFAULT 0 CHECK (failed_pin_attempts >= 0),
    pin_locked_until TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS idx_employees_tenant_id ON employees (tenant_id);
CREATE INDEX IF NOT EXISTS idx_employees_user_id ON employees (user_id) WHERE user_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_employees_home_outlet_id ON employees (home_outlet_id) WHERE home_outlet_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_employees_cost_center_outlet_id ON employees (cost_center_outlet_id) WHERE cost_center_outlet_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_employees_department_id ON employees (department_id);
CREATE INDEX IF NOT EXISTS idx_employees_job_position_id ON employees (job_position_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_employees_tenant_code_active
    ON employees (tenant_id, employee_code) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_employees_updated_at ON employees;
CREATE TRIGGER trg_employees_updated_at
    BEFORE UPDATE ON employees FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 4. outlet_kiosk_devices (revocable scoped kiosk token, zero session takeover risk)
CREATE TABLE IF NOT EXISTS outlet_kiosk_devices (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    outlet_id UUID NOT NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    device_name VARCHAR(120) NOT NULL,
    token_hash CHAR(64) NOT NULL UNIQUE,
    last_seen_at TIMESTAMPTZ NULL,
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    revoked_at TIMESTAMPTZ NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS idx_kiosk_devices_tenant_id ON outlet_kiosk_devices (tenant_id);
CREATE INDEX IF NOT EXISTS idx_kiosk_devices_outlet_id ON outlet_kiosk_devices (outlet_id);
DROP TRIGGER IF EXISTS trg_kiosk_devices_updated_at ON outlet_kiosk_devices;
CREATE TRIGGER trg_kiosk_devices_updated_at
    BEFORE UPDATE ON outlet_kiosk_devices FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 5. work_shift_templates (supports overnight crosses_midnight shifts)
CREATE TABLE IF NOT EXISTS work_shift_templates (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    code VARCHAR(40) NOT NULL,
    name VARCHAR(120) NOT NULL,
    start_time TIME NOT NULL,
    end_time TIME NOT NULL,
    crosses_midnight BOOLEAN NOT NULL DEFAULT FALSE,
    grace_minutes_late INT NOT NULL DEFAULT 0 CHECK (grace_minutes_late >= 0),
    break_minutes INT NOT NULL DEFAULT 0 CHECK (break_minutes >= 0),
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ NULL
);
CREATE INDEX IF NOT EXISTS idx_work_shift_templates_tenant_id ON work_shift_templates (tenant_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_work_shift_templates_code_active
    ON work_shift_templates (tenant_id, code) WHERE deleted_at IS NULL;
DROP TRIGGER IF EXISTS trg_work_shift_templates_updated_at ON work_shift_templates;
CREATE TRIGGER trg_work_shift_templates_updated_at
    BEFORE UPDATE ON work_shift_templates FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 6. employee_schedules (roster)
CREATE TABLE IF NOT EXISTS employee_schedules (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE RESTRICT,
    outlet_id UUID NOT NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    shift_template_id UUID NOT NULL REFERENCES work_shift_templates(id) ON DELETE RESTRICT,
    work_date DATE NOT NULL,
    notes TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_employee_schedules_slot UNIQUE (tenant_id, employee_id, work_date, shift_template_id)
);
CREATE INDEX IF NOT EXISTS idx_employee_schedules_tenant_date ON employee_schedules (tenant_id, work_date);
CREATE INDEX IF NOT EXISTS idx_employee_schedules_employee_id ON employee_schedules (employee_id);
CREATE INDEX IF NOT EXISTS idx_employee_schedules_outlet_id ON employee_schedules (outlet_id);
CREATE INDEX IF NOT EXISTS idx_employee_schedules_shift_template_id ON employee_schedules (shift_template_id);
DROP TRIGGER IF EXISTS trg_employee_schedules_updated_at ON employee_schedules;
CREATE TRIGGER trg_employee_schedules_updated_at
    BEFORE UPDATE ON employee_schedules FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 7. attendance_logs (append-only / supervisor adjustment)
CREATE TABLE IF NOT EXISTS attendance_logs (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    employee_id UUID NOT NULL REFERENCES employees(id) ON DELETE RESTRICT,
    scheduled_outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    actual_clock_in_outlet_id UUID NULL REFERENCES outlets(id) ON DELETE RESTRICT,
    kiosk_device_id UUID NULL REFERENCES outlet_kiosk_devices(id) ON DELETE RESTRICT,
    shift_work_date DATE NOT NULL,
    clock_in_at TIMESTAMPTZ NULL,
    clock_out_at TIMESTAMPTZ NULL,
    source attendance_source NOT NULL,
    selfie_asset_id UUID NULL REFERENCES private_assets(id) ON DELETE RESTRICT,
    missing_clockout BOOLEAN NOT NULL DEFAULT FALSE,
    late_minutes INT NOT NULL DEFAULT 0 CHECK (late_minutes >= 0),
    notes TEXT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_attendance_logs_tenant_date ON attendance_logs (tenant_id, shift_work_date DESC);
CREATE INDEX IF NOT EXISTS idx_attendance_logs_employee_id ON attendance_logs (employee_id);
CREATE INDEX IF NOT EXISTS idx_attendance_logs_scheduled_outlet ON attendance_logs (scheduled_outlet_id) WHERE scheduled_outlet_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_attendance_logs_actual_outlet ON attendance_logs (actual_clock_in_outlet_id) WHERE actual_clock_in_outlet_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_attendance_logs_kiosk_device ON attendance_logs (kiosk_device_id) WHERE kiosk_device_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_attendance_logs_selfie_asset ON attendance_logs (selfie_asset_id) WHERE selfie_asset_id IS NOT NULL;
DROP TRIGGER IF EXISTS trg_attendance_logs_updated_at ON attendance_logs;
CREATE TRIGGER trg_attendance_logs_updated_at
    BEFORE UPDATE ON attendance_logs FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- 8. public_holidays (global national holidays + tenant custom holidays)
CREATE TABLE IF NOT EXISTS public_holidays (
    id UUID PRIMARY KEY,
    tenant_id UUID NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    holiday_date DATE NOT NULL,
    name VARCHAR(160) NOT NULL,
    is_national BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_public_holidays_tenant_id ON public_holidays (tenant_id) WHERE tenant_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uq_public_holidays_scope_date_name
    ON public_holidays (tenant_id, holiday_date, name) NULLS NOT DISTINCT;
DROP TRIGGER IF EXISTS trg_public_holidays_updated_at ON public_holidays;
CREATE TRIGGER trg_public_holidays_updated_at
    BEFORE UPDATE ON public_holidays FOR EACH ROW EXECUTE FUNCTION trigger_set_updated_at();

-- Seed official Indonesian 2026 national holidays (idempotent, non-mock reference calendar)
INSERT INTO public_holidays (id, tenant_id, holiday_date, name, is_national)
VALUES
    ('01950000-0000-7000-9000-000000002601', NULL, '2026-01-01', 'Tahun Baru 2026 Masehi', TRUE),
    ('01950000-0000-7000-9000-000000002602', NULL, '2026-05-01', 'Hari Buruh Internasional', TRUE),
    ('01950000-0000-7000-9000-000000002603', NULL, '2026-06-01', 'Hari Lahir Pancasila', TRUE),
    ('01950000-0000-7000-9000-000000002604', NULL, '2026-08-17', 'Hari Kemerdekaan RI', TRUE),
    ('01950000-0000-7000-9000-000000002605', NULL, '2026-12-25', 'Hari Raya Natal', TRUE)
ON CONFLICT DO NOTHING;

-- Zero-trust SECURITY DEFINER lookup strictly resolving kiosk device metadata by token hash
CREATE OR REPLACE FUNCTION resolve_kiosk_device_by_token_hash(p_token_hash CHAR(64))
RETURNS TABLE(
    device_id UUID,
    tenant_id UUID,
    outlet_id UUID,
    device_name VARCHAR(120),
    is_active BOOLEAN,
    revoked_at TIMESTAMPTZ
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT d.id, d.tenant_id, d.outlet_id, d.device_name, d.is_active, d.revoked_at
    FROM outlet_kiosk_devices d
    WHERE d.token_hash = p_token_hash
      AND d.deleted_at IS NULL
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION resolve_kiosk_device_by_token_hash(CHAR(64)) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION resolve_kiosk_device_by_token_hash(CHAR(64)) TO craftelist_role_auth;

-- RLS & Least-Privilege Grants (SUPERADMIN strictly has ZERO access to HR tables!)
REVOKE ALL ON departments, job_positions, employees, outlet_kiosk_devices,
    work_shift_templates, employee_schedules, attendance_logs, public_holidays
    FROM PUBLIC, craftelist_app_router, craftelist_role_superadmin;

DO $$
DECLARE
    t TEXT;
    hr_tables TEXT[] := ARRAY[
        'departments',
        'job_positions',
        'employees',
        'outlet_kiosk_devices',
        'work_shift_templates',
        'employee_schedules',
        'attendance_logs'
    ];
BEGIN
    FOREACH t IN ARRAY hr_tables LOOP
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

ALTER TABLE public_holidays ENABLE ROW LEVEL SECURITY;
ALTER TABLE public_holidays FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_read_holidays ON public_holidays;
CREATE POLICY tenant_read_holidays ON public_holidays
    FOR SELECT TO craftelist_role_tenant
    USING (
        tenant_id IS NULL
        OR tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid
    );

DROP POLICY IF EXISTS tenant_write_holidays ON public_holidays;
CREATE POLICY tenant_write_holidays ON public_holidays
    FOR INSERT TO craftelist_role_tenant
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS tenant_update_holidays ON public_holidays;
CREATE POLICY tenant_update_holidays ON public_holidays
    FOR UPDATE TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS tenant_delete_holidays ON public_holidays;
CREATE POLICY tenant_delete_holidays ON public_holidays
    FOR DELETE TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public_holidays TO craftelist_role_tenant;
