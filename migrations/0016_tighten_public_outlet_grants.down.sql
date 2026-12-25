-- 0016_tighten_public_outlet_grants.down.sql
-- Restore table-level SELECT grant on outlets for craftelist_role_public.

GRANT SELECT ON outlets TO craftelist_role_public;
