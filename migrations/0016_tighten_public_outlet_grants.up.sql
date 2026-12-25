-- 0016_tighten_public_outlet_grants.up.sql
-- Restrict craftelist_role_public on outlets to explicit column-level SELECT grants,
-- excluding internal operational columns (production_source_warehouse_id, strict_po_material_check, updated_at).

REVOKE SELECT ON outlets FROM craftelist_role_public;

GRANT SELECT (
    id,
    tenant_id,
    code,
    name,
    address,
    city,
    district,
    latitude,
    longitude,
    is_open,
    operating_hours_json,
    directory_opt_in,
    daily_po_quota,
    po_cutoff_time,
    po_reservation_ttl_minutes,
    qr_token,
    created_at,
    deleted_at
) ON outlets TO craftelist_role_public;
