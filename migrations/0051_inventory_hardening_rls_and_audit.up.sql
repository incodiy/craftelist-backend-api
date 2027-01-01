-- 0051_inventory_hardening_rls_and_audit.up.sql
-- Enh-24: Least-privilege column grants for craftelist_role_public on inventory_lots,
-- idempotency keys, exact transfer shipped_value, and audit user columns.

-- 1. Least-privilege defense-in-depth on inventory_lots for unauthenticated storefront checkout.
-- Public checkout (deduct_fefo_in_tx) only reads FEFO fields and updates qty_remaining / remaining_value.
REVOKE SELECT, UPDATE ON inventory_lots FROM craftelist_role_public;
GRANT SELECT (
    id,
    tenant_id,
    outlet_id,
    inventory_item_id,
    qty_remaining,
    remaining_value,
    expiry_date,
    has_negative_conflict,
    created_at,
    deleted_at
) ON inventory_lots TO craftelist_role_public;
GRANT UPDATE (qty_remaining, remaining_value, updated_at) ON inventory_lots TO craftelist_role_public;

-- 2. Audit, notes & idempotency columns (additive, nullable, 100% backward-compatible).
ALTER TABLE purchase_orders
    ADD COLUMN IF NOT EXISTS idempotency_key VARCHAR(120),
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS notes TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS uq_purchase_orders_tenant_idem
    ON purchase_orders (tenant_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_purchase_orders_created_by
    ON purchase_orders (created_by_user_id)
    WHERE created_by_user_id IS NOT NULL;

ALTER TABLE supplier_payments
    ADD COLUMN IF NOT EXISTS notes TEXT,
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID REFERENCES users(id) ON DELETE RESTRICT;

CREATE INDEX IF NOT EXISTS idx_supplier_payments_created_by
    ON supplier_payments (created_by_user_id)
    WHERE created_by_user_id IS NOT NULL;

ALTER TABLE lot_write_offs
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID REFERENCES users(id) ON DELETE RESTRICT;

CREATE INDEX IF NOT EXISTS idx_lot_write_offs_created_by
    ON lot_write_offs (created_by_user_id)
    WHERE created_by_user_id IS NOT NULL;

ALTER TABLE stock_opnames
    ADD COLUMN IF NOT EXISTS idempotency_key VARCHAR(120),
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS posted_by_user_id UUID REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS notes TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS uq_stock_opnames_tenant_idem
    ON stock_opnames (tenant_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_stock_opnames_created_by
    ON stock_opnames (created_by_user_id)
    WHERE created_by_user_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_stock_opnames_posted_by
    ON stock_opnames (posted_by_user_id)
    WHERE posted_by_user_id IS NOT NULL;

ALTER TABLE stock_transfers
    ADD COLUMN IF NOT EXISTS ship_idempotency_key VARCHAR(120),
    ADD COLUMN IF NOT EXISTS receive_idempotency_key VARCHAR(120),
    ADD COLUMN IF NOT EXISTS created_by_user_id UUID REFERENCES users(id) ON DELETE RESTRICT,
    ADD COLUMN IF NOT EXISTS notes TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS uq_stock_transfers_tenant_ship_idem
    ON stock_transfers (tenant_id, ship_idempotency_key)
    WHERE ship_idempotency_key IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uq_stock_transfers_tenant_rec_idem
    ON stock_transfers (tenant_id, receive_idempotency_key)
    WHERE receive_idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_stock_transfers_created_by
    ON stock_transfers (created_by_user_id)
    WHERE created_by_user_id IS NOT NULL;

-- Exact value deducted during ship_transfer_in_tx so receive_transfer_in_tx preserves ADR-015 rounding.
ALTER TABLE stock_transfer_items
    ADD COLUMN IF NOT EXISTS shipped_value NUMERIC(18, 4);
