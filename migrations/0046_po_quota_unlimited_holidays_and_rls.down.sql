-- Rollback Migration 0046 (Enh-18)

DROP INDEX IF EXISTS idx_orders_po_pickup_date;
DROP INDEX IF EXISTS idx_public_holidays_date_scope;

DROP POLICY IF EXISTS worker_holidays_rw ON public_holidays;
REVOKE SELECT, INSERT ON TABLE public_holidays FROM craftelist_role_worker;

DROP POLICY IF EXISTS public_read_holidays ON public_holidays;
REVOKE SELECT (id, tenant_id, holiday_date, name, is_national) ON TABLE public_holidays FROM craftelist_role_public;
REVOKE SELECT (po_quota_unlimited, closed_weekdays, auto_close_national_holidays) ON TABLE outlets FROM craftelist_role_public;

-- Restore prior table-level UPDATE grant on po_daily_quotas for craftelist_role_public.
REVOKE UPDATE (quota_reserved, updated_at) ON TABLE po_daily_quotas FROM craftelist_role_public;
GRANT UPDATE ON TABLE po_daily_quotas TO craftelist_role_public;

ALTER TABLE po_daily_quotas
    DROP COLUMN IF EXISTS is_unlimited;

ALTER TABLE outlets
    DROP CONSTRAINT IF EXISTS outlets_closed_weekdays_range_chk,
    DROP COLUMN IF EXISTS auto_close_national_holidays,
    DROP COLUMN IF EXISTS closed_weekdays,
    DROP COLUMN IF EXISTS po_quota_unlimited;
