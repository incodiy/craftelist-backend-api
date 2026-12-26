-- Migration 0025 (UP): Dynamic couriers master, PO production schedule & serving window,
-- recipe/variant lead-time estimation, and order delivery tracking (PRD-F-08, PRD-F-09, PRD-F-10, PRD-F-25).

-- 1. Finite state enums for courier classification and order delivery lifecycle.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'courier_kind_enum') THEN
        CREATE TYPE courier_kind_enum AS ENUM ('INTERNAL', 'INSTANT_APP', 'EXPEDITION');
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_type WHERE typname = 'delivery_status_enum') THEN
        CREATE TYPE delivery_status_enum AS ENUM (
            'NOT_REQUIRED',
            'PENDING_DISPATCH',
            'OUT_FOR_DELIVERY',
            'DELIVERED'
        );
    END IF;
END $$;

-- 2. Dynamic Master Entity #11: couriers (tenant-scoped, optional outlet scope).
CREATE TABLE IF NOT EXISTS couriers (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants (id) ON DELETE RESTRICT,
    outlet_id UUID NULL,
    code VARCHAR(32) NOT NULL,
    name VARCHAR(120) NOT NULL,
    courier_kind courier_kind_enum NOT NULL DEFAULT 'INTERNAL',
    default_fee NUMERIC(14,4) NOT NULL DEFAULT 0 CHECK (default_fee >= 0),
    estimated_minutes INT NOT NULL DEFAULT 0 CHECK (estimated_minutes >= 0),
    contact_name VARCHAR(120),
    contact_phone VARCHAR(40),
    vehicle_info VARCHAR(80),
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deleted_at TIMESTAMPTZ,
    CONSTRAINT uq_couriers_tenant_id UNIQUE (tenant_id, id),
    CONSTRAINT fk_couriers_outlet
        FOREIGN KEY (tenant_id, outlet_id) REFERENCES outlets (tenant_id, id) ON DELETE RESTRICT
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_couriers_tenant_code
    ON couriers (tenant_id, LOWER(code))
    WHERE deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_couriers_tenant_outlet_active
    ON couriers (tenant_id, outlet_id, is_active)
    WHERE deleted_at IS NULL;

ALTER TABLE couriers ENABLE ROW LEVEL SECURITY;
ALTER TABLE couriers FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation ON couriers;
CREATE POLICY tenant_isolation ON couriers
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS public_couriers_read ON couriers;
CREATE POLICY public_couriers_read ON couriers
    FOR SELECT TO craftelist_role_public
    USING (
        tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
        AND is_active = TRUE
        AND deleted_at IS NULL
    );

GRANT SELECT, INSERT, UPDATE, DELETE ON couriers TO craftelist_role_tenant;
-- Column-level public SELECT keeps courier contact PII private.
GRANT SELECT (
    id, tenant_id, outlet_id, code, name, courier_kind, default_fee,
    estimated_minutes, is_active, deleted_at
) ON couriers TO craftelist_role_public;

-- 3. Production & Pre-Order lead-time configuration.
ALTER TABLE recipes
    ADD COLUMN IF NOT EXISTS estimated_prep_minutes INT NOT NULL DEFAULT 0
        CHECK (estimated_prep_minutes >= 0);

ALTER TABLE product_variants
    ADD COLUMN IF NOT EXISTS po_lead_time_hours INT NOT NULL DEFAULT 0
        CHECK (po_lead_time_hours >= 0);

GRANT SELECT (po_lead_time_hours) ON product_variants TO craftelist_role_public;

-- 4. Order PO schedule & courier delivery tracking columns.
ALTER TABLE orders
    ADD COLUMN IF NOT EXISTS production_start_date DATE,
    ADD COLUMN IF NOT EXISTS serving_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS courier_id UUID,
    ADD COLUMN IF NOT EXISTS delivery_driver_name VARCHAR(120),
    ADD COLUMN IF NOT EXISTS delivery_driver_phone VARCHAR(40),
    ADD COLUMN IF NOT EXISTS delivery_tracking_ref VARCHAR(120),
    ADD COLUMN IF NOT EXISTS delivery_status delivery_status_enum NOT NULL DEFAULT 'NOT_REQUIRED';

DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'orders_courier_id_fkey') THEN
        ALTER TABLE orders
            ADD CONSTRAINT orders_courier_id_fkey
                FOREIGN KEY (tenant_id, courier_id)
                REFERENCES couriers (tenant_id, id) ON DELETE RESTRICT;
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_orders_tenant_courier
    ON orders (tenant_id, courier_id)
    WHERE courier_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_orders_tenant_serving
    ON orders (tenant_id, outlet_id, serving_at)
    WHERE serving_at IS NOT NULL;

-- Extend column-level public SELECT on orders with non-PII schedule/delivery columns only.
GRANT SELECT (production_start_date, serving_at, courier_id, delivery_status)
    ON orders TO craftelist_role_public;
