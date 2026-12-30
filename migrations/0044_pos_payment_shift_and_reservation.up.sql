-- 0044_pos_payment_shift_and_reservation.up.sql
-- Craftelist PostgreSQL 16 — POS Payment Shift Ownership & Outlet Auto-Complete Option
-- SSOT: PRD-F-08, PRD-F-09, PRD-F-10, SP-08, SP-09. Append-only additive migration.

ALTER TABLE order_payments
    ADD COLUMN IF NOT EXISTS cashier_shift_id UUID NULL;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'fk_order_payments_cashier_shift'
    ) THEN
        ALTER TABLE order_payments
            ADD CONSTRAINT fk_order_payments_cashier_shift
            FOREIGN KEY (cashier_shift_id) REFERENCES cashier_shifts(id) ON DELETE RESTRICT;
    END IF;
END $$;

CREATE INDEX IF NOT EXISTS idx_order_payments_tenant_shift
    ON order_payments (tenant_id, cashier_shift_id)
    WHERE cashier_shift_id IS NOT NULL;

-- Track explicit counter confirmation audit marker when a cashier verifies in-person STATIC_QRIS.
ALTER TABLE order_payments
    ADD COLUMN IF NOT EXISTS confirmed_by_user_id UUID NULL;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'fk_order_payments_confirmed_by_user'
    ) THEN
        ALTER TABLE order_payments
            ADD CONSTRAINT fk_order_payments_confirmed_by_user
            FOREIGN KEY (confirmed_by_user_id) REFERENCES users(id) ON DELETE RESTRICT;
    END IF;
END $$;

-- Per-outlet opt-in for ready-stock WALK_IN orders (prep_time_minutes = 0) to transition directly to COMPLETED on full payment.
ALTER TABLE outlets
    ADD COLUMN IF NOT EXISTS auto_complete_walk_in_ready BOOLEAN NOT NULL DEFAULT FALSE;

-- Least-privilege worker grants & RLS policies so sweep_expired_reservations can restore expired WALK_IN FEFO lots (P0-10).
GRANT UPDATE (qty_remaining, remaining_value, updated_at) ON inventory_lots TO craftelist_role_worker;
GRANT SELECT, INSERT ON stock_movements TO craftelist_role_worker;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_policies WHERE tablename = 'inventory_lots' AND policyname = 'worker_update_lots_restore'
    ) THEN
        CREATE POLICY worker_update_lots_restore ON inventory_lots
            FOR UPDATE TO craftelist_role_worker
            USING (true) WITH CHECK (true);
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_policies WHERE tablename = 'stock_movements' AND policyname = 'worker_select_stock_movements'
    ) THEN
        CREATE POLICY worker_select_stock_movements ON stock_movements
            FOR SELECT TO craftelist_role_worker
            USING (true);
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_policies WHERE tablename = 'stock_movements' AND policyname = 'worker_insert_stock_movements_restore'
    ) THEN
        CREATE POLICY worker_insert_stock_movements_restore ON stock_movements
            FOR INSERT TO craftelist_role_worker
            WITH CHECK (movement_type = 'VOID_RESTORE'::stock_movement_type);
    END IF;
END $$;
