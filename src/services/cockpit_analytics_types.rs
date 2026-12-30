use chrono::{Datelike, Duration, NaiveDate};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

const MAX_PERIOD_DAYS: i64 = 366;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CockpitPeriodDto {
    pub preset: String,
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub prev_date_from: NaiveDate,
    pub prev_date_to: NaiveDate,
    pub granularity: String,
    pub days_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RevenueSeriesPointDto {
    pub bucket_start: NaiveDate,
    pub bucket_end: NaiveDate,
    pub label: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub net_revenue: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub cash_in: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub direct_cogs: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub gross_profit: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub refund_amount: Decimal,
    pub orders_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CashOutSegmentDto {
    pub segment_key: String,
    pub allocation: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub tx_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ChannelMixItemDto {
    pub channel: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub revenue: Decimal,
    pub orders_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PaymentMethodMixItemDto {
    pub payment_method_id: Uuid,
    pub code: String,
    pub name: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub tx_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PoPipelineStageDto {
    pub status: String,
    pub orders_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub paid_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub receivable_amount: Decimal,
    pub overdue_pickup_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LotHealthSegmentDto {
    pub status: String,
    pub lots_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub stock_value: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NextPayableDueDto {
    pub purchase_order_id: Uuid,
    pub po_number: String,
    pub supplier_name: String,
    pub due_date: Option<NaiveDate>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount_due: Decimal,
    pub is_overdue: bool,
    pub unpaid_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProductionSummaryDto {
    pub planned_count: i64,
    pub in_progress_count: i64,
    pub completed_period_count: i64,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub batch_waste_period: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub lot_write_off_waste_period: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub waste_spoilage_period: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LastCompletedOrderHintDto {
    pub order_no: String,
    pub completed_date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_amount: Decimal,
}

pub fn validate_optional_channel(raw: Option<&str>) -> AppResult<Option<String>> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let norm = val.to_ascii_uppercase();
    match norm.as_str() {
        "WEB_POS" | "STOREFRONT_WEB" | "DESKTOP_POS" | "MOBILE_POS" | "CUSTOMER_APP" => Ok(Some(norm)),
        _ => Err(AppError::validation(
            "channel",
            "Kanal pesanan tidak dikenali",
        )),
    }
}

/// Resolves preset (`today`, `7d`, `30d`, `month`, `3m`, `6m`, `9m`, `1y`, `custom`)
/// into inclusive local dates, equal-length previous period, and adaptive granularity.
pub fn resolve_cockpit_period(
    today: NaiveDate,
    preset: Option<&str>,
    date_from: Option<NaiveDate>,
    date_to: Option<NaiveDate>,
) -> AppResult<CockpitPeriodDto> {
    let p_norm = preset
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| {
            if date_from.is_some() || date_to.is_some() {
                "custom".to_owned()
            } else {
                "30d".to_owned()
            }
        });

    let (start, end, resolved_preset) = match p_norm.as_str() {
        "today" => (today, today, "today"),
        "7d" => (today - Duration::days(6), today, "7d"),
        "30d" => (today - Duration::days(29), today, "30d"),
        "month" => {
            let ms = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today);
            (ms, today, "month")
        }
        "3m" => (today - Duration::days(89), today, "3m"),
        "6m" => (today - Duration::days(179), today, "6m"),
        "9m" => (today - Duration::days(269), today, "9m"),
        "1y" => (today - Duration::days(364), today, "1y"),
        "custom" => {
            let s = date_from.ok_or_else(|| {
                AppError::validation("date_from", "Tanggal awal wajib diisi untuk mode kustom")
            })?;
            let e = date_to.ok_or_else(|| {
                AppError::validation("date_to", "Tanggal akhir wajib diisi untuk mode kustom")
            })?;
            (s, e, "custom")
        }
        _ => {
            return Err(AppError::validation(
                "preset",
                "Preset periode tidak valid (gunakan today, 7d, 30d, month, 3m, 6m, 9m, 1y, atau custom)",
            ));
        }
    };

    if end < start {
        return Err(AppError::validation(
            "date_to",
            "Tanggal akhir tidak boleh lebih awal dari tanggal awal",
        ));
    }
    let days_count = (end - start).num_days() + 1;
    if days_count > MAX_PERIOD_DAYS {
        return Err(AppError::validation(
            "date_to",
            "Rentang tanggal maksimal 366 hari per permintaan",
        ));
    }

    let prev_end = start - Duration::days(1);
    let prev_start = prev_end - Duration::days(days_count - 1);
    let granularity = if days_count <= 92 {
        "DAILY"
    } else if days_count <= 185 {
        "WEEKLY"
    } else {
        "MONTHLY"
    };

    Ok(CockpitPeriodDto {
        preset: resolved_preset.to_owned(),
        date_from: start,
        date_to: end,
        prev_date_from: prev_start,
        prev_date_to: prev_end,
        granularity: granularity.to_owned(),
        days_count,
    })
}

pub fn format_bucket_label(start: NaiveDate, end: NaiveDate, granularity: &str) -> String {
    match granularity {
        "MONTHLY" => start.format("%b %y").to_string(),
        "WEEKLY" => {
            if start == end {
                start.format("%d %b").to_string()
            } else {
                format!("{}-{}", start.format("%d"), end.format("%d %b"))
            }
        }
        _ => start.format("%d %b").to_string(),
    }
}
