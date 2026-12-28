-- Migration 0038 (UP): Tighten opt-in discovery RLS policies so tenant-scoped storefront
-- requests (`app.public_tenant_id` set) NEVER see rows from other opt-in tenants.

DROP POLICY IF EXISTS public_opt_in_media_read ON public_media_assets;
CREATE POLICY public_opt_in_media_read ON public_media_assets
  FOR SELECT
  TO craftelist_role_public
  USING (
    NULLIF(current_setting('app.public_tenant_id', true), '') IS NULL
    AND media_kind IN ('TENANT_LOGO'::public_media_kind, 'STOREFRONT_BANNER'::public_media_kind)
    AND EXISTS (
      SELECT 1
      FROM outlets o
      WHERE o.tenant_id = public_media_assets.tenant_id
        AND o.directory_opt_in = TRUE
        AND o.deleted_at IS NULL
    )
  );

DROP POLICY IF EXISTS public_opt_in_products_count_read ON products;
CREATE POLICY public_opt_in_products_count_read ON products
  FOR SELECT
  TO craftelist_role_public
  USING (
    NULLIF(current_setting('app.public_tenant_id', true), '') IS NULL
    AND deleted_at IS NULL
    AND is_published_storefront = TRUE
    AND EXISTS (
      SELECT 1
      FROM outlets o
      WHERE o.tenant_id = products.tenant_id
        AND o.directory_opt_in = TRUE
        AND o.deleted_at IS NULL
    )
  );
