use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

pub const ALLOWED_TIMEZONES: &[&str] = &[
    "Asia/Jakarta",
    "Asia/Makassar",
    "Asia/Jayapura",
    "Asia/Singapore",
    "Asia/Kuala_Lumpur",
    "Asia/Bangkok",
    "UTC",
];

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TenantProfileDto {
    pub id: Uuid,
    pub slug: String,
    pub business_name: String,
    pub timezone: String,
    pub tax_enabled: bool,
    pub tax_rate_pct: String,
    pub service_charge_pct: String,
    pub status: String,
    pub white_label_enabled: bool,
    pub logo_asset_id: Option<Uuid>,
    pub logo_public_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateTenantProfileRequest {
    pub business_name: Option<String>,
    pub timezone: Option<String>,
    pub tax_enabled: Option<bool>,
    #[schema(value_type = Option<String>)]
    pub tax_rate_pct: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub service_charge_pct: Option<Decimal>,
    pub logo_asset_id: Option<Uuid>,
    #[serde(default)]
    pub clear_logo: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutletDto {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub code: String,
    pub name: String,
    pub address: String,
    pub city: String,
    pub latitude: Option<String>,
    pub longitude: Option<String>,
    pub is_open: bool,
    pub directory_opt_in: bool,
    pub qr_token: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateOutletRequest {
    pub code: String,
    pub name: String,
    pub address: String,
    pub city: String,
    #[schema(value_type = Option<String>)]
    pub latitude: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub longitude: Option<Decimal>,
    pub directory_opt_in: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateOutletStatusRequest {
    pub is_open: bool,
}

pub fn validate_coordinates(lat: Option<Decimal>, lng: Option<Decimal>) -> AppResult<()> {
    if let Some(la) = lat {
        if la < Decimal::from(-90) || la > Decimal::from(90) {
            return Err(AppError::validation(
                "latitude",
                "Latitude harus di antara -90 dan 90",
            ));
        }
    }
    if let Some(lo) = lng {
        if lo < Decimal::from(-180) || lo > Decimal::from(180) {
            return Err(AppError::validation(
                "longitude",
                "Longitude harus di antara -180 dan 180",
            ));
        }
    }
    Ok(())
}

pub fn validate_tax_rate(rate: Decimal, field: &str) -> AppResult<()> {
    if rate < Decimal::ZERO || rate > Decimal::from(100) {
        return Err(AppError::validation(
            field,
            "Persentase harus di antara 0 dan 100",
        ));
    }
    Ok(())
}

pub fn validate_business_name(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::validation(
            "business_name",
            "Nama usaha wajib diisi",
        ));
    }
    if trimmed.chars().count() > 160 {
        return Err(AppError::validation(
            "business_name",
            "Nama usaha maksimal 160 karakter",
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_timezone_iana(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if !ALLOWED_TIMEZONES.contains(&trimmed) {
        return Err(AppError::validation(
            "timezone",
            format!(
                "Zona waktu '{trimmed}' tidak didukung. Pilih salah satu dari: {}",
                ALLOWED_TIMEZONES.join(", ")
            ),
        ));
    }
    Ok(trimmed.to_owned())
}
