-- 0011_tighten_public_recipe_grants.down.sql
-- Restore table-level SELECT grants from 0005_public_storefront_rls.up.sql.

REVOKE SELECT ON recipes, recipe_ingredients, inventory_items FROM craftelist_role_public;
GRANT SELECT ON recipes, recipe_ingredients, inventory_items TO craftelist_role_public;
