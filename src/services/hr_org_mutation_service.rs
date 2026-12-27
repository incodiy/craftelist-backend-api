use chrono::{NaiveDate, NaiveTime};
use serde::Deserialize;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::hr_types::map_hr_db_err;

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateDepartmentRequest {
    pub name: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateJobPositionRequest {
    pub department_id: Option<Uuid>,
    pub name: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateWorkShiftTemplateRequest {
    pub name: Option<String>,
    pub start_time: Option<NaiveTime>,
    pub end_time: Option<NaiveTime>,
    pub crosses_midnight: Option<bool>,
    pub grace_minutes_late: Option<i32>,
    pub break_minutes: Option<i32>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdatePublicHolidayRequest {
    pub holiday_date: Option<NaiveDate>,
    pub name: Option<String>,
}

pub async fn update_department_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateDepartmentRequest,
) -> AppResult<()> {
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let res = sqlx::query(
        "UPDATE departments SET \
            name = COALESCE($3, name), is_active = COALESCE($4, is_active), updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&clean_name)
    .bind(req.is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Departemen tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn update_job_position_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateJobPositionRequest,
) -> AppResult<()> {
    if let Some(dept_id) = req.department_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM departments WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(dept_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
        if ok.is_none() {
            return Err(AppError::validation("department_id", "Departemen tidak ditemukan"));
        }
    }
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    let res = sqlx::query(
        "UPDATE job_positions SET \
            department_id = COALESCE($3, department_id), \
            name = COALESCE($4, name), \
            is_active = COALESCE($5, is_active), \
            updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.department_id)
    .bind(&clean_name)
    .bind(req.is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Jabatan tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn delete_job_position_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    let in_use: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM employees WHERE tenant_id = $1 AND job_position_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if in_use.0 > 0 {
        return Err(AppError::Conflict("Jabatan masih digunakan karyawan aktif".to_owned()));
    }
    let res = sqlx::query(
        "UPDATE job_positions SET deleted_at = NOW(), is_active = FALSE \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Jabatan tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn update_shift_template_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdateWorkShiftTemplateRequest,
) -> AppResult<()> {
    if req.grace_minutes_late.is_some_and(|v| v < 0) || req.break_minutes.is_some_and(|v| v < 0) {
        return Err(AppError::validation(
            "grace_minutes_late",
            "Toleransi terlambat dan durasi istirahat tidak boleh negatif",
        ));
    }
    let current: Option<(NaiveTime, NaiveTime, bool)> = sqlx::query_as(
        "SELECT start_time, end_time, crosses_midnight FROM work_shift_templates \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (cur_s, cur_e, cur_cross) =
        current.ok_or_else(|| AppError::NotFound("Template shift tidak ditemukan".to_owned()))?;
    let next_s = req.start_time.unwrap_or(cur_s);
    let next_e = req.end_time.unwrap_or(cur_e);
    let next_cross = req.crosses_midnight.unwrap_or(cur_cross) || next_e <= next_s;
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);

    sqlx::query(
        "UPDATE work_shift_templates SET \
            name = COALESCE($3, name), start_time = $4, end_time = $5, crosses_midnight = $6, \
            grace_minutes_late = COALESCE($7, grace_minutes_late), \
            break_minutes = COALESCE($8, break_minutes), \
            is_active = COALESCE($9, is_active), updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&clean_name)
    .bind(next_s)
    .bind(next_e)
    .bind(next_cross)
    .bind(req.grace_minutes_late)
    .bind(req.break_minutes)
    .bind(req.is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(())
}

pub async fn delete_shift_template_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    let used: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM employee_schedules \
         WHERE tenant_id = $1 AND shift_template_id = $2 AND work_date >= CURRENT_DATE",
    )
    .bind(tenant_id)
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if used.0 > 0 {
        return Err(AppError::Conflict("Template shift masih digunakan jadwal mendatang".to_owned()));
    }
    let res = sqlx::query(
        "UPDATE work_shift_templates SET deleted_at = NOW(), is_active = FALSE \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Template shift tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn update_tenant_holiday_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: &UpdatePublicHolidayRequest,
) -> AppResult<()> {
    let existing: Option<(Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT tenant_id, is_national FROM public_holidays WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (owner_tid, is_national) =
        existing.ok_or_else(|| AppError::NotFound("Hari libur tidak ditemukan".to_owned()))?;
    if is_national || owner_tid != Some(tenant_id) {
        return Err(AppError::Forbidden(
            "Hari libur nasional bersifat terkunci dan tidak dapat diubah tenant".to_owned(),
        ));
    }
    let clean_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ammonia::clean);
    sqlx::query(
        "UPDATE public_holidays SET holiday_date = COALESCE($3, holiday_date), name = COALESCE($4, name) \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.holiday_date)
    .bind(&clean_name)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(())
}

pub async fn delete_tenant_holiday_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    let existing: Option<(Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT tenant_id, is_national FROM public_holidays WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (owner_tid, is_national) =
        existing.ok_or_else(|| AppError::NotFound("Hari libur tidak ditemukan".to_owned()))?;
    if is_national || owner_tid != Some(tenant_id) {
        return Err(AppError::Forbidden(
            "Hari libur nasional bersifat terkunci dan tidak dapat dihapus tenant".to_owned(),
        ));
    }
    sqlx::query("DELETE FROM public_holidays WHERE id = $1 AND tenant_id = $2")
        .bind(id)
        .bind(tenant_id)
        .execute(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
    Ok(())
}
