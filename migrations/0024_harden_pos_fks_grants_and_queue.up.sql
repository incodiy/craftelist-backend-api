-- Migration 0024 (UP): Harden POS composite tenant FKs, column-level public grants,
-- prep_time_minutes, and daily atomic queue counter (PRD-F-08, PRD-F-09, PRD-F-10, ADR-016).

-- 1. Ensure parent tables expose UNIQUE (tenant_id, id) for composite cross-tenant-proof FKs.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_cashier_shifts_tenant_id') THEN
        ALTER TABLE cashier_shifts ADD CONSTRAINT uq_cashier_shifts_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_tenant_customers_tenant_id') THEN
        ALTER TABLE tenant_customers ADD CONSTRAINT uq_tenant_customers_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_delivery_zones_tenant_id') THEN
        ALTER TABLE delivery_zones ADD CONSTRAINT uq_delivery_zones_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_payment_methods_tenant_id') THEN
        ALTER TABLE payment_methods ADD CONSTRAINT uq_payment_methods_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_private_assets_tenant_id') THEN
        ALTER TABLE private_assets ADD CONSTRAINT uq_private_assets_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_product_variants_tenant_id') THEN
        ALTER TABLE product_variants ADD CONSTRAINT uq_product_variants_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_product_modifiers_tenant_id') THEN
        ALTER TABLE product_modifiers ADD CONSTRAINT uq_product_modifiers_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_orders_tenant_id') THEN
        ALTER TABLE orders ADD CONSTRAINT uq_orders_tenant_id UNIQUE (tenant_id, id);
    END IF;
    IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'uq_order_items_tenant_id') THEN
        ALTER TABLE order_items ADD CONSTRAINT uq_order_items_tenant_id UNIQUE (tenant_id, id);
    END IF;
END $$;

-- 2. Upgrade POS table FKs to composite (tenant_id, <fk>) ON DELETE RESTRICT.
ALTER TABLE cashier_shifts
    DROP CONSTRAINT IF EXISTS cashier_shifts_outlet_id_fkey;
ALTER TABLE cashier_shifts
    ADD CONSTRAINT cashier_shifts_outlet_id_fkey
        FOREIGN KEY (tenant_id, outlet_id) REFERENCES outlets (tenant_id, id) ON DELETE RESTRICT;

ALTER TABLE po_daily_quotas
    DROP CONSTRAINT IF EXISTS po_daily_quotas_outlet_id_fkey;
ALTER TABLE po_daily_quotas
    ADD CONSTRAINT po_daily_quotas_outlet_id_fkey
        FOREIGN KEY (tenant_id, outlet_id) REFERENCES outlets (tenant_id, id) ON DELETE RESTRICT;

ALTER TABLE pos_sync_receipts
    DROP CONSTRAINT IF EXISTS pos_sync_receipts_outlet_id_fkey;
ALTER TABLE pos_sync_receipts
    ADD CONSTRAINT pos_sync_receipts_outlet_id_fkey
        FOREIGN KEY (tenant_id, outlet_id) REFERENCES outlets (tenant_id, id) ON DELETE RESTRICT;

ALTER TABLE orders
    DROP CONSTRAINT IF EXISTS orders_outlet_id_fkey,
    DROP CONSTRAINT IF EXISTS orders_cashier_shift_id_fkey,
    DROP CONSTRAINT IF EXISTS orders_customer_id_fkey,
    DROP CONSTRAINT IF EXISTS orders_delivery_zone_id_fkey,
    DROP CONSTRAINT IF EXISTS orders_voided_order_id_fkey;
ALTER TABLE orders
    ADD CONSTRAINT orders_outlet_id_fkey
        FOREIGN KEY (tenant_id, outlet_id) REFERENCES outlets (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT orders_cashier_shift_id_fkey
        FOREIGN KEY (tenant_id, cashier_shift_id) REFERENCES cashier_shifts (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT orders_customer_id_fkey
        FOREIGN KEY (tenant_id, customer_id) REFERENCES tenant_customers (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT orders_delivery_zone_id_fkey
        FOREIGN KEY (tenant_id, delivery_zone_id) REFERENCES delivery_zones (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT orders_voided_order_id_fkey
        FOREIGN KEY (tenant_id, voided_order_id) REFERENCES orders (tenant_id, id) ON DELETE RESTRICT;

ALTER TABLE order_items
    DROP CONSTRAINT IF EXISTS order_items_order_id_fkey,
    DROP CONSTRAINT IF EXISTS order_items_product_variant_id_fkey;
ALTER TABLE order_items
    ADD CONSTRAINT order_items_order_id_fkey
        FOREIGN KEY (tenant_id, order_id) REFERENCES orders (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_items_product_variant_id_fkey
        FOREIGN KEY (tenant_id, product_variant_id) REFERENCES product_variants (tenant_id, id) ON DELETE RESTRICT;

ALTER TABLE order_item_modifiers
    DROP CONSTRAINT IF EXISTS order_item_modifiers_order_item_id_fkey,
    DROP CONSTRAINT IF EXISTS order_item_modifiers_product_modifier_id_fkey,
    DROP CONSTRAINT IF EXISTS order_item_modifiers_linked_inventory_item_id_fkey;
ALTER TABLE order_item_modifiers
    ADD CONSTRAINT order_item_modifiers_order_item_id_fkey
        FOREIGN KEY (tenant_id, order_item_id) REFERENCES order_items (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_item_modifiers_product_modifier_id_fkey
        FOREIGN KEY (tenant_id, product_modifier_id) REFERENCES product_modifiers (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_item_modifiers_linked_inventory_item_id_fkey
        FOREIGN KEY (tenant_id, linked_inventory_item_id) REFERENCES inventory_items (tenant_id, id) ON DELETE RESTRICT;

ALTER TABLE order_payments
    DROP CONSTRAINT IF EXISTS order_payments_order_id_fkey,
    DROP CONSTRAINT IF EXISTS order_payments_payment_method_id_fkey,
    DROP CONSTRAINT IF EXISTS order_payments_proof_asset_id_fkey;
ALTER TABLE order_payments
    ADD CONSTRAINT order_payments_order_id_fkey
        FOREIGN KEY (tenant_id, order_id) REFERENCES orders (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_payments_payment_method_id_fkey
        FOREIGN KEY (tenant_id, payment_method_id) REFERENCES payment_methods (tenant_id, id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_payments_proof_asset_id_fkey
        FOREIGN KEY (tenant_id, proof_asset_id) REFERENCES private_assets (tenant_id, id) ON DELETE RESTRICT;

-- 3. Add prep time, queue number, and estimated ready timestamp columns.
ALTER TABLE product_variants
    ADD COLUMN IF NOT EXISTS prep_time_minutes INT NOT NULL DEFAULT 0
        CHECK (prep_time_minutes >= 0);

ALTER TABLE orders
    ADD COLUMN IF NOT EXISTS queue_prefix VARCHAR(4),
    ADD COLUMN IF NOT EXISTS queue_no INT CHECK (queue_no IS NULL OR queue_no > 0),
    ADD COLUMN IF NOT EXISTS estimated_ready_at TIMESTAMPTZ;

-- 4. Atomic daily queue counter table per tenant + outlet + date + prefix.
CREATE TABLE IF NOT EXISTS outlet_daily_queue_counters (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants (id) ON DELETE RESTRICT,
    outlet_id UUID NOT NULL,
    queue_date DATE NOT NULL,
    prefix VARCHAR(4) NOT NULL,
    last_no INT NOT NULL DEFAULT 0 CHECK (last_no >= 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT fk_queue_counters_outlet
        FOREIGN KEY (tenant_id, outlet_id) REFERENCES outlets (tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT uq_outlet_daily_queue_counters
        UNIQUE (tenant_id, outlet_id, queue_date, prefix)
);

CREATE INDEX IF NOT EXISTS idx_queue_counters_tenant_outlet_date
    ON outlet_daily_queue_counters (tenant_id, outlet_id, queue_date);

CREATE INDEX IF NOT EXISTS idx_products_tenant_cat_active
    ON products (tenant_id, category_id, created_at DESC)
    WHERE deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_variants_tenant_barcode
    ON product_variants (tenant_id, barcode)
    WHERE deleted_at IS NULL AND barcode IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_orders_tenant_outlet_queue
    ON orders (tenant_id, outlet_id, created_at DESC)
    WHERE queue_no IS NOT NULL;

ALTER TABLE outlet_daily_queue_counters ENABLE ROW LEVEL SECURITY;
ALTER TABLE outlet_daily_queue_counters FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation ON outlet_daily_queue_counters;
CREATE POLICY tenant_isolation ON outlet_daily_queue_counters
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS public_queue_counters_rw ON outlet_daily_queue_counters;
CREATE POLICY public_queue_counters_rw ON outlet_daily_queue_counters
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

GRANT SELECT, INSERT, UPDATE ON outlet_daily_queue_counters
    TO craftelist_role_tenant, craftelist_role_public;

-- 5. Replace table-level SELECT on POS order tables for craftelist_role_public with strict
--    column-level SELECT excluding COGS/HPP/tracking_token_hash/provider_ref.
--    Note: INSERT and UPDATE stay enabled for guest checkout pricing updates (writes only).
REVOKE SELECT ON TABLE
    orders,
    order_items,
    order_item_modifiers,
    order_payments
FROM craftelist_role_public;

GRANT SELECT (
    id, tenant_id, outlet_id, customer_id, delivery_zone_id, delivery_address,
    notes, order_no, channel, order_type, fulfillment_type, status, pickup_date,
    reservation_expires_at, subtotal_amount, discount_amount, tax_amount,
    service_charge_amount, delivery_fee_amount, total_amount,
    deposit_liability_amount, paid_amount, queue_prefix, queue_no,
    estimated_ready_at, completed_at, created_at, updated_at
) ON orders TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, order_id, product_variant_id, sku_snapshot, name_snapshot,
    qty, po_quota_weight_snapshot, unit_price_snapshot, line_total, notes, created_at
) ON order_items TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, order_item_id, product_modifier_id, modifier_name_snapshot,
    price_delta_snapshot, linked_inventory_item_id, linked_qty_base,
    deduction_trigger_snapshot, stock_deducted_at, created_at
) ON order_item_modifiers TO craftelist_role_public;

GRANT SELECT (
    id, tenant_id, order_id, payment_method_id, payment_kind,
    verification_status, amount, proof_asset_id, paid_at, created_at
) ON order_payments TO craftelist_role_public;

-- Extend migration 0023 column-level grant on product_variants to expose prep_time_minutes.
GRANT SELECT (prep_time_minutes) ON product_variants TO craftelist_role_public;
