-- Migration 0029 (DOWN): Rollback note for Wave 4 Public Media Kinds
-- PostgreSQL 16 does not support dropping individual ENUM values without recreating the type.
-- Leaving unused enum values in place preserves rollback safety (same convention as migration 0018).
SELECT 1;
