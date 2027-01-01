-- Enh-20 hotfix: allow public storefront role to filter out soft-deleted public media assets.
-- Strictly read-only column-level grant matching zero-trust public projection policy.
GRANT SELECT (deleted_at) ON public_media_assets TO craftelist_role_public;
