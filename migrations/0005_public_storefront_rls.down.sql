-- 0005_public_storefront_rls.down.sql
-- Reverts 0005_public_storefront_rls.up.sql cleanly for UP -> DOWN -> UP verification.

DROP POLICY IF EXISTS public_inventory_lots_rw ON inventory_lots;
DROP POLICY IF EXISTS public_stock_movements_rw ON stock_movements;
DROP POLICY IF EXISTS public_private_assets_rw ON private_assets;
DROP POLICY IF EXISTS public_order_payments_rw ON order_payments;
DROP POLICY IF EXISTS public_order_item_modifiers_rw ON order_item_modifiers;
DROP POLICY IF EXISTS public_order_items_rw ON order_items;
DROP POLICY IF EXISTS public_orders_tracking_update ON orders;
DROP POLICY IF EXISTS public_orders_tracking_select ON orders;
DROP POLICY IF EXISTS public_orders_insert ON orders;
DROP POLICY IF EXISTS public_po_daily_quotas_rw ON po_daily_quotas;
DROP POLICY IF EXISTS public_tenant_customers_rw ON tenant_customers;
DROP POLICY IF EXISTS public_inventory_items_read ON inventory_items;
DROP POLICY IF EXISTS public_recipe_ingredients_read ON recipe_ingredients;
DROP POLICY IF EXISTS public_recipes_read ON recipes;
DROP POLICY IF EXISTS public_delivery_zones_read ON delivery_zones;
DROP POLICY IF EXISTS public_active_tenants_read ON tenants;

REVOKE SELECT, INSERT, UPDATE ON
    tenant_customers, po_daily_quotas, orders, order_items,
    order_item_modifiers, order_payments, private_assets,
    stock_movements, inventory_lots
    FROM craftelist_role_public;

REVOKE SELECT ON delivery_zones, recipes, recipe_ingredients, inventory_items
    FROM craftelist_role_public;

REVOKE SELECT (
    id, slug, business_name, timezone, status,
    white_label_enabled, tax_enabled, tax_rate_pct, service_charge_pct, deleted_at
) ON tenants FROM craftelist_role_public;
