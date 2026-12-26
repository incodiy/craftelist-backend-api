-- Migration 0025 (DOWN): Rollback dynamic couriers master, PO schedule, and lead-time columns.

REVOKE SELECT (production_start_date, serving_at, courier_id, delivery_status)
    ON orders FROM craftelist_role_public;
REVOKE SELECT (po_lead_time_hours)
    ON product_variants FROM craftelist_role_public;

DROP INDEX IF EXISTS idx_orders_tenant_serving;
DROP INDEX IF EXISTS idx_orders_tenant_courier;

ALTER TABLE orders
    DROP CONSTRAINT IF EXISTS orders_courier_id_fkey,
    DROP COLUMN IF EXISTS delivery_status,
    DROP COLUMN IF EXISTS delivery_tracking_ref,
    DROP COLUMN IF EXISTS delivery_driver_phone,
    DROP COLUMN IF EXISTS delivery_driver_name,
    DROP COLUMN IF EXISTS courier_id,
    DROP COLUMN IF EXISTS serving_at,
    DROP COLUMN IF EXISTS production_start_date;

ALTER TABLE product_variants
    DROP COLUMN IF EXISTS po_lead_time_hours;

ALTER TABLE recipes
    DROP COLUMN IF EXISTS estimated_prep_minutes;

DROP POLICY IF EXISTS public_couriers_read ON couriers;
DROP POLICY IF EXISTS tenant_isolation ON couriers;
DROP INDEX IF EXISTS idx_couriers_tenant_outlet_active;
DROP INDEX IF EXISTS uq_couriers_tenant_code;
DROP TABLE IF EXISTS couriers;

DROP TYPE IF EXISTS delivery_status_enum;
DROP TYPE IF EXISTS courier_kind_enum;
