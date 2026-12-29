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

pub const ALLOWED_DISPLAY_FONTS: &[&str] = &[
    "PLUS_JAKARTA",
    "PLAYFAIR",
    "FRAUNCES",
    "LORA",
    "DM_SERIF",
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
    pub default_benchmark_margin_pct: String,
    pub status: String,
    pub white_label_enabled: bool,
    pub logo_asset_id: Option<Uuid>,
    pub logo_public_url: Option<String>,
    pub hero_banner_asset_id: Option<Uuid>,
    pub hero_banner_public_url: Option<String>,
    pub tagline: Option<String>,
    pub story_html: Option<String>,
    pub brand_primary_color: Option<String>,
    pub display_font_key: Option<String>,
    pub whatsapp_number: Option<String>,
    pub instagram_handle: Option<String>,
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
    #[schema(value_type = Option<String>)]
    pub default_benchmark_margin_pct: Option<Decimal>,
    pub logo_asset_id: Option<Uuid>,
    #[serde(default)]
    pub clear_logo: Option<bool>,
    pub hero_banner_asset_id: Option<Uuid>,
    #[serde(default)]
    pub clear_hero_banner: Option<bool>,
    pub tagline: Option<String>,
    pub story_html: Option<String>,
    pub brand_primary_color: Option<String>,
    pub display_font_key: Option<String>,
    pub whatsapp_number: Option<String>,
    pub instagram_handle: Option<String>,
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

pub fn validate_benchmark_margin(rate: Decimal) -> AppResult<()> {
    if rate < Decimal::ZERO || rate >= Decimal::from(100) {
        return Err(AppError::validation(
            "default_benchmark_margin_pct",
            "Margin benchmark harus >= 0 dan < 100",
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

pub fn validate_brand_color(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim().to_ascii_uppercase();
    let ok = trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if !ok {
        return Err(AppError::validation(
            "brand_primary_color",
            "Warna brand wajib format hex #RRGGBB (contoh: #9A4B26)",
        ));
    }
    Ok(trimmed)
}

pub fn validate_display_font_key(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim().to_ascii_uppercase();
    if !ALLOWED_DISPLAY_FONTS.contains(&trimmed.as_str()) {
        return Err(AppError::validation(
            "display_font_key",
            format!(
                "Font tampilan tidak valid. Pilih salah satu dari: {}",
                ALLOWED_DISPLAY_FONTS.join(", ")
            ),
        ));
    }
    Ok(trimmed)
}

pub fn validate_whatsapp_number(raw: &str) -> AppResult<String> {
    let digits: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    if digits.len() < 8 || digits.len() > 16 {
        return Err(AppError::validation(
            "whatsapp_number",
            "Nomor WhatsApp wajib 8–16 digit angka (contoh: 6281234567890)",
        ));
    }
    if let Some(rest) = digits.strip_prefix('0') {
        Ok(format!("62{rest}"))
    } else {
        Ok(digits)
    }
}

pub fn validate_instagram_handle(raw: &str) -> AppResult<String> {
    let clean = raw.trim().trim_start_matches('@');
    if clean.len() > 64
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
    {
        return Err(AppError::validation(
            "instagram_handle",
            "Username Instagram hanya boleh huruf, angka, titik, dan garis bawah (maks. 64 karakter)",
        ));
    }
    Ok(clean.to_owned())
}
