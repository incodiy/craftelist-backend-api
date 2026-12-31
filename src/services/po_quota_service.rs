use chrono::{Datelike, NaiveDate};
use serde_json::Value as JsonValue;
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

/// Canonical outlet PO capacity rules loaded from `outlets` (single source of truth).
#[derive(Debug, Clone)]
pub struct OutletPoRule {
    pub daily_po_quota: i32,
    pub po_quota_unlimited: bool,
    pub closed_weekdays: Vec<i16>,
    pub auto_close_national_holidays: bool,
}

/// Optional explicit day override loaded from `po_daily_quotas`.
#[derive(Debug, Clone, Copy)]
pub struct QuotaDayRow {
    pub quota_limit: i32,
    pub quota_reserved: i32,
    pub quota_confirmed: i32,
    pub is_closed: bool,
    pub is_unlimited: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluatedSlot {
    pub status: &'static str,
    pub quota_limit: i32,
    pub quota_remaining: i32,
    pub is_closed: bool,
    pub is_unlimited: bool,
    pub is_recurring_closed: bool,
    pub closed_by_holiday: bool,
}

/// Single canonical 4-tier precedence evaluator shared by API, POS, Storefront, and Calendar:
/// 1. Closed (explicit override OR recurring weekday OR auto-close national holiday) always wins.
/// 2. Unlimited (`is_unlimited = TRUE`) accepts PO orders with no cap.
/// 3. `quota_limit = 0` means ZERO slots (`FULL`), never unlimited.
/// 4. Otherwise remaining = `max(limit - reserved - confirmed, 0)`.
pub fn evaluate_po_slot(
    date: NaiveDate,
    rule: &OutletPoRule,
    day: Option<QuotaDayRow>,
    holiday_is_national: Option<bool>,
    cutoff_passed: bool,
) -> EvaluatedSlot {
    let wd = date.weekday().number_from_monday() as i16;
    let is_recurring_closed = rule.closed_weekdays.contains(&wd);
    let closed_by_holiday =
        rule.auto_close_national_holidays && holiday_is_national == Some(true);

    let (limit, reserved, confirmed, is_closed, is_unlimited) = match day {
        Some(d) => (d.quota_limit.max(0), d.quota_reserved, d.quota_confirmed, d.is_closed, d.is_unlimited),
        None => (
            rule.daily_po_quota.max(0),
            0,
            0,
            is_recurring_closed || closed_by_holiday,
            rule.po_quota_unlimited,
        ),
    };

    let remaining = if is_closed || is_unlimited {
        0
    } else {
        (limit - reserved - confirmed).max(0)
    };

    let status = if is_closed {
        "CLOSED"
    } else if cutoff_passed {
        "CUTOFF_PASSED"
    } else if is_unlimited {
        "UNLIMITED"
    } else if remaining <= 0 {
        "FULL"
    } else {
        "AVAILABLE"
    };

    EvaluatedSlot {
        status,
        quota_limit: limit,
        quota_remaining: remaining,
        is_closed,
        is_unlimited,
        is_recurring_closed: day.is_none() && is_recurring_closed,
        closed_by_holiday: day.is_none() && closed_by_holiday,
    }
}

/// Loads holidays (national `tenant_id IS NULL` + tenant-owned) within `[date_from, date_to]`.
/// When both exist for the same date, tenant holiday overrides the label.
pub async fn load_holidays_map_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    date_from: NaiveDate,
    date_to: NaiveDate,
) -> AppResult<HashMap<NaiveDate, (String, bool)>> {
    let rows: Vec<(NaiveDate, String, bool, Option<Uuid>)> = sqlx::query_as(
        "SELECT holiday_date, name, is_national, tenant_id \
         FROM public_holidays \
         WHERE (tenant_id IS NULL OR tenant_id = $1) \
           AND holiday_date BETWEEN $2 AND $3 \
         ORDER BY holiday_date ASC, tenant_id NULLS FIRST",
    )
    .bind(tenant_id)
    .bind(date_from)
    .bind(date_to)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut map = HashMap::new();
    for (d, name, is_nat, _) in rows {
        map.insert(d, (name, is_nat));
    }
    Ok(map)
}

/// Locks `po_daily_quotas` row with `FOR UPDATE` and reserves weighted PO capacity (`SP-11`).
/// Enforces explicit `is_closed`, `closed_weekdays`, `auto_close_national_holidays`,
/// `is_unlimited`, and strict `quota_limit == 0` = zero capacity (`P0-2`, `P0-3`).
pub async fn reserve_po_quota_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    pickup_date: NaiveDate,
    rule: &OutletPoRule,
    weight: i32,
    err_msg_override: Option<&str>,
) -> AppResult<()> {
    let holidays = load_holidays_map_in_tx(tx, tenant_id, pickup_date, pickup_date).await?;
    let holiday_is_nat = holidays.get(&pickup_date).map(|(_, is_nat)| *is_nat);
    let wd = pickup_date.weekday().number_from_monday() as i16;
    let default_closed =
        rule.closed_weekdays.contains(&wd) || (rule.auto_close_national_holidays && holiday_is_nat == Some(true));

    sqlx::query(
        "INSERT INTO po_daily_quotas \
            (id, tenant_id, outlet_id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited) \
         VALUES ($1,$2,$3,$4,$5,0,0,$6,$7) \
         ON CONFLICT (tenant_id, outlet_id, target_date) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(pickup_date)
    .bind(rule.daily_po_quota.max(0))
    .bind(default_closed)
    .bind(rule.po_quota_unlimited)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (qid, qlimit, qres, qconf, is_closed, is_unlimited): (Uuid, i32, i32, i32, bool, bool) =
        sqlx::query_as(
            "SELECT id, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited \
             FROM po_daily_quotas \
             WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3 FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(outlet_id)
        .bind(pickup_date)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;

    if is_closed {
        let msg = err_msg_override.map(str::to_owned).unwrap_or_else(|| {
            format!("Tanggal {pickup_date} ditutup untuk pemesanan Pre-Order (hari libur)")
        });
        return Err(AppError::Conflict(msg));
    }
    if !is_unlimited && qres + qconf + weight > qlimit {
        let msg = err_msg_override.map(str::to_owned).unwrap_or_else(|| {
            format!(
                "Kuota harian PO penuh untuk tanggal {pickup_date} (sisa {}, dibutuhkan {weight})",
                (qlimit - qres - qconf).max(0)
            )
        });
        return Err(AppError::Conflict(msg));
    }

    sqlx::query(
        "UPDATE po_daily_quotas SET quota_reserved = quota_reserved + $3, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(qid)
    .bind(tenant_id)
    .bind(weight)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(())
}

/// Converts reserved PO quota into confirmed quota when payment is verified/settled.
/// Strictly enforces `is_closed`, `is_unlimited`, and `quota_limit == 0` (`P0-2`, `P0-7`).
pub async fn confirm_po_quota_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    pickup_date: Option<NaiveDate>,
    order_id: Uuid,
) -> AppResult<()> {
    let Some(target_date) = pickup_date else { return Ok(()); };
    let (total_weight,): (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(CEIL(qty * po_quota_weight_snapshot)), 0)::bigint \
         FROM order_items WHERE tenant_id=$1 AND order_id=$2",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let w = total_weight.max(0) as i32;
    if w == 0 {
        return Ok(());
    }
    let qrow: Option<(i32, i32, i32, bool, bool)> = sqlx::query_as(
        "SELECT quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited \
         FROM po_daily_quotas \
         WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(target_date)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((qlimit, qres, qconf, is_closed, is_unlimited)) = qrow {
        if qres < w {
            if is_closed {
                return Err(AppError::Conflict(format!(
                    "Tanggal {target_date} sudah ditutup; kuota tidak dapat dikonfirmasi ulang"
                )));
            }
            if !is_unlimited && qconf + w > qlimit {
                return Err(AppError::Conflict(format!(
                    "Kuota PO tanggal {target_date} tidak mencukupi untuk konfirmasi terlambat (sisa {}, butuh {w})",
                    (qlimit - qconf).max(0)
                )));
            }
        }
        sqlx::query(
            "UPDATE po_daily_quotas SET quota_reserved = GREATEST(quota_reserved - $4, 0), \
             quota_confirmed = quota_confirmed + $4, updated_at = NOW() \
             WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3",
        )
        .bind(tenant_id)
        .bind(outlet_id)
        .bind(target_date)
        .bind(w)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok(())
}

/// Releases reserved or confirmed PO quota upon cancellation/expiry (`SP-11`).
pub async fn release_po_quota_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    pickup_date: Option<NaiveDate>,
    order_id: Uuid,
    was_confirmed: bool,
) -> AppResult<()> {
    let Some(target_date) = pickup_date else { return Ok(()); };
    let (total_weight,): (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(CEIL(qty * po_quota_weight_snapshot)), 0)::bigint \
         FROM order_items WHERE tenant_id=$1 AND order_id=$2",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let w = total_weight.max(0) as i32;
    if w == 0 {
        return Ok(());
    }
    if was_confirmed {
        sqlx::query(
            "UPDATE po_daily_quotas SET quota_confirmed = GREATEST(quota_confirmed - $4, 0), updated_at = NOW() \
             WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3",
        )
        .bind(tenant_id).bind(outlet_id).bind(target_date).bind(w)
        .execute(&mut **tx).await.map_err(map_db_err)?;
    } else {
        sqlx::query(
            "UPDATE po_daily_quotas SET quota_reserved = GREATEST(quota_reserved - $4, 0), updated_at = NOW() \
             WHERE tenant_id=$1 AND outlet_id=$2 AND target_date=$3",
        )
        .bind(tenant_id).bind(outlet_id).bind(target_date).bind(w)
        .execute(&mut **tx).await.map_err(map_db_err)?;
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct ReconcileOutcome {
    pub reconciled_count: u32,
    pub total_delta_reserved: i64,
    pub total_delta_confirmed: i64,
}

/// Computes actual `(reserved, confirmed)` weights from live `orders` + `order_items` per `(outlet_id, date)`.
pub async fn compute_actual_po_weights_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<HashMap<(Uuid, NaiveDate), (i32, i32)>> {
    let rows: Vec<(Uuid, NaiveDate, i64, i64)> = sqlx::query_as(
        "SELECT o.outlet_id, o.pickup_date, \
                COALESCE(SUM(CASE WHEN o.status IN ('PENDING_PAYMENT','AWAITING_VERIFICATION') THEN CEIL(oi.qty * oi.po_quota_weight_snapshot) ELSE 0 END), 0)::bigint, \
                COALESCE(SUM(CASE WHEN o.status IN ('CONFIRMED','IN_PRODUCTION','READY','COMPLETED') THEN CEIL(oi.qty * oi.po_quota_weight_snapshot) ELSE 0 END), 0)::bigint \
         FROM orders o \
         JOIN order_items oi ON oi.order_id = o.id AND oi.tenant_id = o.tenant_id \
         WHERE o.tenant_id=$1 AND o.order_type='PRE_ORDER' AND o.pickup_date IS NOT NULL \
           AND ($2::uuid IS NULL OR o.outlet_id=$2) \
         GROUP BY o.outlet_id, o.pickup_date",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut map = HashMap::new();
    for (oid, pd, res, conf) in rows {
        map.insert((oid, pd), (res.max(0) as i32, conf.max(0) as i32));
    }
    Ok(map)
}

/// Reconciles `po_daily_quotas.{quota_reserved, quota_confirmed}` to match live orders (`P0-5`).
pub async fn reconcile_po_quotas_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
) -> AppResult<ReconcileOutcome> {
    let actual = compute_actual_po_weights_in_tx(tx, tenant_id, outlet_id).await?;
    let rows: Vec<(Uuid, Uuid, NaiveDate, i32, i32)> = sqlx::query_as(
        "SELECT id, outlet_id, target_date, quota_reserved, quota_confirmed \
         FROM po_daily_quotas \
         WHERE tenant_id=$1 AND ($2::uuid IS NULL OR outlet_id=$2) \
         FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut out = ReconcileOutcome::default();
    for (qid, oid, target_date, stored_res, stored_conf) in rows {
        let (real_res, real_conf) = actual.get(&(oid, target_date)).copied().unwrap_or((0, 0));
        if stored_res != real_res || stored_conf != real_conf {
            sqlx::query(
                "UPDATE po_daily_quotas SET quota_reserved=$3, quota_confirmed=$4, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2",
            )
            .bind(qid)
            .bind(tenant_id)
            .bind(real_res)
            .bind(real_conf)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
            out.reconciled_count += 1;
            out.total_delta_reserved += i64::from(real_res - stored_res);
            out.total_delta_confirmed += i64::from(real_conf - stored_conf);
        }
    }
    Ok(out)
}

pub async fn log_quota_audit_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    action: &str,
    entity_id: Option<Uuid>,
    metadata: JsonValue,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
             (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,$4,'po_daily_quotas',$5,'ALLOW'::audit_result,$6)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(action)
    .bind(entity_id)
    .bind(metadata)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_rule() -> OutletPoRule {
        OutletPoRule {
            daily_po_quota: 40,
            po_quota_unlimited: false,
            closed_weekdays: vec![1], // Monday
            auto_close_national_holidays: true,
        }
    }

    #[test]
    fn evaluate_slot_enforces_4_tier_precedence() {
        let mon = NaiveDate::from_ymd_opt(2027, 1, 4).unwrap(); // Monday
        let tue = NaiveDate::from_ymd_opt(2027, 1, 5).unwrap(); // Tuesday
        let rule = base_rule();

        // 1. Recurring weekday closed when no explicit override
        assert_eq!(evaluate_po_slot(mon, &rule, None, None, false).status, "CLOSED");
        // 2. Explicit national holiday auto-close
        assert_eq!(evaluate_po_slot(tue, &rule, None, Some(true), false).status, "CLOSED");
        // 3. Explicit override is_closed wins even over is_unlimited
        let closed_unlim = QuotaDayRow { quota_limit: 0, quota_reserved: 0, quota_confirmed: 0, is_closed: true, is_unlimited: true };
        assert_eq!(evaluate_po_slot(tue, &rule, Some(closed_unlim), None, false).status, "CLOSED");
        // 4. Explicit unlimited ignores quota_limit == 0
        let unlim = QuotaDayRow { quota_limit: 0, quota_reserved: 10, quota_confirmed: 20, is_closed: false, is_unlimited: true };
        assert_eq!(evaluate_po_slot(tue, &rule, Some(unlim), None, false).status, "UNLIMITED");
        // 5. quota_limit == 0 with !is_unlimited is FULL (never unlimited!)
        let zero = QuotaDayRow { quota_limit: 0, quota_reserved: 0, quota_confirmed: 0, is_closed: false, is_unlimited: false };
        let zres = evaluate_po_slot(tue, &rule, Some(zero), None, false);
        assert_eq!(zres.status, "FULL");
        assert_eq!(zres.quota_remaining, 0);
        // 6. Normal remaining calculation
        let ok = QuotaDayRow { quota_limit: 40, quota_reserved: 2, quota_confirmed: 3, is_closed: false, is_unlimited: false };
        let ores = evaluate_po_slot(tue, &rule, Some(ok), None, false);
        assert_eq!(ores.status, "AVAILABLE");
        assert_eq!(ores.quota_remaining, 35);
    }
}
