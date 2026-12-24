use chrono::NaiveDate;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WasteReasonBreakdownDto {
    pub waste_reason_id: Option<Uuid>,
    pub reason_name: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_value: Decimal,
    pub incident_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WasteAnalyticsDto {
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub outlet_id: Option<Uuid>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub lot_write_off_value: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub batch_failure_value: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_waste_value: Decimal,
    pub by_reason: Vec<WasteReasonBreakdownDto>,
}

pub async fn compute_waste_analytics_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
    outlet_id: Option<Uuid>,
) -> AppResult<WasteAnalyticsDto> {
    if date_to < date_from {
        return Err(AppError::validation(
            "date_to",
            "Tanggal akhir tidak boleh lebih awal dari tanggal awal",
        ));
    }

    let (lot_val,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(lw.value_written_off), 0) \
         FROM lot_write_offs lw JOIN tenants t ON t.id = lw.tenant_id \
         WHERE lw.tenant_id=$1 AND ($4::uuid IS NULL OR lw.outlet_id=$4) \
           AND (lw.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id)
    .bind(date_from)
    .bind(date_to)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (batch_val,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(pb.waste_spoilage_expense), 0) \
         FROM production_batches pb JOIN tenants t ON t.id = pb.tenant_id \
         WHERE pb.tenant_id=$1 AND pb.completed_at IS NOT NULL \
           AND ($4::uuid IS NULL OR pb.outlet_id=$4) \
           AND (pb.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
    )
    .bind(tenant_id)
    .bind(date_from)
    .bind(date_to)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let breakdown_rows: Vec<(Option<Uuid>, String, Decimal, i64)> = sqlx::query_as(
        "SELECT u.waste_reason_id, COALESCE(wr.name, 'Batch Gagal / Tanpa Alasan'), \
                COALESCE(SUM(u.val), 0), COUNT(*) \
         FROM ( \
             SELECT lw.waste_reason_id, lw.value_written_off AS val \
             FROM lot_write_offs lw JOIN tenants t ON t.id = lw.tenant_id \
             WHERE lw.tenant_id=$1 AND ($4::uuid IS NULL OR lw.outlet_id=$4) \
               AND (lw.created_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
             UNION ALL \
             SELECT pb.waste_reason_id, pb.waste_spoilage_expense AS val \
             FROM production_batches pb JOIN tenants t ON t.id = pb.tenant_id \
             WHERE pb.tenant_id=$1 AND pb.completed_at IS NOT NULL AND pb.waste_spoilage_expense > 0 \
               AND ($4::uuid IS NULL OR pb.outlet_id=$4) \
               AND (pb.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
         ) u \
         LEFT JOIN waste_reasons wr ON wr.id = u.waste_reason_id \
         GROUP BY u.waste_reason_id, wr.name \
         ORDER BY COALESCE(SUM(u.val), 0) DESC",
    )
    .bind(tenant_id)
    .bind(date_from)
    .bind(date_to)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let lot_write_off_value = round_scale4(lot_val);
    let batch_failure_value = round_scale4(batch_val);
    let total_waste_value = round_scale4(lot_write_off_value + batch_failure_value);

    Ok(WasteAnalyticsDto {
        date_from,
        date_to,
        outlet_id,
        lot_write_off_value,
        batch_failure_value,
        total_waste_value,
        by_reason: breakdown_rows
            .into_iter()
            .map(|(rid, rname, val, cnt)| WasteReasonBreakdownDto {
                waste_reason_id: rid,
                reason_name: rname,
                total_value: round_scale4(val),
                incident_count: cnt,
            })
            .collect(),
    })
}
