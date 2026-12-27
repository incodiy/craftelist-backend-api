use chrono::{NaiveDate, NaiveTime};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::{AppError, AppResult};
use craftelist_api::security::crypto::encrypt_secret;
use craftelist_api::security::password::hash_pin;
use craftelist_core::mask_pii_hint;

use crate::f1_f2::SeedTenantContext;

struct ShiftSeed<'a> {
    code: &'a str,
    name: &'a str,
    start: (u32, u32),
    end: (u32, u32),
    crosses: bool,
    grace: i32,
    brk: i32,
}

struct EmpSeed<'a> {
    code: &'a str,
    full_name: &'a str,
    ptkp: &'a str,
    salary: &'a str,
    nik: &'a str,
    cost_center_outlet: Option<Uuid>,
}

/// Idempotent Wave B HR LITE demo seeder for `oven-ibu` (`SEEDER-SPEC.md`).
/// Reads `DATA_ENCRYPTION_KEY_BASE64` from env; sets demo kiosk PIN only when `SEED_HR_DEMO_PIN` is provided.
pub async fn run_hr_lite_seed(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;

    let raw_key = std::env::var("DATA_ENCRYPTION_KEY_BASE64")
        .map_err(|_| AppError::Internal("DATA_ENCRYPTION_KEY_BASE64 env wajib diisi untuk hr seed".to_owned()))?;
    let key_bytes = STANDARD
        .decode(raw_key.trim())
        .map_err(|_| AppError::Internal("DATA_ENCRYPTION_KEY_BASE64 harus format base64 valid".to_owned()))?;
    let enc_key: [u8; 32] = key_bytes
        .try_into()
        .map_err(|_| AppError::Internal("DATA_ENCRYPTION_KEY_BASE64 harus tepat 32 byte".to_owned()))?;

    let pin_hash = match std::env::var("SEED_HR_DEMO_PIN").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
        Some(pin) => Some(hash_pin(&pin)?),
        None => None,
    };

    let tid = tctx.oven_tenant_id;
    let owner = tctx.owner_id;
    let outlet = tctx.out_pusat_id;

    with_tenant_tx(pool, tid, owner, move |mut tx| async move {
        let today: NaiveDate = sqlx::query_scalar(
            "SELECT (NOW() AT TIME ZONE COALESCE(NULLIF(timezone, ''), 'Asia/Jakarta'))::date FROM tenants WHERE id = $1",
        )
        .bind(tid)
        .fetch_one(&mut *tx)
        .await?;
        let dept_prod = upsert_dept(&mut tx, tid, "PROD", "Produksi & Dapur").await?;
        let dept_foh = upsert_dept(&mut tx, tid, "FOH", "Pelayanan & Kasir").await?;

        let pos_baker = upsert_pos(&mut tx, tid, dept_prod, "BAKER", "Head Baker").await?;
        let pos_pastry = upsert_pos(&mut tx, tid, dept_prod, "PASTRY", "Pastry Cook").await?;
        let pos_cashier = upsert_pos(&mut tx, tid, dept_foh, "CASHIER", "Kasir & Pramuniaga").await?;

        let sh_pagi = upsert_shift(&mut tx, tid, &ShiftSeed { code: "PAGI", name: "Shift Pagi", start: (6, 0), end: (14, 0), crosses: false, grace: 10, brk: 45 }).await?;
        let sh_sore = upsert_shift(&mut tx, tid, &ShiftSeed { code: "SORE", name: "Shift Sore", start: (14, 0), end: (22, 0), crosses: false, grace: 10, brk: 45 }).await?;
        let sh_malam = upsert_shift(&mut tx, tid, &ShiftSeed { code: "MALAM", name: "Shift Oven Malam", start: (22, 0), end: (6, 0), crosses: true, grace: 15, brk: 60 }).await?;

        let emp_ctx = EmpUpsertCtx { tid, home_outlet: Some(outlet), pin_hash: pin_hash.as_deref(), key: &enc_key, joined: today };
        let e1 = upsert_emp(&mut tx, &emp_ctx, dept_prod, pos_baker, &EmpSeed { code: "EMP-001", full_name: "Budi Santoso", ptkp: "K/1", salary: "5500000", nik: "3174011203890001", cost_center_outlet: Some(outlet) }).await?;
        let e2 = upsert_emp(&mut tx, &emp_ctx, dept_prod, pos_pastry, &EmpSeed { code: "EMP-002", full_name: "Sari Wijaya", ptkp: "TK/0", salary: "4500000", nik: "3174015506920002", cost_center_outlet: None }).await?;
        let e3 = upsert_emp(&mut tx, &emp_ctx, dept_foh, pos_cashier, &EmpSeed { code: "EMP-003", full_name: "Rina Lestari", ptkp: "TK/0", salary: "3800000", nik: "3174014408950003", cost_center_outlet: Some(outlet) }).await?;

        upsert_sched(&mut tx, tid, e1, outlet, sh_pagi, today).await?;
        upsert_sched(&mut tx, tid, e2, outlet, sh_malam, today).await?;
        upsert_sched(&mut tx, tid, e3, outlet, sh_sore, today).await?;

        crate::hr_full::seed_hr_full_in_tx(&mut tx, tid, owner, outlet, e1, e2, today).await?;

        sqlx::query(
            "INSERT INTO tenant_module_usage (tenant_id, module_code, tier_level, has_historical_data) \
             VALUES ($1, 'hr', 'LITE'::module_usage_tier, TRUE) \
             ON CONFLICT (tenant_id, module_code, tier_level) DO NOTHING",
        )
        .bind(tid)
        .execute(&mut *tx)
        .await?;

        Ok(((), tx))
    })
    .await?;

    Ok(())
}

async fn upsert_dept(tx: &mut Transaction<'_, Postgres>, tid: Uuid, code: &str, name: &str) -> AppResult<Uuid> {
    if let Some((id,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM departments WHERE tenant_id = $1 AND code = $2 AND deleted_at IS NULL",
    ).bind(tid).bind(code).fetch_optional(&mut **tx).await? {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO departments (id, tenant_id, code, name, is_active) VALUES ($1,$2,$3,$4,TRUE)")
        .bind(id).bind(tid).bind(code).bind(name).execute(&mut **tx).await?;
    Ok(id)
}

async fn upsert_pos(tx: &mut Transaction<'_, Postgres>, tid: Uuid, dept_id: Uuid, code: &str, name: &str) -> AppResult<Uuid> {
    if let Some((id,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM job_positions WHERE tenant_id = $1 AND code = $2 AND deleted_at IS NULL",
    ).bind(tid).bind(code).fetch_optional(&mut **tx).await? {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO job_positions (id, tenant_id, department_id, code, name, is_active) VALUES ($1,$2,$3,$4,$5,TRUE)")
        .bind(id).bind(tid).bind(dept_id).bind(code).bind(name).execute(&mut **tx).await?;
    Ok(id)
}

async fn upsert_shift(tx: &mut Transaction<'_, Postgres>, tid: Uuid, s: &ShiftSeed<'_>) -> AppResult<Uuid> {
    if let Some((id,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM work_shift_templates WHERE tenant_id = $1 AND code = $2 AND deleted_at IS NULL",
    ).bind(tid).bind(s.code).fetch_optional(&mut **tx).await? {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO work_shift_templates (id, tenant_id, code, name, start_time, end_time, crosses_midnight, grace_minutes_late, break_minutes, is_active) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,TRUE)",
    )
    .bind(id).bind(tid).bind(s.code).bind(s.name)
    .bind(NaiveTime::from_hms_opt(s.start.0, s.start.1, 0))
    .bind(NaiveTime::from_hms_opt(s.end.0, s.end.1, 0))
    .bind(s.crosses).bind(s.grace).bind(s.brk)
    .execute(&mut **tx).await?;
    Ok(id)
}

struct EmpUpsertCtx<'a> {
    tid: Uuid,
    home_outlet: Option<Uuid>,
    pin_hash: Option<&'a str>,
    key: &'a [u8; 32],
    joined: NaiveDate,
}

async fn upsert_emp(
    tx: &mut Transaction<'_, Postgres>,
    ctx: &EmpUpsertCtx<'_>,
    dept_id: Uuid,
    pos_id: Uuid,
    emp: &EmpSeed<'_>,
) -> AppResult<Uuid> {
    let EmpUpsertCtx { tid, home_outlet, pin_hash, key, joined } = *ctx;
    if let Some((id,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM employees WHERE tenant_id = $1 AND employee_code = $2 AND deleted_at IS NULL",
    ).bind(tid).bind(emp.code).fetch_optional(&mut **tx).await? {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    let sal: Decimal = emp.salary.parse().map_err(|e| AppError::Internal(format!("salary parse: {e}")))?;
    let nik_enc = encrypt_secret(key, emp.nik)?.into_bytes();
    let nik_hint = mask_pii_hint(emp.nik, 4);
    sqlx::query(
        "INSERT INTO employees \
         (id, tenant_id, home_outlet_id, cost_center_outlet_id, department_id, job_position_id, \
          employee_code, full_name, employment_status, joined_date, ptkp_status, base_salary, \
          nik_encrypted, nik_hint, kiosk_pin_hash) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'ACTIVE'::employee_status,$9,$10,$11,$12,$13,$14)",
    )
    .bind(id).bind(tid).bind(home_outlet).bind(emp.cost_center_outlet).bind(dept_id).bind(pos_id)
    .bind(emp.code).bind(emp.full_name).bind(joined).bind(emp.ptkp).bind(sal)
    .bind(nik_enc).bind(nik_hint).bind(pin_hash)
    .execute(&mut **tx).await?;
    Ok(id)
}

async fn upsert_sched(tx: &mut Transaction<'_, Postgres>, tid: Uuid, emp_id: Uuid, outlet_id: Uuid, shift_id: Uuid, work_date: NaiveDate) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO employee_schedules (id, tenant_id, employee_id, outlet_id, shift_template_id, work_date) \
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (tenant_id, employee_id, work_date, shift_template_id) DO NOTHING",
    )
    .bind(Uuid::now_v7()).bind(tid).bind(emp_id).bind(outlet_id).bind(shift_id).bind(work_date)
    .execute(&mut **tx).await?;
    Ok(())
}
