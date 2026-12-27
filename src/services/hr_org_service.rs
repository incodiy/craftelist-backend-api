use chrono::{NaiveDate, NaiveTime};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::hr_types::{
    map_hr_db_err, mark_hr_lite_usage_in_tx, CreatePublicHolidayRequest, DepartmentDto,
    JobPositionDto, PublicHolidayDto, UpsertDepartmentRequest, UpsertJobPositionRequest,
    UpsertWorkShiftTemplateRequest, WorkShiftTemplateDto,
};

pub async fn list_departments_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<DepartmentDto>> {
    let rows: Vec<(Uuid, String, String, bool)> = sqlx::query_as(
        "SELECT id, code, name, is_active FROM departments \
         WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY code ASC",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| DepartmentDto {
            id: r.0,
            code: r.1,
            name: r.2,
            is_active: r.3,
        })
        .collect())
}

pub async fn create_department_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &UpsertDepartmentRequest,
) -> AppResult<DepartmentDto> {
    let code = req.code.trim().to_ascii_uppercase();
    let name = req.name.trim();
    if code.is_empty() || name.is_empty() {
        return Err(AppError::validation(
            "code",
            "Kode dan nama departemen wajib diisi",
        ));
    }
    let id = Uuid::now_v7();
    let row: (Uuid, String, String, bool) = sqlx::query_as(
        "INSERT INTO departments (id, tenant_id, code, name, is_active) \
         VALUES ($1, $2, $3, $4, $5) RETURNING id, code, name, is_active",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&code)
    .bind(name)
    .bind(req.is_active.unwrap_or(true))
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_lite_usage_in_tx(tx, tenant_id).await?;
    Ok(DepartmentDto {
        id: row.0,
        code: row.1,
        name: row.2,
        is_active: row.3,
    })
}

pub async fn delete_department_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<()> {
    let in_use: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM employees WHERE tenant_id = $1 AND department_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if in_use.0 > 0 {
        return Err(AppError::Conflict(
            "Departemen masih digunakan karyawan aktif".to_owned(),
        ));
    }
    let res = sqlx::query(
        "UPDATE departments SET deleted_at = NOW() WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Departemen tidak ditemukan".to_owned()));
    }
    Ok(())
}

pub async fn list_job_positions_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<JobPositionDto>> {
    let rows: Vec<(Uuid, Uuid, Option<String>, String, String, bool)> = sqlx::query_as(
        "SELECT jp.id, jp.department_id, d.name, jp.code, jp.name, jp.is_active \
         FROM job_positions jp \
         LEFT JOIN departments d ON d.id = jp.department_id \
         WHERE jp.tenant_id = $1 AND jp.deleted_at IS NULL \
         ORDER BY jp.code ASC",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| JobPositionDto {
            id: r.0,
            department_id: r.1,
            department_name: r.2,
            code: r.3,
            name: r.4,
            is_active: r.5,
        })
        .collect())
}

pub async fn create_job_position_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &UpsertJobPositionRequest,
) -> AppResult<JobPositionDto> {
    let code = req.code.trim().to_ascii_uppercase();
    let name = req.name.trim();
    if code.is_empty() || name.is_empty() {
        return Err(AppError::validation(
            "code",
            "Kode dan nama jabatan wajib diisi",
        ));
    }
    let dept: Option<(String,)> = sqlx::query_as(
        "SELECT name FROM departments WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(req.department_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (dept_name,) =
        dept.ok_or_else(|| AppError::validation("department_id", "Departemen tidak ditemukan"))?;

    let row: (Uuid, Uuid, String, String, bool) = sqlx::query_as(
        "INSERT INTO job_positions (id, tenant_id, department_id, code, name, is_active) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id, department_id, code, name, is_active",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(req.department_id)
    .bind(&code)
    .bind(name)
    .bind(req.is_active.unwrap_or(true))
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_lite_usage_in_tx(tx, tenant_id).await?;
    Ok(JobPositionDto {
        id: row.0,
        department_id: row.1,
        department_name: Some(dept_name),
        code: row.2,
        name: row.3,
        is_active: row.4,
    })
}

pub async fn list_shift_templates_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<WorkShiftTemplateDto>> {
    type ShiftRow = (Uuid, String, String, NaiveTime, NaiveTime, bool, i32, i32, bool);
    let rows: Vec<ShiftRow> = sqlx::query_as(
        "SELECT id, code, name, start_time, end_time, crosses_midnight, grace_minutes_late, break_minutes, is_active \
         FROM work_shift_templates WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY start_time ASC, code ASC",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| WorkShiftTemplateDto {
            id: r.0,
            code: r.1,
            name: r.2,
            start_time: r.3.format("%H:%M").to_string(),
            end_time: r.4.format("%H:%M").to_string(),
            crosses_midnight: r.5,
            grace_minutes_late: r.6,
            break_minutes: r.7,
            is_active: r.8,
        })
        .collect())
}

pub async fn create_shift_template_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &UpsertWorkShiftTemplateRequest,
) -> AppResult<WorkShiftTemplateDto> {
    let code = req.code.trim().to_ascii_uppercase();
    let name = req.name.trim();
    if code.is_empty() || name.is_empty() {
        return Err(AppError::validation("code", "Kode dan nama shift wajib diisi"));
    }
    if req.grace_minutes_late < 0 || req.break_minutes < 0 {
        return Err(AppError::validation(
            "grace_minutes_late",
            "Toleransi terlambat dan durasi istirahat tidak boleh negatif",
        ));
    }
    let crosses = req.crosses_midnight || req.end_time <= req.start_time;
    type ShiftRow = (Uuid, String, String, NaiveTime, NaiveTime, bool, i32, i32, bool);
    let r: ShiftRow = sqlx::query_as(
        "INSERT INTO work_shift_templates \
         (id, tenant_id, code, name, start_time, end_time, crosses_midnight, grace_minutes_late, break_minutes, is_active) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         RETURNING id, code, name, start_time, end_time, crosses_midnight, grace_minutes_late, break_minutes, is_active",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(&code)
    .bind(name)
    .bind(req.start_time)
    .bind(req.end_time)
    .bind(crosses)
    .bind(req.grace_minutes_late)
    .bind(req.break_minutes)
    .bind(req.is_active.unwrap_or(true))
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_lite_usage_in_tx(tx, tenant_id).await?;
    Ok(WorkShiftTemplateDto {
        id: r.0,
        code: r.1,
        name: r.2,
        start_time: r.3.format("%H:%M").to_string(),
        end_time: r.4.format("%H:%M").to_string(),
        crosses_midnight: r.5,
        grace_minutes_late: r.6,
        break_minutes: r.7,
        is_active: r.8,
    })
}

pub async fn list_holidays_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    year: Option<i32>,
) -> AppResult<Vec<PublicHolidayDto>> {
    let rows: Vec<(Uuid, Option<Uuid>, NaiveDate, String, bool)> = sqlx::query_as(
        "SELECT id, tenant_id, holiday_date, name, is_national FROM public_holidays \
         WHERE (tenant_id IS NULL OR tenant_id = $1) \
           AND ($2::int IS NULL OR EXTRACT(YEAR FROM holiday_date)::int = $2) \
         ORDER BY holiday_date ASC, name ASC",
    )
    .bind(tenant_id)
    .bind(year)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| PublicHolidayDto {
            id: r.0,
            tenant_id: r.1,
            holiday_date: r.2,
            name: r.3,
            is_national: r.4,
        })
        .collect())
}

pub async fn create_tenant_holiday_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreatePublicHolidayRequest,
) -> AppResult<PublicHolidayDto> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err(AppError::validation("name", "Nama hari libur wajib diisi"));
    }
    let r: (Uuid, Option<Uuid>, NaiveDate, String, bool) = sqlx::query_as(
        "INSERT INTO public_holidays (id, tenant_id, holiday_date, name, is_national) \
         VALUES ($1, $2, $3, $4, FALSE) \
         RETURNING id, tenant_id, holiday_date, name, is_national",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(req.holiday_date)
    .bind(name)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(PublicHolidayDto {
        id: r.0,
        tenant_id: r.1,
        holiday_date: r.2,
        name: r.3,
        is_national: r.4,
    })
}
