-- 0051_inventory_hardening_rls_and_audit.down.sql
-- Revert Enh-24 inventory audit/idempotency columns and restore prior grants on inventory_lots.

ALTER TABLE stock_transfer_items
    DROP COLUMN IF EXISTS shipped_value;

DROP INDEX IF EXISTS idx_stock_transfers_created_by;
DROP INDEX IF EXISTS uq_stock_transfers_tenant_rec_idem;
DROP INDEX IF EXISTS uq_stock_transfers_tenant_ship_idem;
ALTER TABLE stock_transfers
    DROP COLUMN IF EXISTS notes,
    DROP COLUMN IF EXISTS created_by_user_id,
    DROP COLUMN IF EXISTS receive_idempotency_key,
    DROP COLUMN IF EXISTS ship_idempotency_key;

DROP INDEX IF EXISTS idx_stock_opnames_posted_by;
DROP INDEX IF EXISTS idx_stock_opnames_created_by;
DROP INDEX IF EXISTS uq_stock_opnames_tenant_idem;
ALTER TABLE stock_opnames
    DROP COLUMN IF EXISTS notes,
    DROP COLUMN IF EXISTS posted_by_user_id,
    DROP COLUMN IF EXISTS created_by_user_id,
    DROP COLUMN IF EXISTS idempotency_key;

DROP INDEX IF EXISTS idx_lot_write_offs_created_by;
ALTER TABLE lot_write_offs
    DROP COLUMN IF EXISTS created_by_user_id;

DROP INDEX IF EXISTS idx_supplier_payments_created_by;
ALTER TABLE supplier_payments
    DROP COLUMN IF EXISTS created_by_user_id,
    DROP COLUMN IF EXISTS notes;

DROP INDEX IF EXISTS idx_purchase_orders_created_by;
DROP INDEX IF EXISTS uq_purchase_orders_tenant_idem;
ALTER TABLE purchase_orders
    DROP COLUMN IF EXISTS notes,
    DROP COLUMN IF EXISTS created_by_user_id,
    DROP COLUMN IF EXISTS idempotency_key;

GRANT SELECT, UPDATE ON inventory_lots TO craftelist_role_public;
