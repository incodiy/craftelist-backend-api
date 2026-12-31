use chrono::{DateTime, NaiveTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sqlx::{FromRow, Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

pub const OUTLET_SELECT_SQL: &str = "\
SELECT o.id, o.tenant_id, o.code, o.name, COALESCE(o.address, '') AS address, \
       COALESCE(o.city, '') AS city, o.district, o.latitude, o.longitude, \
       o.is_open, o.operating_hours_json, o.directory_opt_in, o.whatsapp_number, \
       o.production_source_warehouse_id, w.name AS production_source_warehouse_name, \
       o.strict_po_material_check, o.auto_complete_walk_in_ready, o.daily_po_quota, o.po_quota_unlimited, o.closed_weekdays, o.auto_close_national_holidays, o.po_cutoff_time, \
       o.po_reservation_ttl_minutes, o.qr_token, \
       (SELECT COUNT(*) FROM warehouses ww WHERE ww.outlet_id = o.id AND ww.tenant_id = o.tenant_id AND ww.deleted_at IS NULL) AS warehouse_count, \
       (SELECT COUNT(*) FROM outlet_member_assignments oma WHERE oma.outlet_id = o.id AND oma.tenant_id = o.tenant_id AND oma.deleted_at IS NULL) AS staff_count, \
       (SELECT COUNT(*) FROM delivery_zones dz WHERE dz.outlet_id = o.id AND dz.tenant_id = o.tenant_id AND dz.deleted_at IS NULL) AS delivery_zone_count, \
       (SELECT COUNT(*) FROM cashier_shifts cs WHERE cs.outlet_id = o.id AND cs.tenant_id = o.tenant_id AND cs.status = 'OPEN') AS open_shift_count, \
       (SELECT COUNT(*) FROM orders ord WHERE ord.outlet_id = o.id AND ord.tenant_id = o.tenant_id AND ord.status IN ('PENDING_PAYMENT','AWAITING_VERIFICATION','CONFIRMED','IN_PRODUCTION','READY')) AS active_order_count, \
       o.created_at, o.updated_at \
FROM outlets o \
LEFT JOIN warehouses w ON w.id = o.production_source_warehouse_id AND w.tenant_id = o.tenant_id AND w.deleted_at IS NULL";

#[derive(Debug, FromRow)]
pub struct OutletDbRow {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub code: String,
    pub name: String,
    pub address: String,
    pub city: String,
    pub district: Option<String>,
    pub latitude: Option<Decimal>,
    pub longitude: Option<Decimal>,
    pub is_open: bool,
    pub operating_hours_json: Option<JsonValue>,
    pub directory_opt_in: bool,
    pub whatsapp_number: Option<String>,
    pub production_source_warehouse_id: Option<Uuid>,
    pub production_source_warehouse_name: Option<String>,
    pub strict_po_material_check: bool,
    pub auto_complete_walk_in_ready: bool,
    pub daily_po_quota: i32,
    pub po_quota_unlimited: bool,
    pub closed_weekdays: Vec<i16>,
    pub auto_close_national_holidays: bool,
    pub po_cutoff_time: Option<NaiveTime>,
    pub po_reservation_ttl_minutes: i32,
    pub qr_token: String,
    pub warehouse_count: i64,
    pub staff_count: i64,
    pub delivery_zone_count: i64,
    pub open_shift_count: i64,
    pub active_order_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ListOutletsQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub search: Option<String>,
    pub is_open: Option<bool>,
    pub city: Option<String>,
    pub directory_opt_in: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutletDto {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub code: String,
    pub name: String,
    pub address: String,
    pub city: String,
    pub district: Option<String>,
    pub latitude: Option<String>,
    pub longitude: Option<String>,
    pub is_open: bool,
    pub operating_hours_json: Option<JsonValue>,
    pub directory_opt_in: bool,
    pub whatsapp_number: Option<String>,
    pub production_source_warehouse_id: Option<Uuid>,
    pub production_source_warehouse_name: Option<String>,
    pub strict_po_material_check: bool,
    pub auto_complete_walk_in_ready: bool,
    pub daily_po_quota: i32,
    pub po_quota_unlimited: bool,
    pub closed_weekdays: Vec<i16>,
    pub auto_close_national_holidays: bool,
    pub po_cutoff_time: Option<String>,
    pub po_reservation_ttl_minutes: i32,
    pub qr_token: String,
    pub warehouse_count: i64,
    pub staff_count: i64,
    pub delivery_zone_count: i64,
    pub open_shift_count: i64,
    pub active_order_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutletDetailDto {
    #[serde(flatten)]
    pub outlet: OutletDto,
    pub lot_count: i64,
    pub order_count: i64,
    pub batch_count: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SuggestOutletCodeQuery {
    pub name: String,
    pub exclude_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SuggestedOutletCodeDto {
    pub code: String,
    pub base_code: String,
    pub is_unique: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateOutletRequest {
    pub code: Option<String>,
    pub name: String,
    pub address: Option<String>,
    pub city: Option<String>,
    pub district: Option<String>,
    #[schema(value_type = Option<String>)]
    pub latitude: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub longitude: Option<Decimal>,
    pub operating_hours_json: Option<JsonValue>,
    pub directory_opt_in: Option<bool>,
    pub whatsapp_number: Option<String>,
    pub production_source_warehouse_id: Option<Uuid>,
    pub strict_po_material_check: Option<bool>,
    pub auto_complete_walk_in_ready: Option<bool>,
    pub daily_po_quota: Option<i32>,
    pub po_quota_unlimited: Option<bool>,
    pub closed_weekdays: Option<Vec<i16>>,
    pub auto_close_national_holidays: Option<bool>,
    pub po_cutoff_time: Option<String>,
    pub po_reservation_ttl_minutes: Option<i32>,
}

#[derive(Debug, Clone, Deserialize, Default, ToSchema)]
pub struct UpdateOutletRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub address: Option<String>,
    pub city: Option<String>,
    pub district: Option<String>,
    #[schema(value_type = Option<String>)]
    pub latitude: Option<Decimal>,
    #[schema(value_type = Option<String>)]
    pub longitude: Option<Decimal>,
    pub clear_coordinates: Option<bool>,
    pub operating_hours_json: Option<JsonValue>,
    pub directory_opt_in: Option<bool>,
    pub whatsapp_number: Option<String>,
    pub production_source_warehouse_id: Option<Uuid>,
    pub clear_warehouse: Option<bool>,
    pub strict_po_material_check: Option<bool>,
    pub auto_complete_walk_in_ready: Option<bool>,
    pub daily_po_quota: Option<i32>,
    pub po_quota_unlimited: Option<bool>,
    pub closed_weekdays: Option<Vec<i16>>,
    pub auto_close_national_holidays: Option<bool>,
    pub po_cutoff_time: Option<String>,
    pub clear_cutoff_time: Option<bool>,
    pub po_reservation_ttl_minutes: Option<i32>,
}

#[derive(Debug, Clone, Deserialize, Default, ToSchema)]
pub struct UpdateOutletStatusRequest {
    pub is_open: Option<bool>,
    pub directory_opt_in: Option<bool>,
    pub strict_po_material_check: Option<bool>,
    pub auto_complete_walk_in_ready: Option<bool>,
    pub daily_po_quota: Option<i32>,
    pub po_quota_unlimited: Option<bool>,
    pub closed_weekdays: Option<Vec<i16>>,
    pub auto_close_national_holidays: Option<bool>,
    pub po_cutoff_time: Option<String>,
    pub clear_cutoff_time: Option<bool>,
    pub po_reservation_ttl_minutes: Option<i32>,
}

pub fn map_row(r: OutletDbRow) -> OutletDto {
    OutletDto {
        id: r.id,
        tenant_id: r.tenant_id,
        code: r.code,
        name: r.name,
        address: r.address,
        city: r.city,
        district: r.district,
        latitude: r.latitude.map(|v| v.to_string()),
        longitude: r.longitude.map(|v| v.to_string()),
        is_open: r.is_open,
        operating_hours_json: r.operating_hours_json,
        directory_opt_in: r.directory_opt_in,
        whatsapp_number: r.whatsapp_number,
        production_source_warehouse_id: r.production_source_warehouse_id,
        production_source_warehouse_name: r.production_source_warehouse_name,
        strict_po_material_check: r.strict_po_material_check,
        auto_complete_walk_in_ready: r.auto_complete_walk_in_ready,
        daily_po_quota: r.daily_po_quota,
        po_quota_unlimited: r.po_quota_unlimited,
        closed_weekdays: r.closed_weekdays,
        auto_close_national_holidays: r.auto_close_national_holidays,
        po_cutoff_time: r.po_cutoff_time.map(|t| t.format("%H:%M").to_string()),
        po_reservation_ttl_minutes: r.po_reservation_ttl_minutes,
        qr_token: r.qr_token,
        warehouse_count: r.warehouse_count,
        staff_count: r.staff_count,
        delivery_zone_count: r.delivery_zone_count,
        open_shift_count: r.open_shift_count,
        active_order_count: r.active_order_count,
        created_at: r.created_at,
        updated_at: r.updated_at,
    }
}

pub fn escape_like(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub fn build_outlet_code_base(name: &str) -> String {
    let stopwords = ["OUTLET", "CABANG", "TOKO", "STORE", "BAKERY", "ROTI", "DAN", "THE", "OF", "DI"];
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { ' ' })
        .collect();
    let words: Vec<&str> = cleaned
        .split_whitespace()
        .filter(|w| !w.is_empty() && !stopwords.contains(w))
        .collect();
    let picked: Vec<&str> = if words.is_empty() {
        cleaned.split_whitespace().take(2).collect()
    } else {
        words.into_iter().take(3).collect()
    };
    let joined = if picked.is_empty() {
        "CABANG".to_owned()
    } else {
        picked
            .iter()
            .map(|w| if w.len() > 6 { &w[..6] } else { *w })
            .collect::<Vec<_>>()
            .join("-")
    };
    let prefix = if joined.starts_with("OUT-") {
        joined
    } else {
        format!("OUT-{joined}")
    };
    prefix.chars().take(32).collect()
}

pub fn validate_required_len(field: &'static str, raw: &str, max_len: usize) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::validation(field, "Wajib diisi"));
    }
    if trimmed.chars().count() > max_len {
        return Err(AppError::validation(
            field,
            format!("Maksimal {max_len} karakter"),
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn validate_po_rules(quota: Option<i32>, ttl: Option<i32>) -> AppResult<()> {
    if let Some(q) = quota {
        if q < 0 {
            return Err(AppError::validation(
                "daily_po_quota",
                "Kuota PO harian tidak boleh negatif",
            ));
        }
    }
    if let Some(t) = ttl {
        if !(15..=1440).contains(&t) {
            return Err(AppError::validation(
                "po_reservation_ttl_minutes",
                "TTL reservasi PO harus antara 15 dan 1440 menit",
            ));
        }
    }
    Ok(())
}

pub fn validate_closed_weekdays(days: Option<&[i16]>) -> AppResult<()> {
    if let Some(list) = days {
        if list.iter().any(|d| !(1..=7).contains(d)) {
            return Err(AppError::validation(
                "closed_weekdays",
                "Kode hari tutup rutin wajib 1 (Senin) hingga 7 (Minggu)",
            ));
        }
    }
    Ok(())
}

pub fn parse_cutoff_time(raw: Option<&str>) -> AppResult<Option<NaiveTime>> {
    let Some(s) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if let Ok(t) = NaiveTime::parse_from_str(s, "%H:%M") {
        return Ok(Some(t));
    }
    if let Ok(t) = NaiveTime::parse_from_str(s, "%H:%M:%S") {
        return Ok(Some(t));
    }
    Err(AppError::validation(
        "po_cutoff_time",
        "Format jam cut-off wajib JJ:MM (contoh 15:00)",
    ))
}

pub async fn validate_warehouse_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    wh_id: Option<Uuid>,
) -> AppResult<()> {
    let Some(id) = wh_id else {
        return Ok(());
    };
    let exists: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM warehouses WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if exists.is_none() {
        return Err(AppError::validation(
            "production_source_warehouse_id",
            "Gudang sumber produksi tidak ditemukan pada tenant ini",
        ));
    }
    Ok(())
}

pub async fn allocate_unique_outlet_code_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    name: &str,
    exclude_id: Option<Uuid>,
) -> AppResult<(String, String)> {
    let base = build_outlet_code_base(name);
    for seq in 1..=999_u32 {
        let candidate = format!("{base}-{seq:02}");
        let trimmed: String = candidate.chars().take(40).collect();
        let taken: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets \
             WHERE tenant_id = $1 AND UPPER(code) = UPPER($2) AND deleted_at IS NULL \
               AND ($3::uuid IS NULL OR id <> $3) \
             LIMIT 1",
        )
        .bind(tenant_id)
        .bind(&trimmed)
        .bind(exclude_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if taken.is_none() {
            return Ok((trimmed, base));
        }
    }
    Err(AppError::Conflict(
        "Tidak dapat menghasilkan kode outlet unik otomatis.".to_owned(),
    ))
}

pub async fn fetch_outlet_dto_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
) -> AppResult<Option<OutletDto>> {
    let sql = format!(
        "{OUTLET_SELECT_SQL} WHERE o.id = $1 AND o.tenant_id = $2 AND o.deleted_at IS NULL"
    );
    let row: Option<OutletDbRow> = sqlx::query_as(&sql)
        .bind(outlet_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
    Ok(row.map(map_row))
}
