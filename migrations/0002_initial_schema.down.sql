-- 0002_initial_schema.down.sql
-- Clean rollback of all 60 Craftelist tables in reverse dependency order.

-- Domain 8
DROP TABLE IF EXISTS security_audit_logs;
DROP TABLE IF EXISTS data_import_jobs;
DROP TABLE IF EXISTS notification_logs;

-- Domain 7
DROP TABLE IF EXISTS promotions;
DROP TABLE IF EXISTS capex_assets;
DROP TABLE IF EXISTS cash_ledger_entries;

-- Domain 6 & Domain 5 (Part B)
DROP TABLE IF EXISTS pos_sync_receipts;
DROP TABLE IF EXISTS order_payments;
DROP TABLE IF EXISTS order_item_modifiers;
DROP TABLE IF EXISTS production_batch_orders;
DROP TABLE IF EXISTS order_items;
DROP TABLE IF EXISTS orders;
DROP TABLE IF EXISTS po_daily_quotas;
DROP TABLE IF EXISTS cashier_shifts;

-- Domain 5 (Part A)
DROP TABLE IF EXISTS stock_transfer_items;
DROP TABLE IF EXISTS stock_transfers;
DROP TABLE IF EXISTS stock_opname_lines;
DROP TABLE IF EXISTS stock_opnames;
DROP TABLE IF EXISTS lot_write_offs;
DROP TABLE IF EXISTS production_batches;
DROP TABLE IF EXISTS stock_movements;
DROP TABLE IF EXISTS inventory_lots;
DROP TABLE IF EXISTS supplier_payments;
DROP TABLE IF EXISTS purchase_order_items;
DROP TABLE IF EXISTS purchase_orders;

-- Domain 4
DROP TABLE IF EXISTS recipe_ingredients;
DROP TABLE IF EXISTS recipes;
DROP TABLE IF EXISTS product_modifier_group_links;
DROP TABLE IF EXISTS product_modifiers;
DROP TABLE IF EXISTS modifier_groups;
DROP TABLE IF EXISTS product_variants;
DROP TABLE IF EXISTS products;
DROP TABLE IF EXISTS inventory_items;

-- Domain 3 (break circular FK first)
ALTER TABLE IF EXISTS outlets DROP CONSTRAINT IF EXISTS fk_outlets_prod_source_warehouse;
DROP TABLE IF EXISTS delivery_zones;
DROP TABLE IF EXISTS expense_categories;
DROP TABLE IF EXISTS tenant_payment_gateway_configs;
DROP TABLE IF EXISTS payment_methods;
DROP TABLE IF EXISTS waste_reasons;
DROP TABLE IF EXISTS suppliers;
DROP TABLE IF EXISTS unit_conversions;
DROP TABLE IF EXISTS units;
DROP TABLE IF EXISTS categories;
DROP TABLE IF EXISTS storage_locations;
DROP TABLE IF EXISTS warehouses;

-- Domain 2 & Domain 1
DROP TABLE IF EXISTS tenant_customers;
DROP TABLE IF EXISTS customer_saved_tenants;
DROP TABLE IF EXISTS privacy_requests;
DROP TABLE IF EXISTS privacy_consents;
DROP TABLE IF EXISTS private_assets;
DROP TABLE IF EXISTS public_media_assets;
DROP TABLE IF EXISTS outlet_member_assignments;
DROP TABLE IF EXISTS tenant_memberships;
DROP TABLE IF EXISTS outlets;
DROP TABLE IF EXISTS subscription_invoices;
DROP TABLE IF EXISTS tenant_subscriptions;
DROP TABLE IF EXISTS tenants;
DROP TABLE IF EXISTS refresh_tokens;
DROP TABLE IF EXISTS user_device_tokens;
DROP TABLE IF EXISTS users;
DROP TABLE IF EXISTS subscription_plans;
