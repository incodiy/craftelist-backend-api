use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use rand::rngs::OsRng;
use rand::RngCore;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

pub const VALID_PTKP_STATUSES: &[&str] = &[
    "TK/0", "TK/1", "TK/2", "TK/3", "K/0", "K/1", "K/2", "K/3",
];
pub const VALID_EMPLOYEE_STATUSES: &[&str] = &["ACTIVE", "RESIGNED", "INACTIVE"];
pub const MAX_PIN_FAILURES: i32 = 5;
pub const PIN_LOCKOUT_MINUTES: i64 = 15;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DepartmentDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpsertDepartmentRequest {
    pub code: String,
    pub name: String,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JobPositionDto {
    pub id: Uuid,
    pub department_id: Uuid,
    pub department_name: Option<String>,
    pub code: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpsertJobPositionRequest {
    pub department_id: Uuid,
    pub code: String,
    pub name: String,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkShiftTemplateDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub start_time: String,
    pub end_time: String,
    pub crosses_midnight: bool,
    pub grace_minutes_late: i32,
    pub break_minutes: i32,
    pub is_active: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpsertWorkShiftTemplateRequest {
    pub code: String,
    pub name: String,
    pub start_time: NaiveTime,
    pub end_time: NaiveTime,
    #[serde(default)]
    pub crosses_midnight: bool,
    #[serde(default)]
    pub grace_minutes_late: i32,
    #[serde(default)]
    pub break_minutes: i32,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PublicHolidayDto {
    pub id: Uuid,
    pub tenant_id: Option<Uuid>,
    pub holiday_date: NaiveDate,
    pub name: String,
    pub is_national: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreatePublicHolidayRequest {
    pub holiday_date: NaiveDate,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EmployeeDto {
    pub id: Uuid,
    pub user_id: Option<Uuid>,
    pub home_outlet_id: Option<Uuid>,
    pub cost_center_outlet_id: Option<Uuid>,
    pub department_id: Uuid,
    pub department_name: Option<String>,
    pub job_position_id: Uuid,
    pub job_position_name: Option<String>,
    pub employee_code: String,
    pub full_name: String,
    pub employment_status: String,
    pub joined_date: NaiveDate,
    pub resigned_date: Option<NaiveDate>,
    pub ptkp_status: String,
    #[schema(value_type = String)]
    pub base_salary: Decimal,
    pub nik_hint: Option<String>,
    pub npwp_hint: Option<String>,
    pub bank_account_hint: Option<String>,
    pub has_kiosk_pin: bool,
    pub has_kiosk_qr: bool,
    pub pin_locked_until: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateEmployeeRequest {
    pub user_id: Option<Uuid>,
    pub home_outlet_id: Option<Uuid>,
    pub cost_center_outlet_id: Option<Uuid>,
    pub department_id: Uuid,
    pub job_position_id: Uuid,
    pub employee_code: String,
    pub full_name: String,
    pub employment_status: Option<String>,
    pub joined_date: NaiveDate,
    pub ptkp_status: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub base_salary: Option<Decimal>,
    pub nik: Option<String>,
    pub npwp: Option<String>,
    pub bank_account: Option<String>,
    pub kiosk_pin: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateEmployeeRequest {
    pub home_outlet_id: Option<Uuid>,
    pub clear_home_outlet: Option<bool>,
    pub cost_center_outlet_id: Option<Uuid>,
    pub clear_cost_center_outlet: Option<bool>,
    pub department_id: Option<Uuid>,
    pub job_position_id: Option<Uuid>,
    pub full_name: Option<String>,
    pub employment_status: Option<String>,
    pub resigned_date: Option<NaiveDate>,
    pub ptkp_status: Option<String>,
    #[schema(value_type = Option<String>)]
    pub base_salary: Option<Decimal>,
    pub nik: Option<String>,
    pub npwp: Option<String>,
    pub bank_account: Option<String>,
    pub kiosk_pin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct KioskDeviceDto {
    pub id: Uuid,
    pub outlet_id: Uuid,
    pub outlet_name: Option<String>,
    pub device_name: String,
    pub last_seen_at: Option<DateTime<Utc>>,
    pub is_active: bool,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct KioskDeviceCreatedDto {
    pub device: KioskDeviceDto,
    pub kiosk_token_once: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateKioskDeviceRequest {
    pub outlet_id: Uuid,
    pub device_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EmployeeScheduleDto {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_code: String,
    pub employee_name: String,
    pub outlet_id: Uuid,
    pub shift_template_id: Uuid,
    pub shift_name: String,
    pub start_time: String,
    pub end_time: String,
    pub crosses_midnight: bool,
    pub work_date: NaiveDate,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpsertEmployeeScheduleRequest {
    pub employee_id: Uuid,
    pub outlet_id: Uuid,
    pub shift_template_id: Uuid,
    pub work_date: NaiveDate,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AttendanceLogDto {
    pub id: Uuid,
    pub employee_id: Uuid,
    pub employee_code: String,
    pub employee_name: String,
    pub scheduled_outlet_id: Option<Uuid>,
    pub actual_clock_in_outlet_id: Option<Uuid>,
    pub shift_work_date: NaiveDate,
    pub clock_in_at: Option<DateTime<Utc>>,
    pub clock_out_at: Option<DateTime<Utc>>,
    pub source: String,
    pub selfie_asset_id: Option<Uuid>,
    pub missing_clockout: bool,
    pub late_minutes: i32,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct KioskScheduleEntryDto {
    pub employee_id: Uuid,
    pub employee_code: String,
    pub full_name: String,
    pub shift_name: String,
    pub start_time: String,
    pub end_time: String,
    pub crosses_midnight: bool,
    pub work_date: NaiveDate,
    pub already_clocked_in: bool,
    pub already_clocked_out: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct KioskClockRequest {
    pub employee_id: Uuid,
    pub action: String,
    pub auth_method: String,
    pub pin_or_qr: String,
    pub selfie_asset_id: Uuid,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct KioskClockResultDto {
    pub attendance_log_id: Uuid,
    pub action: String,
    pub shift_work_date: NaiveDate,
    pub late_minutes: i32,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EmployeeQrTokenDto {
    pub employee_id: Uuid,
    pub qr_token_once: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ManualAttendanceRequest {
    pub employee_id: Uuid,
    pub outlet_id: Uuid,
    pub shift_work_date: NaiveDate,
    pub clock_in_at: Option<DateTime<Utc>>,
    pub clock_out_at: Option<DateTime<Utc>>,
    pub missing_clockout: Option<bool>,
    pub late_minutes: Option<i32>,
    pub notes: Option<String>,
}

pub fn sha256_hex(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn generate_opaque_token(prefix: &str) -> String {
    let mut bytes = [0u8; 24];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}_{}", hex::encode(bytes))
}

pub fn validate_ptkp(raw: &str) -> AppResult<String> {
    let norm = raw.trim().to_ascii_uppercase();
    if !VALID_PTKP_STATUSES.contains(&norm.as_str()) {
        return Err(AppError::validation(
            "ptkp_status",
            "Status PTKP tidak valid (gunakan TK/0..TK/3 atau K/0..K/3)",
        ));
    }
    Ok(norm)
}

pub fn validate_employee_status(raw: &str) -> AppResult<String> {
    let norm = raw.trim().to_ascii_uppercase();
    if !VALID_EMPLOYEE_STATUSES.contains(&norm.as_str()) {
        return Err(AppError::validation(
            "employment_status",
            "Status karyawan harus ACTIVE, RESIGNED, atau INACTIVE",
        ));
    }
    Ok(norm)
}

pub fn map_hr_db_err(err: sqlx::Error) -> AppError {
    if let sqlx::Error::Database(ref db) = err {
        match db.code().as_deref() {
            Some("23505") => {
                return AppError::Conflict("Kode atau data HR sudah terdaftar".to_owned());
            }
            Some("23503") => {
                return AppError::validation(
                    "reference",
                    "Referensi outlet, departemen, jabatan, shift, atau aset tidak valid",
                );
            }
            Some("22P02") => {
                return AppError::validation("input", "Format data HR tidak valid");
            }
            _ => {}
        }
    }
    AppError::Database(err)
}

/// Idempotently marks that the tenant has persisted HR LITE historical records (`ADR-022`).
pub async fn mark_hr_lite_usage_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO tenant_module_usage (tenant_id, module_code, tier_level, has_historical_data) \
         VALUES ($1, 'hr', 'LITE'::module_usage_tier, TRUE) \
         ON CONFLICT (tenant_id, module_code, tier_level) DO NOTHING",
    )
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(())
}
