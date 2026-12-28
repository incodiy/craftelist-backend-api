-- Migration 0036 (UP): Storefront Banner Media Kind
-- Split from 0037 so PostgreSQL commits the new ENUM value before 0037 references it in RLS policies.

ALTER TYPE public_media_kind ADD VALUE IF NOT EXISTS 'STOREFRONT_BANNER';
