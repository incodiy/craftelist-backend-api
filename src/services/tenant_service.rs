use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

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
