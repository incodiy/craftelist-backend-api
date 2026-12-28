-- Migration 0037 (DOWN): Revert Storefront Branding, Outlet WhatsApp & Public RLS Additions

DROP POLICY IF EXISTS public_opt_in_products_count_read ON products;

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
  o.qr_token
FROM outlets o
JOIN tenants t ON t.id = o.tenant_id
WHERE o.deleted_at IS NULL
  AND t.deleted_at IS NULL
  AND o.directory_opt_in = TRUE
  AND t.status = ANY (ARRAY['TRIAL'::tenant_status, 'ACTIVE'::tenant_status, 'GRACE_PERIOD'::tenant_status]);

GRANT SELECT ON public_directory_outlets_view TO craftelist_role_public;

DROP POLICY IF EXISTS public_opt_in_media_read ON public_media_assets;
DROP POLICY IF EXISTS public_categories_read ON categories;
REVOKE SELECT (id, tenant_id, name, category_scope, deleted_at) ON categories FROM craftelist_role_public;

REVOKE SELECT (whatsapp_number) ON outlets FROM craftelist_role_public;
ALTER TABLE outlets DROP COLUMN IF EXISTS whatsapp_number;

REVOKE SELECT (
  tagline,
  story_html,
  brand_primary_color,
  display_font_key,
  hero_banner_asset_id,
  whatsapp_number,
  instagram_handle
) ON tenants FROM craftelist_role_public;

DROP INDEX IF EXISTS idx_tenants_hero_banner_asset_id;
ALTER TABLE tenants
  DROP CONSTRAINT IF EXISTS chk_tenants_display_font_key,
  DROP CONSTRAINT IF EXISTS chk_tenants_brand_primary_color,
  DROP COLUMN IF EXISTS instagram_handle,
  DROP COLUMN IF EXISTS whatsapp_number,
  DROP COLUMN IF EXISTS hero_banner_asset_id,
  DROP COLUMN IF EXISTS display_font_key,
  DROP COLUMN IF EXISTS brand_primary_color,
  DROP COLUMN IF EXISTS story_html,
  DROP COLUMN IF EXISTS tagline;
