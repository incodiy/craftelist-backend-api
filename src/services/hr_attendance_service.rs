use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use sqlx::{FromRow, Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::hr_types::{
    generate_opaque_token, map_hr_db_err, mark_hr_lite_usage_in_tx, sha256_hex, AttendanceLogDto,
    CreateKioskDeviceRequest, EmployeeScheduleDto, KioskDeviceCreatedDto, KioskDeviceDto,
    ManualAttendanceRequest, UpsertEmployeeScheduleRequest,
};

#[derive(FromRow)]
struct KioskDeviceRow {
    id: Uuid,
    outlet_id: Uuid,
    outlet_name: Option<String>,
    device_name: String,
    last_seen_at: Option<DateTime<Utc>>,
    is_active: bool,
    revoked_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

#[derive(FromRow)]
struct ScheduleRow {
    id: Uuid,
    employee_id: Uuid,
    employee_code: String,
    employee_name: String,
    outlet_id: Uuid,
    shift_template_id: Uuid,
    shift_name: String,
    start_time: NaiveTime,
    end_time: NaiveTime,
    crosses_midnight: bool,
    work_date: NaiveDate,
    notes: Option<String>,
}

#[derive(FromRow)]
struct AttendanceRow {
    id: Uuid,
    employee_id: Uuid,
    employee_code: String,
    employee_name: String,
    scheduled_outlet_id: Option<Uuid>,
    actual_clock_in_outlet_id: Option<Uuid>,
    shift_work_date: NaiveDate,
    clock_in_at: Option<DateTime<Utc>>,
    clock_out_at: Option<DateTime<Utc>>,
    source: String,
    selfie_asset_id: Option<Uuid>,
    missing_clockout: bool,
    late_minutes: i32,
    notes: Option<String>,
}

pub async fn list_kiosk_devices_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<Vec<KioskDeviceDto>> {
    let rows: Vec<KioskDeviceRow> = sqlx::query_as(
        "SELECT d.id, d.outlet_id, o.name AS outlet_name, d.device_name, d.last_seen_at, \
                d.is_active, d.revoked_at, d.created_at \
         FROM outlet_kiosk_devices d \
         LEFT JOIN outlets o ON o.id = d.outlet_id \
         WHERE d.tenant_id = $1 AND d.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR d.outlet_id = $2) \
         ORDER BY d.created_at DESC",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| KioskDeviceDto {
            id: r.id,
            outlet_id: r.outlet_id,
            outlet_name: r.outlet_name,
            device_name: r.device_name,
            last_seen_at: r.last_seen_at,
            is_active: r.is_active,
            revoked_at: r.revoked_at,
            created_at: r.created_at,
        })
        .collect())
}

pub async fn create_kiosk_device_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateKioskDeviceRequest,
) -> AppResult<KioskDeviceCreatedDto> {
    let name = req.device_name.trim();
    if name.is_empty() {
        return Err(AppError::validation(
            "device_name",
            "Nama perangkat kiosk wajib diisi",
        ));
    }
    let outlet: Option<(String,)> = sqlx::query_as(
        "SELECT name FROM outlets WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(req.outlet_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (outlet_name,) =
        outlet.ok_or_else(|| AppError::validation("outlet_id", "Outlet tidak ditemukan"))?;

    let raw_token = generate_opaque_token("kiosk");
    let token_hash = sha256_hex(&raw_token);
    let id = Uuid::now_v7();
    let created_at: (DateTime<Utc>,) = sqlx::query_as(
        "INSERT INTO outlet_kiosk_devices (id, tenant_id, outlet_id, device_name, token_hash, is_active) \
         VALUES ($1, $2, $3, $4, $5, TRUE) RETURNING created_at",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(name)
    .bind(&token_hash)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_lite_usage_in_tx(tx, tenant_id).await?;

    Ok(KioskDeviceCreatedDto {
        device: KioskDeviceDto {
            id,
            outlet_id: req.outlet_id,
            outlet_name: Some(outlet_name),
            device_name: name.to_owned(),
            last_seen_at: None,
            is_active: true,
            revoked_at: None,
            created_at: created_at.0,
        },
        kiosk_token_once: raw_token,
    })
}

pub async fn revoke_kiosk_device_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    device_id: Uuid,
) -> AppResult<()> {
    let res = sqlx::query(
        "UPDATE outlet_kiosk_devices SET is_active = FALSE, revoked_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(device_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound(
            "Perangkat kiosk tidak ditemukan".to_owned(),
        ));
    }
    Ok(())
}

pub async fn list_schedules_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    date_from: NaiveDate,
    date_to: NaiveDate,
) -> AppResult<Vec<EmployeeScheduleDto>> {
    let rows: Vec<ScheduleRow> = sqlx::query_as(
        "SELECT s.id, s.employee_id, e.employee_code, e.full_name AS employee_name, \
                s.outlet_id, s.shift_template_id, st.name AS shift_name, \
                st.start_time, st.end_time, st.crosses_midnight, s.work_date, s.notes \
         FROM employee_schedules s \
         JOIN employees e ON e.id = s.employee_id \
         JOIN work_shift_templates st ON st.id = s.shift_template_id \
         WHERE s.tenant_id = $1 AND s.work_date >= $2 AND s.work_date <= $3 \
           AND ($4::uuid IS NULL OR s.outlet_id = $4) \
         ORDER BY s.work_date ASC, st.start_time ASC, e.employee_code ASC",
    )
    .bind(tenant_id)
    .bind(date_from)
    .bind(date_to)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| EmployeeScheduleDto {
            id: r.id,
            employee_id: r.employee_id,
            employee_code: r.employee_code,
            employee_name: r.employee_name,
            outlet_id: r.outlet_id,
            shift_template_id: r.shift_template_id,
            shift_name: r.shift_name,
            start_time: r.start_time.format("%H:%M").to_string(),
            end_time: r.end_time.format("%H:%M").to_string(),
            crosses_midnight: r.crosses_midnight,
            work_date: r.work_date,
            notes: r.notes,
        })
        .collect())
}

pub async fn upsert_schedule_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &UpsertEmployeeScheduleRequest,
) -> AppResult<Uuid> {
    let id = Uuid::now_v7();
    let row: (Uuid,) = sqlx::query_as(
        "INSERT INTO employee_schedules \
         (id, tenant_id, employee_id, outlet_id, shift_template_id, work_date, notes) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (tenant_id, employee_id, work_date, shift_template_id) DO UPDATE SET \
           outlet_id = EXCLUDED.outlet_id, notes = EXCLUDED.notes, updated_at = NOW() \
         RETURNING id",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.employee_id)
    .bind(req.outlet_id)
    .bind(req.shift_template_id)
    .bind(req.work_date)
    .bind(req.notes.as_deref().map(str::trim))
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_lite_usage_in_tx(tx, tenant_id).await?;
    Ok(row.0)
}

pub async fn list_attendance_logs_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    date_from: NaiveDate,
    date_to: NaiveDate,
) -> AppResult<Vec<AttendanceLogDto>> {
    let rows: Vec<AttendanceRow> = sqlx::query_as(
        "SELECT a.id, a.employee_id, e.employee_code, e.full_name AS employee_name, \
                a.scheduled_outlet_id, a.actual_clock_in_outlet_id, a.shift_work_date, \
                a.clock_in_at, a.clock_out_at, a.source::text AS source, \
                a.selfie_asset_id, a.missing_clockout, a.late_minutes, a.notes \
         FROM attendance_logs a \
         JOIN employees e ON e.id = a.employee_id \
         WHERE a.tenant_id = $1 AND a.shift_work_date >= $2 AND a.shift_work_date <= $3 \
           AND ($4::uuid IS NULL OR a.actual_clock_in_outlet_id = $4 OR a.scheduled_outlet_id = $4) \
         ORDER BY a.shift_work_date DESC, a.created_at DESC LIMIT 200",
    )
    .bind(tenant_id)
    .bind(date_from)
    .bind(date_to)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| AttendanceLogDto {
            id: r.id,
            employee_id: r.employee_id,
            employee_code: r.employee_code,
            employee_name: r.employee_name,
            scheduled_outlet_id: r.scheduled_outlet_id,
            actual_clock_in_outlet_id: r.actual_clock_in_outlet_id,
            shift_work_date: r.shift_work_date,
            clock_in_at: r.clock_in_at,
            clock_out_at: r.clock_out_at,
            source: r.source,
            selfie_asset_id: r.selfie_asset_id,
            missing_clockout: r.missing_clockout,
            late_minutes: r.late_minutes,
            notes: r.notes,
        })
        .collect())
}

pub async fn record_manual_attendance_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &ManualAttendanceRequest,
) -> AppResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO attendance_logs \
         (id, tenant_id, employee_id, scheduled_outlet_id, actual_clock_in_outlet_id, \
          shift_work_date, clock_in_at, clock_out_at, source, missing_clockout, late_minutes, notes) \
         VALUES ($1,$2,$3,$4,$4,$5,$6,$7,'SUPERVISOR_MANUAL'::attendance_source,$8,$9,$10)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.employee_id)
    .bind(req.outlet_id)
    .bind(req.shift_work_date)
    .bind(req.clock_in_at)
    .bind(req.clock_out_at)
    .bind(req.missing_clockout.unwrap_or(false))
    .bind(req.late_minutes.unwrap_or(0).max(0))
    .bind(req.notes.as_deref().map(str::trim))
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_lite_usage_in_tx(tx, tenant_id).await?;
    Ok(id)
}
