-- Migration 0029 (UP): Wave 4 Public Media Kinds (Cavadia v6 Full Adoption)
-- Extends public_media_kind with BRAND_VIDEO, BRAND_AUDIO, BRAND_DOCUMENT, and VECTOR_SVG.
-- All uploads remain tenant-scoped with forced RLS and strict MIME + XSS/SSRF guards.

ALTER TYPE public_media_kind ADD VALUE IF NOT EXISTS 'BRAND_VIDEO';
ALTER TYPE public_media_kind ADD VALUE IF NOT EXISTS 'BRAND_AUDIO';
ALTER TYPE public_media_kind ADD VALUE IF NOT EXISTS 'BRAND_DOCUMENT';
ALTER TYPE public_media_kind ADD VALUE IF NOT EXISTS 'VECTOR_SVG';
