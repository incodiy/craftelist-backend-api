-- 0044_pos_payment_shift_and_reservation.down.sql
-- Reverts 0044 POS payment shift attribution, outlet auto-complete flag, and worker FEFO restore grants cleanly.

DROP POLICY IF EXISTS worker_insert_stock_movements_restore ON stock_movements;
DROP POLICY IF EXISTS worker_select_stock_movements ON stock_movements;
DROP POLICY IF EXISTS worker_update_lots_restore ON inventory_lots;
REVOKE SELECT, INSERT ON stock_movements FROM craftelist_role_worker;
REVOKE UPDATE (qty_remaining, remaining_value, updated_at) ON inventory_lots FROM craftelist_role_worker;

ALTER TABLE outlets
    DROP COLUMN IF EXISTS auto_complete_walk_in_ready;

DROP INDEX IF EXISTS idx_order_payments_tenant_shift;

ALTER TABLE order_payments
    DROP CONSTRAINT IF EXISTS fk_order_payments_confirmed_by_user;

ALTER TABLE order_payments
    DROP COLUMN IF EXISTS confirmed_by_user_id;

ALTER TABLE order_payments
    DROP CONSTRAINT IF EXISTS fk_order_payments_cashier_shift;

ALTER TABLE order_payments
    DROP COLUMN IF EXISTS cashier_shift_id;
