-- Revert Enh-20 public_media_assets.deleted_at read grant.
REVOKE SELECT (deleted_at) ON public_media_assets FROM craftelist_role_public;
