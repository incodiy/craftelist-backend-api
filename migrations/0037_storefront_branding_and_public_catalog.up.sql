-- Migration 0037 (UP): Storefront Branding, Outlet WhatsApp, Public Category & Opt-In Media RLS
-- Append-only, strict column-level GRANT SELECT for craftelist_role_public (zero HPP/cost/PII leak).

ALTER TABLE tenants
  ADD COLUMN IF NOT EXISTS tagline VARCHAR(180),
  ADD COLUMN IF NOT EXISTS story_html TEXT,
  ADD COLUMN IF NOT EXISTS brand_primary_color VARCHAR(7),
  ADD COLUMN IF NOT EXISTS display_font_key VARCHAR(40),
  ADD COLUMN IF NOT EXISTS hero_banner_asset_id UUID REFERENCES public_media_assets(id) ON DELETE RESTRICT,
  ADD COLUMN IF NOT EXISTS whatsapp_number VARCHAR(30),
  ADD COLUMN IF NOT EXISTS instagram_handle VARCHAR(64);

ALTER TABLE tenants
  DROP CONSTRAINT IF EXISTS chk_tenants_brand_primary_color,
  ADD CONSTRAINT chk_tenants_brand_primary_color
    CHECK (brand_primary_color IS NULL OR brand_primary_color ~ '^#[0-9A-Fa-f]{6}$'),
  DROP CONSTRAINT IF EXISTS chk_tenants_display_font_key,
  ADD CONSTRAINT chk_tenants_display_font_key
    CHECK (display_font_key IS NULL OR display_font_key IN ('PLUS_JAKARTA', 'PLAYFAIR', 'FRAUNCES', 'LORA', 'DM_SERIF'));

CREATE INDEX IF NOT EXISTS idx_tenants_hero_banner_asset_id
  ON tenants (hero_banner_asset_id)
  WHERE hero_banner_asset_id IS NOT NULL;

ALTER TABLE outlets
  ADD COLUMN IF NOT EXISTS whatsapp_number VARCHAR(30);

-- Column-level SELECT grants for craftelist_role_public (never grant cost/HPP/secret columns)
GRANT SELECT (
  tagline,
  story_html,
  brand_primary_color,
  display_font_key,
  hero_banner_asset_id,
  whatsapp_number,
  instagram_handle
) ON tenants TO craftelist_role_public;

GRANT SELECT (whatsapp_number) ON outlets TO craftelist_role_public;

GRANT SELECT (id, tenant_id, name, category_scope, deleted_at) ON categories TO craftelist_role_public;

DROP POLICY IF EXISTS public_categories_read ON categories;
CREATE POLICY public_categories_read ON categories
  FOR SELECT
  TO craftelist_role_public
  USING (
    deleted_at IS NULL
    AND category_scope = 'PRODUCT'::category_scope
    AND tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid
  );

-- Allow public discovery portal (where app.public_tenant_id may be unset) to read ONLY
-- TENANT_LOGO & STOREFRONT_BANNER assets belonging to tenants that opted at least 1 outlet in.
DROP POLICY IF EXISTS public_opt_in_media_read ON public_media_assets;
CREATE POLICY public_opt_in_media_read ON public_media_assets
  FOR SELECT
  TO craftelist_role_public
  USING (
    media_kind IN ('TENANT_LOGO'::public_media_kind, 'STOREFRONT_BANNER'::public_media_kind)
    AND EXISTS (
      SELECT 1
      FROM outlets o
      WHERE o.tenant_id = public_media_assets.tenant_id
        AND o.directory_opt_in = TRUE
        AND o.deleted_at IS NULL
    )
  );

-- Enrich public_directory_outlets_view for the root Discovery Portal (opt-in tenants ONLY).
-- Drop & recreate safely to support appended columns in PostgreSQL.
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

-- Allow opt-in product counts inside the discovery view (only published products of opt-in tenants)
DROP POLICY IF EXISTS public_opt_in_products_count_read ON products;
CREATE POLICY public_opt_in_products_count_read ON products
  FOR SELECT
  TO craftelist_role_public
  USING (
    deleted_at IS NULL
    AND is_published_storefront = TRUE
    AND EXISTS (
      SELECT 1
      FROM outlets o
      WHERE o.tenant_id = products.tenant_id
        AND o.directory_opt_in = TRUE
        AND o.deleted_at IS NULL
    )
  );
