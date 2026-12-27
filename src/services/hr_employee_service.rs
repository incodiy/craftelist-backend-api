use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::mask_pii_hint;
use rust_decimal::Decimal;
use sqlx::{FromRow, Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::security::crypto::encrypt_secret;
use crate::security::password::hash_pin;
use crate::services::hr_types::{
    generate_opaque_token, map_hr_db_err, mark_hr_lite_usage_in_tx, sha256_hex,
    validate_employee_status, validate_ptkp, CreateEmployeeRequest, EmployeeDto,
    EmployeeQrTokenDto, UpdateEmployeeRequest,
};

#[derive(FromRow)]
struct EmployeeRow {
    id: Uuid,
    user_id: Option<Uuid>,
    home_outlet_id: Option<Uuid>,
    cost_center_outlet_id: Option<Uuid>,
    department_id: Uuid,
    department_name: Option<String>,
    job_position_id: Uuid,
    job_position_name: Option<String>,
    employee_code: String,
    full_name: String,
    employment_status: String,
    joined_date: NaiveDate,
    resigned_date: Option<NaiveDate>,
    ptkp_status: String,
    base_salary: Decimal,
    nik_hint: Option<String>,
    npwp_hint: Option<String>,
    bank_account_hint: Option<String>,
    has_kiosk_pin: bool,
    has_kiosk_qr: bool,
    pin_locked_until: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

fn map_emp(r: EmployeeRow) -> EmployeeDto {
    EmployeeDto {
        id: r.id,
        user_id: r.user_id,
        home_outlet_id: r.home_outlet_id,
        cost_center_outlet_id: r.cost_center_outlet_id,
        department_id: r.department_id,
        department_name: r.department_name,
        job_position_id: r.job_position_id,
        job_position_name: r.job_position_name,
        employee_code: r.employee_code,
        full_name: r.full_name,
        employment_status: r.employment_status,
        joined_date: r.joined_date,
        resigned_date: r.resigned_date,
        ptkp_status: r.ptkp_status,
        base_salary: r.base_salary,
        nik_hint: r.nik_hint,
        npwp_hint: r.npwp_hint,
        bank_account_hint: r.bank_account_hint,
        has_kiosk_pin: r.has_kiosk_pin,
        has_kiosk_qr: r.has_kiosk_qr,
        pin_locked_until: r.pin_locked_until,
        created_at: r.created_at,
    }
}

fn enc_opt(key: &[u8; 32], raw: Option<&str>) -> AppResult<(Option<Vec<u8>>, Option<String>)> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => {
            let ct = encrypt_secret(key, v)?;
            Ok((Some(ct.into_bytes()), Some(mask_pii_hint(v, 4))))
        }
        None => Ok((None, None)),
    }
}

pub async fn list_employees_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    department_id: Option<Uuid>,
    status: Option<&str>,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<EmployeeDto>, i64)> {
    let offset = (page - 1) * per_page;
    let total: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM employees e \
         WHERE e.tenant_id = $1 AND e.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR e.home_outlet_id = $2 OR e.cost_center_outlet_id = $2) \
           AND ($3::uuid IS NULL OR e.department_id = $3) \
           AND ($4::text IS NULL OR e.employment_status::text = $4)",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(department_id)
    .bind(status)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    let rows: Vec<EmployeeRow> = sqlx::query_as(
        "SELECT e.id, e.user_id, e.home_outlet_id, e.cost_center_outlet_id, \
                e.department_id, d.name AS department_name, \
                e.job_position_id, jp.name AS job_position_name, \
                e.employee_code, e.full_name, e.employment_status::text AS employment_status, \
                e.joined_date, e.resigned_date, e.ptkp_status, e.base_salary, \
                e.nik_hint, e.npwp_hint, e.bank_account_hint, \
                (e.kiosk_pin_hash IS NOT NULL) AS has_kiosk_pin, \
                (e.kiosk_qr_token_hash IS NOT NULL) AS has_kiosk_qr, \
                e.pin_locked_until, e.created_at \
         FROM employees e \
         LEFT JOIN departments d ON d.id = e.department_id \
         LEFT JOIN job_positions jp ON jp.id = e.job_position_id \
         WHERE e.tenant_id = $1 AND e.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR e.home_outlet_id = $2 OR e.cost_center_outlet_id = $2) \
           AND ($3::uuid IS NULL OR e.department_id = $3) \
           AND ($4::text IS NULL OR e.employment_status::text = $4) \
         ORDER BY e.employee_code ASC LIMIT $5 OFFSET $6",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(department_id)
    .bind(status)
    .bind(per_page)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    Ok((rows.into_iter().map(map_emp).collect(), total.0))
}

pub async fn get_employee_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<EmployeeDto> {
    let row: Option<EmployeeRow> = sqlx::query_as(
        "SELECT e.id, e.user_id, e.home_outlet_id, e.cost_center_outlet_id, \
                e.department_id, d.name AS department_name, \
                e.job_position_id, jp.name AS job_position_name, \
                e.employee_code, e.full_name, e.employment_status::text AS employment_status, \
                e.joined_date, e.resigned_date, e.ptkp_status, e.base_salary, \
                e.nik_hint, e.npwp_hint, e.bank_account_hint, \
                (e.kiosk_pin_hash IS NOT NULL) AS has_kiosk_pin, \
                (e.kiosk_qr_token_hash IS NOT NULL) AS has_kiosk_qr, \
                e.pin_locked_until, e.created_at \
         FROM employees e \
         LEFT JOIN departments d ON d.id = e.department_id \
         LEFT JOIN job_positions jp ON jp.id = e.job_position_id \
         WHERE e.id = $1 AND e.tenant_id = $2 AND e.deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    row.map(map_emp)
        .ok_or_else(|| AppError::NotFound("Data karyawan tidak ditemukan".to_owned()))
}

pub async fn create_employee_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    enc_key: &[u8; 32],
    max_employees: Option<u64>,
    req: &CreateEmployeeRequest,
) -> AppResult<EmployeeDto> {
    if let Some(limit) = max_employees {
        let cur: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM employees WHERE tenant_id = $1 AND deleted_at IS NULL AND employment_status = 'ACTIVE'",
        )
        .bind(tenant_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_hr_db_err)?;
        if cur.0 >= limit as i64 {
            return Err(AppError::forbidden_code(
                "EMPLOYEE_QUOTA_REACHED",
                format!("Kuota karyawan aktif paket tercapai ({}/{limit})", cur.0),
            ));
        }
    }

    let code = req.employee_code.trim().to_ascii_uppercase();
    let full_name = req.full_name.trim();
    if code.is_empty() || full_name.is_empty() {
        return Err(AppError::validation(
            "employee_code",
            "Kode dan nama lengkap karyawan wajib diisi",
        ));
    }
    let status = validate_employee_status(req.employment_status.as_deref().unwrap_or("ACTIVE"))?;
    let ptkp = validate_ptkp(req.ptkp_status.as_deref().unwrap_or("TK/0"))?;
    let base_salary = req.base_salary.unwrap_or(Decimal::ZERO);
    if base_salary < Decimal::ZERO {
        return Err(AppError::validation("base_salary", "Gaji pokok tidak boleh negatif"));
    }

    let (nik_enc, nik_hint) = enc_opt(enc_key, req.nik.as_deref())?;
    let (npwp_enc, npwp_hint) = enc_opt(enc_key, req.npwp.as_deref())?;
    let (bank_enc, bank_hint) = enc_opt(enc_key, req.bank_account.as_deref())?;
    let pin_hash = match req.kiosk_pin.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => Some(hash_pin(p)?),
        None => None,
    };

    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO employees \
         (id, tenant_id, user_id, home_outlet_id, cost_center_outlet_id, department_id, job_position_id, \
          employee_code, full_name, employment_status, joined_date, ptkp_status, base_salary, \
          nik_encrypted, npwp_encrypted, bank_account_encrypted, nik_hint, npwp_hint, bank_account_hint, \
          kiosk_pin_hash) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::employee_status,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.user_id)
    .bind(req.home_outlet_id)
    .bind(req.cost_center_outlet_id)
    .bind(req.department_id)
    .bind(req.job_position_id)
    .bind(&code)
    .bind(full_name)
    .bind(&status)
    .bind(req.joined_date)
    .bind(&ptkp)
    .bind(base_salary)
    .bind(nik_enc)
    .bind(npwp_enc)
    .bind(bank_enc)
    .bind(nik_hint)
    .bind(npwp_hint)
    .bind(bank_hint)
    .bind(pin_hash)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    mark_hr_lite_usage_in_tx(tx, tenant_id).await?;
    get_employee_in_tx(tx, tenant_id, id).await
}

/// Anti-silent-reset PATCH: optional fields left `None` strictly preserve existing DB values.
pub async fn update_employee_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    enc_key: &[u8; 32],
    req: &UpdateEmployeeRequest,
) -> AppResult<EmployeeDto> {
    let exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM employees WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE")
            .bind(id)
            .bind(tenant_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_hr_db_err)?;
    if exists.is_none() {
        return Err(AppError::NotFound("Data karyawan tidak ditemukan".to_owned()));
    }

    let status = match req.employment_status.as_deref() {
        Some(s) => Some(validate_employee_status(s)?),
        None => None,
    };
    let ptkp = match req.ptkp_status.as_deref() {
        Some(p) => Some(validate_ptkp(p)?),
        None => None,
    };
    if let Some(sal) = req.base_salary {
        if sal < Decimal::ZERO {
            return Err(AppError::validation("base_salary", "Gaji pokok tidak boleh negatif"));
        }
    }
    let (nik_enc, nik_hint) = enc_opt(enc_key, req.nik.as_deref())?;
    let (npwp_enc, npwp_hint) = enc_opt(enc_key, req.npwp.as_deref())?;
    let (bank_enc, bank_hint) = enc_opt(enc_key, req.bank_account.as_deref())?;
    let pin_hash = match req.kiosk_pin.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => Some(hash_pin(p)?),
        None => None,
    };
    let full_name = req.full_name.as_deref().map(str::trim).filter(|s| !s.is_empty());

    sqlx::query(
        "UPDATE employees SET \
           home_outlet_id = CASE WHEN $3::bool THEN NULL ELSE COALESCE($4, home_outlet_id) END, \
           cost_center_outlet_id = CASE WHEN $5::bool THEN NULL ELSE COALESCE($6, cost_center_outlet_id) END, \
           department_id = COALESCE($7, department_id), \
           job_position_id = COALESCE($8, job_position_id), \
           full_name = COALESCE($9, full_name), \
           employment_status = COALESCE($10::employee_status, employment_status), \
           resigned_date = COALESCE($11, resigned_date), \
           ptkp_status = COALESCE($12, ptkp_status), \
           base_salary = COALESCE($13, base_salary), \
           nik_encrypted = COALESCE($14, nik_encrypted), \
           nik_hint = COALESCE($15, nik_hint), \
           npwp_encrypted = COALESCE($16, npwp_encrypted), \
           npwp_hint = COALESCE($17, npwp_hint), \
           bank_account_encrypted = COALESCE($18, bank_account_encrypted), \
           bank_account_hint = COALESCE($19, bank_account_hint), \
           kiosk_pin_hash = COALESCE($20, kiosk_pin_hash), \
           failed_pin_attempts = CASE WHEN $20 IS NOT NULL THEN 0 ELSE failed_pin_attempts END, \
           pin_locked_until = CASE WHEN $20 IS NOT NULL THEN NULL ELSE pin_locked_until END \
         WHERE id = $1 AND tenant_id = $2",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(req.clear_home_outlet.unwrap_or(false))
    .bind(req.home_outlet_id)
    .bind(req.clear_cost_center_outlet.unwrap_or(false))
    .bind(req.cost_center_outlet_id)
    .bind(req.department_id)
    .bind(req.job_position_id)
    .bind(full_name)
    .bind(status)
    .bind(req.resigned_date)
    .bind(ptkp)
    .bind(req.base_salary)
    .bind(nik_enc)
    .bind(nik_hint)
    .bind(npwp_enc)
    .bind(npwp_hint)
    .bind(bank_enc)
    .bind(bank_hint)
    .bind(pin_hash)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;

    get_employee_in_tx(tx, tenant_id, id).await
}

pub async fn rotate_employee_qr_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<EmployeeQrTokenDto> {
    let raw = generate_opaque_token("empqr");
    let hash = sha256_hex(&raw);
    let res = sqlx::query(
        "UPDATE employees SET kiosk_qr_token_hash = $3 WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&hash)
    .execute(&mut **tx)
    .await
    .map_err(map_hr_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Data karyawan tidak ditemukan".to_owned()));
    }
    Ok(EmployeeQrTokenDto {
        employee_id: id,
        qr_token_once: raw,
    })
}
