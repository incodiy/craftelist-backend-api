use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::report_export_service::{validate_export_format, validate_report_type};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReportScheduleDto {
    pub id: Uuid,
    pub report_type: String,
    pub export_format: String,
    pub cadence: String,
    pub channel: String,
    pub recipient_target: String,
    pub filter_params: Value,
    pub last_run_at: Option<DateTime<Utc>>,
    pub next_run_at: Option<DateTime<Utc>>,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateReportScheduleRequest {
    pub report_type: String,
    pub export_format: String,
    pub cadence: String,
    pub channel: String,
    pub recipient_target: String,
    pub filter_params: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateReportScheduleRequest {
    pub report_type: Option<String>,
    pub export_format: Option<String>,
    pub cadence: Option<String>,
    pub channel: Option<String>,
    pub recipient_target: Option<String>,
    pub is_active: Option<bool>,
}

fn validate_cadence(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "DAILY" => Ok("DAILY"),
        "WEEKLY" => Ok("WEEKLY"),
        "MONTHLY" => Ok("MONTHLY"),
        _ => Err(AppError::validation(
            "cadence",
            "Frekuensi harus DAILY, WEEKLY, atau MONTHLY",
        )),
    }
}

fn validate_channel(raw: &str) -> AppResult<&'static str> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "EMAIL" => Ok("EMAIL"),
        "WHATSAPP" => Ok("WHATSAPP"),
        _ => Err(AppError::validation(
            "channel",
            "Kanal harus EMAIL atau WHATSAPP",
        )),
    }
}

pub async fn list_report_schedules_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<ReportScheduleDto>> {
    type ScheduleDbRow = (
        Uuid,
        String,
        String,
        String,
        String,
        String,
        Value,
        Option<DateTime<Utc>>,
        Option<DateTime<Utc>>,
        bool,
        DateTime<Utc>,
    );
    let rows: Vec<ScheduleDbRow> = sqlx::query_as(
        "SELECT id, report_type, export_format::text, cadence::text, channel::text, recipient_target, \
                filter_params_json, last_run_at, next_run_at, is_active, created_at \
         FROM report_schedules WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY created_at DESC LIMIT 50",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| ReportScheduleDto {
            id: r.0,
            report_type: r.1,
            export_format: r.2,
            cadence: r.3,
            channel: r.4,
            recipient_target: r.5,
            filter_params: r.6,
            last_run_at: r.7,
            next_run_at: r.8,
            is_active: r.9,
            created_at: r.10,
        })
        .collect())
}

pub async fn create_report_schedule_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreateReportScheduleRequest,
) -> AppResult<Uuid> {
    let rt = validate_report_type(&req.report_type)?;
    let fmt = validate_export_format(&req.export_format)?;
    let cadence = validate_cadence(&req.cadence)?;
    let channel = validate_channel(&req.channel)?;
    let target = req.recipient_target.trim();
    if target.len() < 4 || target.len() > 250 {
        return Err(AppError::validation(
            "recipient_target",
            "Tujuan email/WhatsApp tidak valid",
        ));
    }
    let id = Uuid::now_v7();
    let filter = req.filter_params.clone().unwrap_or_else(|| serde_json::json!({}));
    let next_run = match cadence {
        "DAILY" => Utc::now() + chrono::Duration::days(1),
        "MONTHLY" => Utc::now() + chrono::Duration::days(30),
        _ => Utc::now() + chrono::Duration::days(7),
    };
    sqlx::query(
        "INSERT INTO report_schedules \
            (id, tenant_id, created_by_user_id, report_type, export_format, cadence, channel, \
             recipient_target, filter_params_json, next_run_at, is_active) \
         VALUES ($1,$2,$3,$4,$5::export_file_format,$6::report_schedule_cadence,$7::report_schedule_channel,$8,$9,$10,TRUE)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(rt)
    .bind(fmt)
    .bind(cadence)
    .bind(channel)
    .bind(target)
    .bind(filter)
    .bind(next_run)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(id)
}

pub async fn update_report_schedule_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateReportScheduleRequest,
) -> AppResult<()> {
    let rt = req.report_type.as_deref().map(validate_report_type).transpose()?;
    let fmt = req.export_format.as_deref().map(validate_export_format).transpose()?;
    let cadence = req.cadence.as_deref().map(validate_cadence).transpose()?;
    let channel = req.channel.as_deref().map(validate_channel).transpose()?;
    let target = match req.recipient_target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) if t.len() >= 4 && t.len() <= 250 => Some(t.to_owned()),
        Some(_) => {
            return Err(AppError::validation(
                "recipient_target",
                "Tujuan email/WhatsApp tidak valid",
            ));
        }
        None => None,
    };
    let res = sqlx::query(
        "UPDATE report_schedules SET \
            report_type = COALESCE($3, report_type), \
            export_format = COALESCE($4::export_file_format, export_format), \
            cadence = COALESCE($5::report_schedule_cadence, cadence), \
            channel = COALESCE($6::report_schedule_channel, channel), \
            recipient_target = COALESCE($7, recipient_target), \
            is_active = COALESCE($8, is_active), \
            updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(rt)
    .bind(fmt)
    .bind(cadence)
    .bind(channel)
    .bind(target)
    .bind(req.is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Jadwal laporan tidak ditemukan".to_owned()));
    }
    Ok(())
}
