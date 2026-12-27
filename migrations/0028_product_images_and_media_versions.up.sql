-- 0028_product_images_and_media_versions.up.sql
-- Craftelist PostgreSQL 16 — Multi-image product gallery & public media asset versioning
-- (Cavadia Wave 3). Append-only migration (Invariant #5, #6, #7).

CREATE TABLE IF NOT EXISTS product_images (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    product_id UUID NOT NULL,
    media_asset_id UUID NOT NULL,
    sort_order INT NOT NULL DEFAULT 0 CHECK (sort_order >= 0),
    is_primary BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_product_images_pair UNIQUE (tenant_id, product_id, media_asset_id),
    CONSTRAINT fk_product_images_product
        FOREIGN KEY (tenant_id, product_id) REFERENCES products (tenant_id, id) ON DELETE RESTRICT,
    CONSTRAINT fk_product_images_media
        FOREIGN KEY (tenant_id, media_asset_id) REFERENCES public_media_assets (tenant_id, id) ON DELETE RESTRICT
);

CREATE INDEX IF NOT EXISTS idx_product_images_product
    ON product_images (tenant_id, product_id, is_primary DESC, sort_order ASC);

CREATE INDEX IF NOT EXISTS idx_product_images_media
    ON product_images (tenant_id, media_asset_id);

CREATE TABLE IF NOT EXISTS public_media_asset_versions (
    id UUID PRIMARY KEY,
    tenant_id UUID NOT NULL REFERENCES tenants(id) ON DELETE RESTRICT,
    media_asset_id UUID NOT NULL,
    version_no INT NOT NULL CHECK (version_no >= 1),
    object_key VARCHAR(512) NOT NULL,
    public_url TEXT NOT NULL,
    mime_type VARCHAR(120) NULL,
    size_bytes BIGINT NULL CHECK (size_bytes >= 0),
    sha256_hex CHAR(64) NULL,
    changelog VARCHAR(300) NULL,
    created_by_user_id UUID NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT uq_media_versions_number UNIQUE (media_asset_id, version_no),
    CONSTRAINT fk_media_versions_asset
        FOREIGN KEY (tenant_id, media_asset_id) REFERENCES public_media_assets (tenant_id, id) ON DELETE RESTRICT
);

CREATE INDEX IF NOT EXISTS idx_media_versions_asset
    ON public_media_asset_versions (tenant_id, media_asset_id, version_no DESC);

-- Enable & force RLS on both tables (Invariant #7)
ALTER TABLE product_images ENABLE ROW LEVEL SECURITY;
ALTER TABLE product_images FORCE ROW LEVEL SECURITY;
ALTER TABLE public_media_asset_versions ENABLE ROW LEVEL SECURITY;
ALTER TABLE public_media_asset_versions FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation_product_images ON product_images;
CREATE POLICY tenant_isolation_product_images ON product_images
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS public_read_product_images ON product_images;
CREATE POLICY public_read_product_images ON product_images
    FOR SELECT TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

DROP POLICY IF EXISTS tenant_isolation_media_versions ON public_media_asset_versions;
CREATE POLICY tenant_isolation_media_versions ON public_media_asset_versions
    FOR ALL TO craftelist_role_tenant
    USING (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.current_tenant_id', true), '')::uuid);

GRANT SELECT, INSERT, UPDATE, DELETE ON product_images TO craftelist_role_tenant;
GRANT SELECT, INSERT, UPDATE, DELETE ON public_media_asset_versions TO craftelist_role_tenant;

-- Public storefront column-level SELECT on product_images (no internal user/version leak)
GRANT SELECT (id, tenant_id, product_id, media_asset_id, sort_order, is_primary, created_at)
    ON product_images TO craftelist_role_public;
