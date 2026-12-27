use chrono::NaiveDate;
use serde::Deserialize;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::hr_types::map_hr_db_err;

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateLeaveTypeRequest {
    pub name: Option<String>,
    pub is_paid: Option<bool>,
    pub annual_quota_days: Option<i32>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateTaxTerBracketRequest {
    pub effective_to: Option<NaiveDate>,
    pub clear_effective_to: Option<bool>,
}

pub async fn delete_schedule_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    let row: Option<(Uuid, NaiveDate)> = sqlx::query_as(
        "SELECT employee_id, work_date FROM employee_schedules \
         WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (emp_id, work_date) =
        row.ok_or_else(|| AppError::NotFound("Jadwal shift tidak ditemukan".to_owned()))?;
    let has_log: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM attendance_logs \
         WHERE tenant_id = $1 AND employee_id = $2 AND shift_work_date = $3",
    )
    .bind(tenant_id)
    .bind(emp_id)
    .bind(work_date)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if has_log.0 > 0 {
        return Err(AppError::Conflict(
            "Jadwal sudah memiliki log absensi dan tidak dapat dihapus".to_owned(),
        ));
    }
    sqlx::query("DELETE FROM employee_schedules WHERE id = $1 AND tenant_id = $2")
        .bind(id)
        .bind(tenant_id)
        .execute(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
    Ok(())
}

pub async fn get_attendance_selfie_asset_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    attendance_id: Uuid,
) -> AppResult<(String, String)> {
    let asset_id: Option<(Option<Uuid>,)> = sqlx::query_as(
        "SELECT selfie_asset_id FROM attendance_logs WHERE id = $1 AND tenant_id = $2",
    )
    .bind(attendance_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let Some((Some(aid),)) = asset_id else {
        return Err(AppError::NotFound(
            "Foto selfie absensi tidak tersedia".to_owned(),
        ));
    };
    let asset: Option<(String, String)> = sqlx::query_as(
        "SELECT storage_bucket, object_key FROM private_assets WHERE id = $1 AND tenant_id = $2",
    )
    .bind(aid)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    asset.ok_or_else(|| AppError::NotFound("Aset selfie privat tidak ditemukan".to_owned()))
}

pub async fn update_leave_type_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateLeaveTypeRequest,
) -> AppResult<()> {
    if req.annual_quota_days.is_some_and(|v| v < 0) {
        return Err(AppError::validation(
            "annual_quota_days",
            "Kuota cuti tidak boleh negatif",
        ));
    }
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let res = sqlx::query(
        "UPDATE leave_types SET \
            name = COALESCE($3, name), \
            is_paid = COALESCE($4, is_paid), \
            annual_quota_days = COALESCE($5, annual_quota_days), \
            is_active = COALESCE($6, is_active), \
            updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&clean_name)
    .bind(req.is_paid)
    .bind(req.annual_quota_days)
    .bind(req.is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Jenis cuti tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn delete_leave_type_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    let used: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM leave_requests WHERE tenant_id = $1 AND leave_type_id = $2",
    )
    .bind(tenant_id)
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if used.0 > 0 {
        return Err(AppError::Conflict(
            "Jenis cuti sudah digunakan dalam riwayat pengajuan".to_owned(),
        ));
    }
    let res = sqlx::query(
        "UPDATE leave_types SET deleted_at = NOW(), is_active = FALSE \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Jenis cuti tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn update_ter_bracket_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateTaxTerBracketRequest,
) -> AppResult<()> {
    let existing: Option<(Option<Uuid>, NaiveDate)> = sqlx::query_as(
        "SELECT tenant_id, effective_from FROM tax_ter_brackets WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (owner_tid, effective_from) =
        existing.ok_or_else(|| AppError::NotFound("Tarif TER tidak ditemukan".to_owned()))?;
    if owner_tid != Some(tenant_id) {
        return Err(AppError::Forbidden(
            "Regulasi TER nasional PP 58/2023 terkunci dan tidak dapat diubah tenant".to_owned(),
        ));
    }
    if let Some(end_date) = req.effective_to {
        if end_date < effective_from {
            return Err(AppError::validation(
                "effective_to",
                "Tanggal berakhir tidak boleh sebelum tanggal mulai berlaku",
            ));
        }
    }
    let clear = req.clear_effective_to.unwrap_or(false);
    sqlx::query(
        "UPDATE tax_ter_brackets SET \
            effective_to = CASE WHEN $3::boolean THEN NULL ELSE COALESCE($4, effective_to) END \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(clear)
    .bind(req.effective_to)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(())
}
