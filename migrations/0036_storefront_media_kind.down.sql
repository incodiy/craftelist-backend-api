-- Migration 0036 (DOWN): Rollback note for STOREFRONT_BANNER enum value.
-- PostgreSQL 16 does not support dropping individual ENUM values cleanly without recreating the type.
-- Same safe retention convention as migrations 0018 and 0029.
SELECT 1;
