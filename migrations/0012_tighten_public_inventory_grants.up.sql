-- 0012_tighten_public_inventory_grants.up.sql
-- Restrict craftelist_role_public to least-privilege operations required by public checkout
-- (`deduct_fefo_in_tx`): SELECT/UPDATE on inventory_lots (no INSERT), INSERT-only on append-only
-- stock_movements (no SELECT/UPDATE).

REVOKE INSERT ON inventory_lots FROM craftelist_role_public;
REVOKE SELECT, UPDATE ON stock_movements FROM craftelist_role_public;

DROP POLICY IF EXISTS public_inventory_lots_rw ON inventory_lots;
DROP POLICY IF EXISTS public_stock_movements_rw ON stock_movements;

CREATE POLICY public_inventory_lots_sel ON inventory_lots
    FOR SELECT TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_inventory_lots_upd ON inventory_lots
    FOR UPDATE TO craftelist_role_public
    USING (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid)
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);

CREATE POLICY public_stock_movements_ins ON stock_movements
    FOR INSERT TO craftelist_role_public
    WITH CHECK (tenant_id = NULLIF(current_setting('app.public_tenant_id', true), '')::uuid);
