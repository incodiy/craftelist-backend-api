use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::hr_full_types::{
    mark_hr_full_usage_in_tx, CreateLeaveRequest, CreateLeaveTypeRequest, CreateOvertimeRequest,
    LeaveRequestDto, LeaveTypeDto, OvertimeRequestDto, RequestDecisionInput,
};
use crate::services::hr_types::map_hr_db_err;

pub async fn list_leave_types_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<LeaveTypeDto>> {
    let rows: Vec<(Uuid, String, String, bool, i32, bool)> = sqlx::query_as(
        "SELECT id, code, name, is_paid, annual_quota_days, is_active \
         FROM leave_types WHERE tenant_id = $1 AND deleted_at IS NULL ORDER BY code ASC",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| LeaveTypeDto {
            id: r.0,
            code: r.1,
            name: r.2,
            is_paid: r.3,
            annual_quota_days: r.4,
            is_active: r.5,
        })
        .collect())
}

pub async fn create_leave_type_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateLeaveTypeRequest,
) -> AppResult<LeaveTypeDto> {
    let code = req.code.trim().to_ascii_uppercase();
    let name = req.name.trim().to_owned();
    if code.is_empty() || name.is_empty() {
        return Err(AppError::validation("code", "Kode dan nama jenis cuti wajib diisi"));
    }
    if req.annual_quota_days < 0 {
        return Err(AppError::validation("annual_quota_days", "Kuota cuti tidak boleh negatif"));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO leave_types (id, tenant_id, code, name, is_paid, annual_quota_days, is_active) \
         VALUES ($1,$2,$3,$4,$5,$6,TRUE)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&code)
    .bind(&name)
    .bind(req.is_paid)
    .bind(req.annual_quota_days)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_full_usage_in_tx(tx, tenant_id).await?;
    Ok(LeaveTypeDto {
        id,
        code,
        name,
        is_paid: req.is_paid,
        annual_quota_days: req.annual_quota_days,
        is_active: true,
    })
}

pub async fn list_leave_requests_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    status_filter: Option<&str>,
) -> AppResult<Vec<LeaveRequestDto>> {
    type Row = (
        Uuid, Uuid, String, String, Uuid, String, NaiveDate, NaiveDate,
        Decimal, String, Option<String>, Option<Uuid>, Option<DateTime<Utc>>, DateTime<Utc>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT lr.id, lr.employee_id, e.employee_code, e.full_name, \
                lr.leave_type_id, lt.name, lr.start_date, lr.end_date, lr.total_days, \
                lr.status::text, lr.reason, lr.attachment_asset_id, lr.approved_at, lr.created_at \
         FROM leave_requests lr \
         JOIN employees e ON e.id = lr.employee_id \
         JOIN leave_types lt ON lt.id = lr.leave_type_id \
         WHERE lr.tenant_id = $1 AND ($2::text IS NULL OR lr.status::text = $2) \
         ORDER BY lr.created_at DESC LIMIT 200",
    )
    .bind(tenant_id)
    .bind(status_filter)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| LeaveRequestDto {
            id: r.0,
            employee_id: r.1,
            employee_code: r.2,
            employee_name: r.3,
            leave_type_id: r.4,
            leave_type_name: r.5,
            start_date: r.6,
            end_date: r.7,
            total_days: r.8,
            status: r.9,
            reason: r.10,
            attachment_asset_id: r.11,
            approved_at: r.12,
            created_at: r.13,
        })
        .collect())
}

pub async fn create_leave_request_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateLeaveRequest,
) -> AppResult<Uuid> {
    if req.end_date < req.start_date {
        return Err(AppError::validation("end_date", "Tanggal selesai tidak boleh sebelum tanggal mulai"));
    }
    if req.total_days <= Decimal::ZERO {
        return Err(AppError::validation("total_days", "Jumlah hari cuti harus lebih dari 0"));
    }
    if let Some(att_id) = req.attachment_asset_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM private_assets WHERE id = $1 AND tenant_id = $2 \
             AND asset_kind = 'LEAVE_ATTACHMENT'::private_asset_kind",
        )
        .bind(att_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
        if ok.is_none() {
            return Err(AppError::validation("attachment_asset_id", "Lampiran cuti tidak valid"));
        }
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO leave_requests \
         (id, tenant_id, employee_id, leave_type_id, start_date, end_date, total_days, status, reason, attachment_asset_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,'PENDING'::leave_request_status,$8,$9)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.employee_id)
    .bind(req.leave_type_id)
    .bind(req.start_date)
    .bind(req.end_date)
    .bind(req.total_days)
    .bind(req.reason.as_deref().map(str::trim))
    .bind(req.attachment_asset_id)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_full_usage_in_tx(tx, tenant_id).await?;
    Ok(id)
}

pub async fn decide_leave_request_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    id: Uuid,
    input: &RequestDecisionInput,
) -> AppResult<()> {
    let next = input.status.trim().to_ascii_uppercase();
    if !matches!(next.as_str(), "APPROVED" | "REJECTED" | "CANCELLED") {
        return Err(AppError::validation("status", "Status keputusan harus APPROVED, REJECTED, atau CANCELLED"));
    }
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT status::text FROM leave_requests WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (current,) = row.ok_or_else(|| AppError::NotFound("Pengajuan cuti tidak ditemukan".to_owned()))?;
    if current != "PENDING" {
        return Err(AppError::Conflict(format!(
            "Pengajuan cuti berstatus {current} tidak dapat diubah ke {next}"
        )));
    }
    sqlx::query(
        "UPDATE leave_requests SET status = $2::leave_request_status, \
         approved_by_user_id = $3, approved_at = NOW(), \
         reason = COALESCE(NULLIF($4, ''), reason) \
         WHERE id = $1",
    )
    .bind(id)
    .bind(&next)
    .bind(actor_user_id)
    .bind(input.notes.as_deref().unwrap_or("").trim())
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(())
}

pub async fn list_overtime_requests_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    status_filter: Option<&str>,
) -> AppResult<Vec<OvertimeRequestDto>> {
    type Row = (
        Uuid, Uuid, String, String, NaiveDate, Decimal, Decimal,
        String, Option<String>, Option<DateTime<Utc>>, DateTime<Utc>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT o.id, o.employee_id, e.employee_code, e.full_name, o.work_date, \
                o.hours, o.multiplier, o.status::text, o.notes, o.approved_at, o.created_at \
         FROM overtime_requests o \
         JOIN employees e ON e.id = o.employee_id \
         WHERE o.tenant_id = $1 AND ($2::text IS NULL OR o.status::text = $2) \
         ORDER BY o.work_date DESC, o.created_at DESC LIMIT 200",
    )
    .bind(tenant_id)
    .bind(status_filter)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| OvertimeRequestDto {
            id: r.0,
            employee_id: r.1,
            employee_code: r.2,
            employee_name: r.3,
            work_date: r.4,
            hours: r.5,
            multiplier: r.6,
            status: r.7,
            notes: r.8,
            approved_at: r.9,
            created_at: r.10,
        })
        .collect())
}

pub async fn create_overtime_request_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateOvertimeRequest,
) -> AppResult<Uuid> {
    if req.hours <= Decimal::ZERO {
        return Err(AppError::validation("hours", "Jam lembur harus lebih dari 0"));
    }
    let mult = req.multiplier.unwrap_or_else(|| Decimal::new(15, 1));
    if mult < Decimal::ONE {
        return Err(AppError::validation("multiplier", "Pengali lembur minimal 1.0"));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO overtime_requests (id, tenant_id, employee_id, work_date, hours, multiplier, status, notes) \
         VALUES ($1,$2,$3,$4,$5,$6,'PENDING'::overtime_request_status,$7)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.employee_id)
    .bind(req.work_date)
    .bind(req.hours)
    .bind(mult)
    .bind(req.notes.as_deref().map(str::trim))
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    mark_hr_full_usage_in_tx(tx, tenant_id).await?;
    Ok(id)
}

pub async fn decide_overtime_request_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    id: Uuid,
    input: &RequestDecisionInput,
) -> AppResult<()> {
    let next = input.status.trim().to_ascii_uppercase();
    if !matches!(next.as_str(), "APPROVED" | "REJECTED") {
        return Err(AppError::validation("status", "Status keputusan lembur harus APPROVED atau REJECTED"));
    }
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT status::text FROM overtime_requests WHERE id = $1 AND tenant_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    let (current,) = row.ok_or_else(|| AppError::NotFound("Pengajuan lembur tidak ditemukan".to_owned()))?;
    if current != "PENDING" {
        return Err(AppError::Conflict(format!(
            "Pengajuan lembur berstatus {current} tidak dapat diubah ke {next}"
        )));
    }
    sqlx::query(
        "UPDATE overtime_requests SET status = $2::overtime_request_status, \
         approved_by_user_id = $3, approved_at = NOW(), \
         notes = COALESCE(NULLIF($4, ''), notes) \
         WHERE id = $1",
    )
    .bind(id)
    .bind(&next)
    .bind(actor_user_id)
    .bind(input.notes.as_deref().unwrap_or("").trim())
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    Ok(())
}
