-- 0017_tighten_public_master_grants.up.sql
-- Restrict craftelist_role_public on payment_methods and delivery_zones to explicit
-- column-level SELECT grants needed by public storefront and checkout (ADR-016).

REVOKE SELECT ON payment_methods, delivery_zones FROM craftelist_role_public;

GRANT SELECT (
    id,
    tenant_id,
    code,
    name,
    channel_type,
    requires_manual_verification,
    account_number,
    account_holder,
    static_qris_asset_id,
    is_active,
    created_at,
    deleted_at
) ON payment_methods TO craftelist_role_public;

GRANT SELECT (
    id,
    tenant_id,
    outlet_id,
    name,
    max_distance_km,
    flat_fee,
    is_active,
    deleted_at
) ON delivery_zones TO craftelist_role_public;
