use chrono::{Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_worker_tx;
use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct HolidayEntryInput {
    pub holiday_date: NaiveDate,
    pub name: String,
    #[serde(default)]
    pub is_national: Option<bool>,
}

/// Parses common public holiday JSON shapes (e.g. `[{date, name}]`, `[{holiday_date, holiday_name, is_national_holiday}]`,
/// or wrapped inside `{ data: [...] }` / `{ holidays: [...] }`) filtered strictly to `year`.
pub fn parse_holiday_feed_json(raw: &str, year: i32) -> AppResult<Vec<HolidayEntryInput>> {
    let val: JsonValue = serde_json::from_str(raw)
        .map_err(|e| AppError::Internal(format!("Respons feed libur bukan JSON valid: {e}")))?;
    let arr = match val {
        JsonValue::Array(a) => a,
        JsonValue::Object(ref m) => m
            .get("holidays")
            .or_else(|| m.get("data"))
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in arr {
        let date_str = item
            .get("date")
            .or_else(|| item.get("holiday_date"))
            .and_then(JsonValue::as_str);
        let name_str = item
            .get("localName")
            .or_else(|| item.get("holiday_name"))
            .or_else(|| item.get("name"))
            .and_then(JsonValue::as_str);
        let is_nat = item
            .get("is_national_holiday")
            .or_else(|| item.get("is_national"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(true);
        let (Some(ds), Some(ns)) = (date_str, name_str) else {
            continue;
        };
        let Ok(d) = NaiveDate::parse_from_str(ds.trim(), "%Y-%m-%d") else {
            continue;
        };
        let clean_name = ammonia::clean(ns.trim());
        if d.year() != year || clean_name.is_empty() || !seen.insert(d) {
            continue;
        }
        out.push(HolidayEntryInput {
            holiday_date: d,
            name: clean_name.chars().take(120).collect(),
            is_national: Some(is_nat),
        });
    }
    Ok(out)
}

/// Fetches current-year holidays from env-configured `HOLIDAY_FEED_URL` (supports `{year}` token).
/// Never falls back to hardcoded holiday arrays.
pub async fn fetch_holidays_from_feed(feed_template: &str, year: i32) -> AppResult<Vec<HolidayEntryInput>> {
    let url = if feed_template.contains("{year}") {
        feed_template.replace("{year}", &year.to_string())
    } else if feed_template.contains('?') {
        format!("{feed_template}&year={year}")
    } else {
        format!("{feed_template}?year={year}")
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| AppError::Internal(format!("Gagal membuat HTTP client libur: {e}")))?;
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| AppError::Conflict(format!("Gagal menghubungi HOLIDAY_FEED_URL: {e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::Conflict(format!(
            "HOLIDAY_FEED_URL mengembalikan status HTTP {}",
            resp.status()
        )));
    }
    let body = resp
        .text()
        .await
        .map_err(|e| AppError::Conflict(format!("Gagal membaca respons HOLIDAY_FEED_URL: {e}")))?;
    parse_holiday_feed_json(&body, year)
}

/// Idempotently inserts national holidays (`tenant_id IS NULL`) using worker tx.
pub async fn upsert_national_holidays(
    pool: &PgPool,
    entries: &[HolidayEntryInput],
) -> AppResult<u32> {
    let items = entries.to_vec();
    with_worker_tx(pool, None, move |mut tx| async move {
        let mut inserted = 0u32;
        for e in items {
            let res = sqlx::query(
                "INSERT INTO public_holidays (id, tenant_id, holiday_date, name, is_national) \
                 SELECT $1, NULL, $2, $3, $4 \
                 WHERE NOT EXISTS ( \
                     SELECT 1 FROM public_holidays WHERE tenant_id IS NULL AND holiday_date = $2 \
                 )",
            )
            .bind(Uuid::now_v7())
            .bind(e.holiday_date)
            .bind(&e.name)
            .bind(e.is_national.unwrap_or(true))
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
            inserted += res.rows_affected() as u32;
        }
        Ok((inserted, tx))
    })
    .await
}

/// Idempotently imports tenant-specific holiday rows inside an active tenant tx.
pub async fn import_tenant_holidays_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    entries: &[HolidayEntryInput],
) -> AppResult<(u32, u32)> {
    let mut inserted = 0u32;
    let mut skipped = 0u32;
    for e in entries {
        let clean_name = ammonia::clean(e.name.trim());
        if clean_name.is_empty() {
            skipped += 1;
            continue;
        }
        let exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM public_holidays WHERE tenant_id=$1 AND holiday_date=$2 LIMIT 1",
        )
        .bind(tenant_id)
        .bind(e.holiday_date)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if exists.is_some() {
            skipped += 1;
            continue;
        }
        sqlx::query(
            "INSERT INTO public_holidays (id, tenant_id, holiday_date, name, is_national) \
             VALUES ($1,$2,$3,$4,FALSE)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(e.holiday_date)
        .bind(clean_name.chars().take(120).collect::<String>())
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
        inserted += 1;
    }
    Ok((inserted, skipped))
}

/// Periodic worker job: checks current year & next year (in December) for missing national holidays.
pub async fn sync_current_year_holidays_job(
    pool: &PgPool,
    feed_url: Option<&str>,
) -> AppResult<u32> {
    let Some(url) = feed_url.filter(|s| !s.trim().is_empty()) else {
        return Ok(0);
    };
    let now = Utc::now().date_naive();
    let years = if now.month() == 12 {
        vec![now.year(), now.year() + 1]
    } else {
        vec![now.year()]
    };
    let mut total_inserted = 0u32;
    for y in years {
        let count: (i64,) = with_worker_tx(pool, None, move |mut tx| async move {
            let c: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM public_holidays \
                 WHERE tenant_id IS NULL AND EXTRACT(YEAR FROM holiday_date)::int = $1",
            )
            .bind(y)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            Ok((c, tx))
        })
        .await?;
        if count.0 == 0 {
            let entries = fetch_holidays_from_feed(url, y).await?;
            total_inserted += upsert_national_holidays(pool, &entries).await?;
        }
    }
    Ok(total_inserted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_holiday_feed_formats_and_filters_year() {
        let raw = r#"[
          {"date":"2027-01-01","localName":"Tahun Baru 2027","is_national":true},
          {"holiday_date":"2027-03-21","holiday_name":"Idul Fitri 1448 H","is_national_holiday":true},
          {"date":"2026-12-25","name":"Natal 2026"}
        ]"#;
        let out = parse_holiday_feed_json(raw, 2027).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].holiday_date, NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert_eq!(out[1].name, "Idul Fitri 1448 H");
    }
}
