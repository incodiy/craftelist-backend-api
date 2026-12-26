-- 0017_tighten_public_master_grants.down.sql
-- Restore table-level SELECT grants on payment_methods and delivery_zones.

GRANT SELECT ON payment_methods, delivery_zones TO craftelist_role_public;
