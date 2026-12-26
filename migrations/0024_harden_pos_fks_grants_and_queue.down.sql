-- Migration 0024 (DOWN): Revert POS composite FKs, column-level public grants,
-- prep_time_minutes, and outlet_daily_queue_counters.

REVOKE SELECT (prep_time_minutes) ON product_variants FROM craftelist_role_public;

REVOKE SELECT ON TABLE
    orders,
    order_items,
    order_item_modifiers,
    order_payments
FROM craftelist_role_public;

GRANT SELECT ON TABLE
    orders,
    order_items,
    order_item_modifiers,
    order_payments
TO craftelist_role_public;

DROP TABLE IF EXISTS outlet_daily_queue_counters;

DROP INDEX IF EXISTS idx_orders_tenant_outlet_queue;
DROP INDEX IF EXISTS idx_variants_tenant_barcode;
DROP INDEX IF EXISTS idx_products_tenant_cat_active;

ALTER TABLE orders
    DROP COLUMN IF EXISTS estimated_ready_at,
    DROP COLUMN IF EXISTS queue_no,
    DROP COLUMN IF EXISTS queue_prefix;

ALTER TABLE product_variants
    DROP COLUMN IF EXISTS prep_time_minutes;

ALTER TABLE order_payments
    DROP CONSTRAINT IF EXISTS order_payments_order_id_fkey,
    DROP CONSTRAINT IF EXISTS order_payments_payment_method_id_fkey,
    DROP CONSTRAINT IF EXISTS order_payments_proof_asset_id_fkey;
ALTER TABLE order_payments
    ADD CONSTRAINT order_payments_order_id_fkey
        FOREIGN KEY (order_id) REFERENCES orders (id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_payments_payment_method_id_fkey
        FOREIGN KEY (payment_method_id) REFERENCES payment_methods (id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_payments_proof_asset_id_fkey
        FOREIGN KEY (proof_asset_id) REFERENCES private_assets (id) ON DELETE RESTRICT;

ALTER TABLE order_item_modifiers
    DROP CONSTRAINT IF EXISTS order_item_modifiers_order_item_id_fkey,
    DROP CONSTRAINT IF EXISTS order_item_modifiers_product_modifier_id_fkey,
    DROP CONSTRAINT IF EXISTS order_item_modifiers_linked_inventory_item_id_fkey;
ALTER TABLE order_item_modifiers
    ADD CONSTRAINT order_item_modifiers_order_item_id_fkey
        FOREIGN KEY (order_item_id) REFERENCES order_items (id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_item_modifiers_product_modifier_id_fkey
        FOREIGN KEY (product_modifier_id) REFERENCES product_modifiers (id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_item_modifiers_linked_inventory_item_id_fkey
        FOREIGN KEY (linked_inventory_item_id) REFERENCES inventory_items (id) ON DELETE RESTRICT;

ALTER TABLE order_items
    DROP CONSTRAINT IF EXISTS order_items_order_id_fkey,
    DROP CONSTRAINT IF EXISTS order_items_product_variant_id_fkey;
ALTER TABLE order_items
    ADD CONSTRAINT order_items_order_id_fkey
        FOREIGN KEY (order_id) REFERENCES orders (id) ON DELETE RESTRICT,
    ADD CONSTRAINT order_items_product_variant_id_fkey
        FOREIGN KEY (product_variant_id) REFERENCES product_variants (id) ON DELETE RESTRICT;

ALTER TABLE orders
    DROP CONSTRAINT IF EXISTS orders_outlet_id_fkey,
    DROP CONSTRAINT IF EXISTS orders_cashier_shift_id_fkey,
    DROP CONSTRAINT IF EXISTS orders_customer_id_fkey,
    DROP CONSTRAINT IF EXISTS orders_delivery_zone_id_fkey,
    DROP CONSTRAINT IF EXISTS orders_voided_order_id_fkey;
ALTER TABLE orders
    ADD CONSTRAINT orders_outlet_id_fkey
        FOREIGN KEY (outlet_id) REFERENCES outlets (id) ON DELETE RESTRICT,
    ADD CONSTRAINT orders_cashier_shift_id_fkey
        FOREIGN KEY (cashier_shift_id) REFERENCES cashier_shifts (id) ON DELETE RESTRICT,
    ADD CONSTRAINT orders_customer_id_fkey
        FOREIGN KEY (customer_id) REFERENCES tenant_customers (id) ON DELETE RESTRICT,
    ADD CONSTRAINT orders_delivery_zone_id_fkey
        FOREIGN KEY (delivery_zone_id) REFERENCES delivery_zones (id) ON DELETE RESTRICT,
    ADD CONSTRAINT orders_voided_order_id_fkey
        FOREIGN KEY (voided_order_id) REFERENCES orders (id) ON DELETE RESTRICT;

ALTER TABLE pos_sync_receipts
    DROP CONSTRAINT IF EXISTS pos_sync_receipts_outlet_id_fkey;
ALTER TABLE pos_sync_receipts
    ADD CONSTRAINT pos_sync_receipts_outlet_id_fkey
        FOREIGN KEY (outlet_id) REFERENCES outlets (id) ON DELETE RESTRICT;

ALTER TABLE po_daily_quotas
    DROP CONSTRAINT IF EXISTS po_daily_quotas_outlet_id_fkey;
ALTER TABLE po_daily_quotas
    ADD CONSTRAINT po_daily_quotas_outlet_id_fkey
        FOREIGN KEY (outlet_id) REFERENCES outlets (id) ON DELETE RESTRICT;

ALTER TABLE cashier_shifts
    DROP CONSTRAINT IF EXISTS cashier_shifts_outlet_id_fkey;
ALTER TABLE cashier_shifts
    ADD CONSTRAINT cashier_shifts_outlet_id_fkey
        FOREIGN KEY (outlet_id) REFERENCES outlets (id) ON DELETE RESTRICT;

ALTER TABLE order_items DROP CONSTRAINT IF EXISTS uq_order_items_tenant_id;
ALTER TABLE orders DROP CONSTRAINT IF EXISTS uq_orders_tenant_id;
ALTER TABLE product_modifiers DROP CONSTRAINT IF EXISTS uq_product_modifiers_tenant_id;
ALTER TABLE product_variants DROP CONSTRAINT IF EXISTS uq_product_variants_tenant_id;
ALTER TABLE private_assets DROP CONSTRAINT IF EXISTS uq_private_assets_tenant_id;
ALTER TABLE payment_methods DROP CONSTRAINT IF EXISTS uq_payment_methods_tenant_id;
ALTER TABLE delivery_zones DROP CONSTRAINT IF EXISTS uq_delivery_zones_tenant_id;
ALTER TABLE tenant_customers DROP CONSTRAINT IF EXISTS uq_tenant_customers_tenant_id;
ALTER TABLE cashier_shifts DROP CONSTRAINT IF EXISTS uq_cashier_shifts_tenant_id;
