-- Migration 0039 (UP): Hide empty (0 published products) tenants from public_directory_outlets_view
-- so draft/unconfigured outlets never clutter the public Bakery Discovery Portal.

DROP VIEW IF EXISTS public_directory_outlets_view;
CREATE VIEW public_directory_outlets_view AS
WITH tenant_pub_counts AS (
  SELECT tenant_id, COUNT(*)::bigint AS published_products_count
  FROM products
  WHERE is_published_storefront = TRUE
    AND deleted_at IS NULL
  GROUP BY tenant_id
)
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
  c.published_products_count
FROM outlets o
JOIN tenants t ON t.id = o.tenant_id
JOIN tenant_pub_counts c ON c.tenant_id = t.id AND c.published_products_count > 0
LEFT JOIN public_media_assets logo_m
  ON logo_m.id = t.logo_asset_id AND logo_m.tenant_id = t.id
LEFT JOIN public_media_assets banner_m
  ON banner_m.id = t.hero_banner_asset_id AND banner_m.tenant_id = t.id
WHERE o.deleted_at IS NULL
  AND t.deleted_at IS NULL
  AND o.directory_opt_in = TRUE
  AND t.status = ANY (ARRAY['TRIAL'::tenant_status, 'ACTIVE'::tenant_status, 'GRACE_PERIOD'::tenant_status]);

GRANT SELECT ON public_directory_outlets_view TO craftelist_role_public;
