-- Migration 0045: PO Quota blackout flag (is_closed), exact order link on notification_logs,
-- and composite search/filter indexes for server-side /orders pagination & summary.

ALTER TABLE po_daily_quotas
  ADD COLUMN IF NOT EXISTS is_closed BOOLEAN NOT NULL DEFAULT FALSE;

-- Public storefront checks is_closed when quoting/validating PO slots.
GRANT SELECT (is_closed) ON po_daily_quotas TO craftelist_role_public;

ALTER TABLE notification_logs
  ADD COLUMN IF NOT EXISTS order_id UUID NULL;

DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM pg_constraint
    WHERE conname = 'fk_notification_logs_tenant_order'
      AND conrelid = 'notification_logs'::regclass
  ) THEN
    ALTER TABLE notification_logs
      ADD CONSTRAINT fk_notification_logs_tenant_order
      FOREIGN KEY (tenant_id, order_id)
      REFERENCES orders(tenant_id, id)
      ON DELETE RESTRICT;
  END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_notification_logs_tenant_order
  ON notification_logs (tenant_id, order_id, created_at DESC)
  WHERE order_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_orders_tenant_status_created
  ON orders (tenant_id, status, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_orders_tenant_pickup_date
  ON orders (tenant_id, outlet_id, pickup_date)
  WHERE pickup_date IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_orders_tenant_unpaid
  ON orders (tenant_id, outlet_id, created_at DESC)
  WHERE status NOT IN ('VOIDED', 'REFUNDED', 'EXPIRED') AND paid_amount < total_amount;

CREATE INDEX IF NOT EXISTS idx_production_batch_orders_tenant_order
  ON production_batch_orders (tenant_id, order_id);
