-- Migration 0018 (DOWN): Rollback data_export_jobs (PRD-F-26)
-- Note: PostgreSQL does not support dropping a single ENUM value from
-- private_asset_kind ('EXPORT_FILE') without recreating the type; leaving
-- the unused enum value in place preserves backward safety for rollback drills.

REVOKE ALL ON TABLE data_export_jobs FROM craftelist_role_tenant;
DROP POLICY IF EXISTS tenant_isolation ON data_export_jobs;
DROP TABLE IF EXISTS data_export_jobs;
DROP TYPE IF EXISTS export_job_status;
DROP TYPE IF EXISTS export_file_format;
DROP TYPE IF EXISTS export_report_type;
