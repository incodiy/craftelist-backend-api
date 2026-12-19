use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

/// Canonical 10 Dynamic Master Entities (PRD-F-04, Invariant #9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MasterEntity {
    Warehouses,
    StorageLocations,
    Categories,
    Units,
    UnitConversions,
    Suppliers,
    WasteReasons,
    PaymentMethods,
    ExpenseCategories,
    DeliveryZones,
}

impl MasterEntity {
    pub const ALL: &'static [Self] = &[
        Self::Warehouses,
        Self::StorageLocations,
        Self::Categories,
        Self::Units,
        Self::UnitConversions,
        Self::Suppliers,
        Self::WasteReasons,
        Self::PaymentMethods,
        Self::ExpenseCategories,
        Self::DeliveryZones,
    ];

    pub fn from_slug(slug: &str) -> AppResult<Self> {
        match slug {
            "warehouses" => Ok(Self::Warehouses),
            "storage-locations" => Ok(Self::StorageLocations),
            "categories" => Ok(Self::Categories),
            "units" => Ok(Self::Units),
            "unit-conversions" => Ok(Self::UnitConversions),
            "suppliers" => Ok(Self::Suppliers),
            "waste-reasons" => Ok(Self::WasteReasons),
            "payment-methods" => Ok(Self::PaymentMethods),
            "expense-categories" => Ok(Self::ExpenseCategories),
            "delivery-zones" => Ok(Self::DeliveryZones),
            _ => Err(AppError::NotFound(format!(
                "Entitas master tidak ditemukan: {slug}"
            ))),
        }
    }

    pub fn table_name(self) -> &'static str {
        match self {
            Self::Warehouses => "warehouses",
            Self::StorageLocations => "storage_locations",
            Self::Categories => "categories",
            Self::Units => "units",
            Self::UnitConversions => "unit_conversions",
            Self::Suppliers => "suppliers",
            Self::WasteReasons => "waste_reasons",
            Self::PaymentMethods => "payment_methods",
            Self::ExpenseCategories => "expense_categories",
            Self::DeliveryZones => "delivery_zones",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MasterItemDto {
    pub id: Uuid,
    pub entity: String,
    pub code: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct MasterPaginationQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

pub fn normalize_pagination(q: &MasterPaginationQuery) -> (u32, u32, u32) {
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let offset = (page - 1) * per_page;
    (page, per_page, offset)
}
