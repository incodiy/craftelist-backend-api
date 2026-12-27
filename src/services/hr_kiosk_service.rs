use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use craftelist_core::{compute_attendance_timing, next_pin_lockout_state, ShiftTiming};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::security::password::verify_pin;
use crate::services::hr_types::{
    map_hr_db_err, mark_hr_lite_usage_in_tx, sha256_hex, KioskClockRequest, KioskClockResultDto,
    KioskScheduleEntryDto, MAX_PIN_FAILURES, PIN_LOCKOUT_MINUTES,
};

#[derive(Debug, Clone)]
pub struct ResolvedKioskDevice {
    pub device_id: Uuid,
    pub tenant_id: Uuid,
    pub outlet_id: Uuid,
    pub device_name: String,
    pub is_active: bool,
    pub revoked_at: Option<DateTime<Utc>>,
}

fn tz_offset_hours(tz: &str) -> i64 {
    match tz {
        "Asia/Makassar" | "Asia/Singapore" | "Asia/Kuala_Lumpur" => 8,
        "Asia/Jayapura" => 9,
        "UTC" => 0,
        _ => 7,
    }
}

pub fn utc_to_local_naive(utc: DateTime<Utc>, tz: &str) -> NaiveDateTime {
    (utc + Duration::hours(tz_offset_hours(tz))).naive_utc()
}

pub async fn resolve_kiosk_device_in_auth_tx(
    tx: &mut Transaction<'_, Postgres>,
    raw_token: &str,
) -> AppResult<ResolvedKioskDevice> {
    let token_hash = sha256_hex(raw_token.trim());
    type KioskRow = (Uuid, Uuid, Uuid, String, bool, Option<DateTime<Utc>>);
    let row: Option<KioskRow> = sqlx::query_as(
        "SELECT device_id, tenant_id, outlet_id, device_name, is_active, revoked_at \
         FROM resolve_kiosk_device_by_token_hash($1)",
    )
    .bind(&token_hash)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let dev = row
        .ok_or_else(|| AppError::Unauthorized("Token perangkat kiosk tidak valid".to_owned()))?;
    if !dev.4 || dev.5.is_some() {
        return Err(AppError::Unauthorized(
            "Perangkat kiosk sudah dinonaktifkan atau dicabut".to_owned(),
        ));
    }
    Ok(ResolvedKioskDevice {
        device_id: dev.0,
        tenant_id: dev.1,
        outlet_id: dev.2,
        device_name: dev.3,
        is_active: dev.4,
        revoked_at: dev.5,
    })
}

/// Strictly minimal, zero-PII daily schedule scoped ONLY to the kiosk device's outlet.
pub async fn load_kiosk_schedule_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    dev: &ResolvedKioskDevice,
) -> AppResult<Vec<KioskScheduleEntryDto>> {
    let (tz,): (String,) = sqlx::query_as("SELECT timezone FROM tenants WHERE id = $1")
        .bind(dev.tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
    let today = utc_to_local_naive(Utc::now(), &tz).date();
    let yesterday = today.pred_opt().unwrap_or(today);

    type KRow = (Uuid, String, String, String, NaiveTime, NaiveTime, bool, NaiveDate, bool, bool);
    let rows: Vec<KRow> = sqlx::query_as(
        "SELECT e.id, e.employee_code, e.full_name, st.name, st.start_time, st.end_time, \
                st.crosses_midnight, s.work_date, \
                EXISTS(SELECT 1 FROM attendance_logs a WHERE a.tenant_id = s.tenant_id \
                       AND a.employee_id = s.employee_id AND a.shift_work_date = s.work_date \
                       AND a.clock_in_at IS NOT NULL) AS already_in, \
                EXISTS(SELECT 1 FROM attendance_logs a WHERE a.tenant_id = s.tenant_id \
                       AND a.employee_id = s.employee_id AND a.shift_work_date = s.work_date \
                       AND a.clock_out_at IS NOT NULL) AS already_out \
         FROM employee_schedules s \
         JOIN employees e ON e.id = s.employee_id AND e.deleted_at IS NULL AND e.employment_status = 'ACTIVE' \
         JOIN work_shift_templates st ON st.id = s.shift_template_id \
         WHERE s.tenant_id = $1 AND s.outlet_id = $2 \
           AND (s.work_date = $3 OR (s.work_date = $4 AND st.crosses_midnight = TRUE)) \
         ORDER BY s.work_date DESC, st.start_time ASC, e.full_name ASC",
    )
    .bind(dev.tenant_id)
    .bind(dev.outlet_id)
    .bind(today)
    .bind(yesterday)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    let _ = sqlx::query("UPDATE outlet_kiosk_devices SET last_seen_at = NOW() WHERE id = $1")
        .bind(dev.device_id)
        .execute(&mut **tx)
        .await;

    Ok(rows
        .into_iter()
        .map(|r| KioskScheduleEntryDto {
            employee_id: r.0,
            employee_code: r.1,
            full_name: r.2,
            shift_name: r.3,
            start_time: r.4.format("%H:%M").to_string(),
            end_time: r.5.format("%H:%M").to_string(),
            crosses_midnight: r.6,
            work_date: r.7,
            already_clocked_in: r.8,
            already_clocked_out: r.9,
        })
        .collect())
}

pub enum KioskClockOutcome {
    Recorded(KioskClockResultDto),
    InvalidCredential { locked: bool },
}

struct ClockEventCtx<'a> {
    action: &'a str,
    method: &'a str,
    scheduled_outlet: Option<Uuid>,
    shift_work_date: NaiveDate,
    late_minutes: i32,
    now: DateTime<Utc>,
}

pub async fn record_kiosk_clock_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    dev: &ResolvedKioskDevice,
    req: &KioskClockRequest,
) -> AppResult<KioskClockOutcome> {
    let action = req.action.trim().to_ascii_uppercase();
    if !matches!(action.as_str(), "CLOCK_IN" | "CLOCK_OUT") {
        return Err(AppError::validation(
            "action",
            "Aksi absensi harus CLOCK_IN atau CLOCK_OUT",
        ));
    }
    let method = req.auth_method.trim().to_ascii_uppercase();
    if !matches!(method.as_str(), "KIOSK_PIN" | "KIOSK_QR") {
        return Err(AppError::validation(
            "auth_method",
            "Metode verifikasi harus KIOSK_PIN atau KIOSK_QR",
        ));
    }

    let selfie_ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM private_assets WHERE id = $1 AND tenant_id = $2 \
         AND asset_kind = 'ATTENDANCE_SELFIE'::private_asset_kind",
    )
    .bind(req.selfie_asset_id)
    .bind(dev.tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if selfie_ok.is_none() {
        return Err(AppError::validation(
            "selfie_asset_id",
            "Foto selfie absensi wajib diunggah sebagai aset privat ATTENDANCE_SELFIE",
        ));
    }

    type EmpPinRow = (Option<String>, Option<String>, i32, Option<DateTime<Utc>>);
    let emp: Option<EmpPinRow> = sqlx::query_as(
        "SELECT kiosk_pin_hash, kiosk_qr_token_hash, failed_pin_attempts, pin_locked_until \
         FROM employees WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL \
           AND employment_status = 'ACTIVE' FOR UPDATE",
    )
    .bind(req.employee_id)
    .bind(dev.tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (pin_hash, qr_hash, failed_cnt, locked_until) =
        emp.ok_or_else(|| AppError::NotFound("Karyawan aktif tidak ditemukan".to_owned()))?;

    let now = Utc::now();
    if let Some(until) = locked_until {
        if until > now {
            return Err(AppError::forbidden_code(
                "PIN_LOCKED",
                "PIN karyawan terkunci sementara karena terlalu banyak percobaan gagal.",
            ));
        }
    }

    let verified = if method == "KIOSK_PIN" {
        match pin_hash.as_deref() {
            Some(h) => verify_pin(&req.pin_or_qr, h).unwrap_or(false),
            None => false,
        }
    } else {
        match qr_hash.as_deref() {
            Some(h) => sha256_hex(req.pin_or_qr.trim()) == h.trim(),
            None => false,
        }
    };

    if !verified {
        let (next_fail, should_lock) = next_pin_lockout_state(failed_cnt, MAX_PIN_FAILURES);
        let next_lock = should_lock.then(|| now + Duration::minutes(PIN_LOCKOUT_MINUTES));
        sqlx::query(
            "UPDATE employees SET failed_pin_attempts = $2, pin_locked_until = $3 WHERE id = $1",
        )
        .bind(req.employee_id)
        .bind(next_fail)
        .bind(next_lock)
        .execute(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
        // Return Ok(InvalidCredential) so caller commits the incremented failure/lockout counters!
        return Ok(KioskClockOutcome::InvalidCredential { locked: should_lock });
    }

    sqlx::query(
        "UPDATE employees SET failed_pin_attempts = 0, pin_locked_until = NULL WHERE id = $1",
    )
    .bind(req.employee_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    let (tz,): (String,) = sqlx::query_as("SELECT timezone FROM tenants WHERE id = $1")
        .bind(dev.tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
    let local_now = utc_to_local_naive(now, &tz);
    let today = local_now.date();
    let yesterday = today.pred_opt().unwrap_or(today);

    let shift_opt: Option<(Uuid, NaiveTime, NaiveTime, bool, i32)> = sqlx::query_as(
        "SELECT s.outlet_id, st.start_time, st.end_time, st.crosses_midnight, st.grace_minutes_late \
         FROM employee_schedules s \
         JOIN work_shift_templates st ON st.id = s.shift_template_id \
         WHERE s.tenant_id = $1 AND s.employee_id = $2 \
           AND (s.work_date = $3 OR (s.work_date = $4 AND st.crosses_midnight = TRUE)) \
         ORDER BY (s.work_date = $3) DESC, s.work_date DESC LIMIT 1",
    )
    .bind(dev.tenant_id)
    .bind(req.employee_id)
    .bind(today)
    .bind(yesterday)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    let (scheduled_outlet, shift_work_date, late_minutes) = match shift_opt {
        Some((so, start_t, end_t, crosses, grace)) => {
            let calc = compute_attendance_timing(
                local_now,
                ShiftTiming {
                    start_time: start_t,
                    end_time: end_t,
                    crosses_midnight: crosses,
                    grace_minutes_late: grace,
                },
            );
            (Some(so), calc.shift_work_date, calc.late_minutes)
        }
        None => (Some(dev.outlet_id), today, 0),
    };

    let _ = sqlx::query("UPDATE outlet_kiosk_devices SET last_seen_at = NOW() WHERE id = $1")
        .bind(dev.device_id)
        .execute(&mut **tx)
        .await;

    let log_id = persist_clock_event(
        tx,
        dev,
        req,
        &ClockEventCtx {
            action: &action,
            method: &method,
            scheduled_outlet,
            shift_work_date,
            late_minutes,
            now,
        },
    )
    .await?;

    mark_hr_lite_usage_in_tx(tx, dev.tenant_id).await?;
    let out_late = if action == "CLOCK_IN" { late_minutes } else { 0 };
    Ok(KioskClockOutcome::Recorded(KioskClockResultDto {
        attendance_log_id: log_id,
        action,
        shift_work_date,
        late_minutes: out_late,
        recorded_at: now,
    }))
}

async fn persist_clock_event(
    tx: &mut Transaction<'_, Postgres>,
    dev: &ResolvedKioskDevice,
    req: &KioskClockRequest,
    ev: &ClockEventCtx<'_>,
) -> AppResult<Uuid> {
    if ev.action == "CLOCK_IN" {
        let new_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO attendance_logs \
             (id, tenant_id, employee_id, scheduled_outlet_id, actual_clock_in_outlet_id, kiosk_device_id, \
              shift_work_date, clock_in_at, source, selfie_asset_id, late_minutes, notes) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::attendance_source,$10,$11,$12)",
        )
        .bind(new_id)
        .bind(dev.tenant_id)
        .bind(req.employee_id)
        .bind(ev.scheduled_outlet)
        .bind(dev.outlet_id)
        .bind(dev.device_id)
        .bind(ev.shift_work_date)
        .bind(ev.now)
        .bind(ev.method)
        .bind(req.selfie_asset_id)
        .bind(ev.late_minutes)
        .bind(req.notes.as_deref().map(str::trim))
        .execute(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
        return Ok(new_id);
    }

    let open_log: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM attendance_logs WHERE tenant_id = $1 AND employee_id = $2 \
         AND shift_work_date = $3 AND clock_out_at IS NULL ORDER BY created_at DESC LIMIT 1",
    )
    .bind(dev.tenant_id)
    .bind(req.employee_id)
    .bind(ev.shift_work_date)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if let Some((existing_id,)) = open_log {
        sqlx::query(
            "UPDATE attendance_logs SET clock_out_at = $2, missing_clockout = FALSE WHERE id = $1",
        )
        .bind(existing_id)
        .bind(ev.now)
        .execute(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
        return Ok(existing_id);
    }

    let new_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO attendance_logs \
         (id, tenant_id, employee_id, scheduled_outlet_id, actual_clock_in_outlet_id, kiosk_device_id, \
          shift_work_date, clock_out_at, source, selfie_asset_id, notes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9::attendance_source,$10,$11)",
    )
    .bind(new_id)
    .bind(dev.tenant_id)
    .bind(req.employee_id)
    .bind(ev.scheduled_outlet)
    .bind(dev.outlet_id)
    .bind(dev.device_id)
    .bind(ev.shift_work_date)
    .bind(ev.now)
    .bind(ev.method)
    .bind(req.selfie_asset_id)
    .bind(req.notes.as_deref().map(str::trim))
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(new_id)
}
