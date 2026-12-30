-- Rollback Migration 0045

DROP INDEX IF EXISTS idx_production_batch_orders_tenant_order;
DROP INDEX IF EXISTS idx_orders_tenant_unpaid;
DROP INDEX IF EXISTS idx_orders_tenant_pickup_date;
DROP INDEX IF EXISTS idx_orders_tenant_status_created;
DROP INDEX IF EXISTS idx_notification_logs_tenant_order;

ALTER TABLE notification_logs
  DROP CONSTRAINT IF EXISTS fk_notification_logs_tenant_order;

ALTER TABLE notification_logs
  DROP COLUMN IF EXISTS order_id;

REVOKE SELECT (is_closed) ON po_daily_quotas FROM craftelist_role_public;

ALTER TABLE po_daily_quotas
  DROP COLUMN IF EXISTS is_closed;
