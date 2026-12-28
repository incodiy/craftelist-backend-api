-- Migration 0039 (DOWN): Restore 0037 public_directory_outlets_view without >0 published filter.

DROP VIEW IF EXISTS public_directory_outlets_view;
CREATE VIEW public_directory_outlets_view AS
SELECT
  o.id,
  o.tenant_id,
  t.slug AS tenant_slug,
  t.business_name AS tenant_name,
  o.name AS outlet_name,
  o.city,
  o.district,
  o.latitude,
  o.longitude,
  o.is_open,
  o.operating_hours_json,
  o.qr_token,
  t.tagline,
  t.brand_primary_color,
  logo_m.public_url AS logo_public_url,
  banner_m.public_url AS banner_public_url,
  (
    SELECT COUNT(*)::bigint
    FROM products p
    WHERE p.tenant_id = o.tenant_id
      AND p.is_published_storefront = TRUE
      AND p.deleted_at IS NULL
  ) AS published_products_count
FROM outlets o
JOIN tenants t ON t.id = o.tenant_id
LEFT JOIN public_media_assets logo_m
  ON logo_m.id = t.logo_asset_id AND logo_m.tenant_id = t.id
LEFT JOIN public_media_assets banner_m
  ON banner_m.id = t.hero_banner_asset_id AND banner_m.tenant_id = t.id
WHERE o.deleted_at IS NULL
  AND t.deleted_at IS NULL
  AND o.directory_opt_in = TRUE
  AND t.status = ANY (ARRAY['TRIAL'::tenant_status, 'ACTIVE'::tenant_status, 'GRACE_PERIOD'::tenant_status]);

GRANT SELECT ON public_directory_outlets_view TO craftelist_role_public;
