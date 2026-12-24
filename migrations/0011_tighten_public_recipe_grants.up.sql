-- 0011_tighten_public_recipe_grants.up.sql
-- Restrict craftelist_role_public to explicit non-sensitive column-level SELECT grants
-- on recipes, recipe_ingredients, and inventory_items (excludes HPP costs & overhead/profit margins).

REVOKE SELECT ON recipes, recipe_ingredients, inventory_items FROM craftelist_role_public;

GRANT SELECT (
    id,
    tenant_id,
    output_inventory_item_id,
    name,
    version,
    is_active,
    base_recipe_multiplier,
    expected_yield_qty,
    created_at,
    updated_at,
    deleted_at
) ON recipes TO craftelist_role_public;

GRANT SELECT (
    id,
    tenant_id,
    recipe_id,
    inventory_item_id,
    qty_per_base_recipe,
    scales_with_yield,
    is_packaging,
    substitution_group,
    created_at,
    updated_at,
    deleted_at
) ON recipe_ingredients TO craftelist_role_public;

GRANT SELECT (
    id,
    tenant_id,
    sku_code,
    name,
    item_type,
    category_id,
    base_unit_id,
    purchase_unit_id,
    pack_size_base_qty,
    min_stock_alert,
    default_shelf_life_days,
    default_storage_location_id,
    substitution_group,
    created_at,
    updated_at,
    deleted_at
) ON inventory_items TO craftelist_role_public;
