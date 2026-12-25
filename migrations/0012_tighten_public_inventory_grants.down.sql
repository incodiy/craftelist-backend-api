-- 0012_tighten_public_inventory_grants.down.sql
-- Restore grants and FOR ALL policies from 0005_public_storefront_rls.up.sql.

DROP POLICY IF EXISTS public_inventory_lots_sel ON inventory_lots;
DROP POLICY IF EXISTS public_inventory_lots_upd ON inventory_lots;
DROP POLICY IF EXISTS public_stock_movements_ins ON stock_movements;

GRANT SELECT, INSERT, UPDATE ON inventory_lots, stock_movements TO craftelist_role_public;

CREATE POLICY public_inventory_lots_rw ON inventory_lots
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_stock_movements_rw ON stock_movements
    FOR ALL TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);
