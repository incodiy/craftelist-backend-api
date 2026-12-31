-- Migration 0046 (Enh-18): Explicit unlimited PO quota, recurring closed weekdays,
-- optional auto-close national holidays, and least-privilege grants for public role.

ALTER TABLE outlets
    ADD COLUMN IF NOT EXISTS po_quota_unlimited BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS closed_weekdays SMALLINT[] NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS auto_close_national_holidays BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE outlets
    ADD CONSTRAINT outlets_closed_weekdays_range_chk
    CHECK (closed_weekdays <@ ARRAY[1,2,3,4,5,6,7]::smallint[]);

ALTER TABLE po_daily_quotas
    ADD COLUMN IF NOT EXISTS is_unlimited BOOLEAN NOT NULL DEFAULT FALSE;

-- Least-privilege hardening (P0-6):
-- Anonymous/public storefront checkout may only adjust quota_reserved + updated_at
-- (never quota_limit, is_closed, is_unlimited, or quota_confirmed).
REVOKE UPDATE ON TABLE po_daily_quotas FROM craftelist_role_public;
GRANT UPDATE (quota_reserved, updated_at) ON TABLE po_daily_quotas TO craftelist_role_public;

-- Allow public storefront slot/order checks to read outlet PO schedule rules & holidays.
GRANT SELECT (po_quota_unlimited, closed_weekdays, auto_close_national_holidays)
    ON TABLE outlets TO craftelist_role_public;

GRANT SELECT (id, tenant_id, holiday_date, name, is_national)
    ON TABLE public_holidays TO craftelist_role_public;

DROP POLICY IF EXISTS public_read_holidays ON public_holidays;
CREATE POLICY public_read_holidays ON public_holidays
    FOR SELECT TO craftelist_role_public
    USING (
        tenant_id IS NULL
        OR tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
    );

-- Worker also needs SELECT on public_holidays for automatic current-year holiday sync.
GRANT SELECT, INSERT ON TABLE public_holidays TO craftelist_role_worker;
DROP POLICY IF EXISTS worker_holidays_rw ON public_holidays;
CREATE POLICY worker_holidays_rw ON public_holidays
    FOR ALL TO craftelist_role_worker
    USING (tenant_id IS NULL)
    WITH CHECK (tenant_id IS NULL);

-- Speed up calendar / order-weight drill-down and holiday lookup queries.
CREATE INDEX IF NOT EXISTS idx_public_holidays_date_scope
    ON public_holidays (holiday_date, tenant_id);
CREATE INDEX IF NOT EXISTS idx_orders_po_pickup_date
    ON orders (tenant_id, outlet_id, pickup_date)
    WHERE order_type = 'PRE_ORDER' AND pickup_date IS NOT NULL;
