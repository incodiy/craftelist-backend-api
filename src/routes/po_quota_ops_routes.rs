use axum::extract::{Query, State};
use axum::Json;
use chrono::{Datelike, Duration, NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::holiday_sync_service::{
    fetch_holidays_from_feed, import_tenant_holidays_in_tx, upsert_national_holidays,
    HolidayEntryInput,
};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::po_quota_service::{
    compute_actual_po_weights_in_tx, evaluate_po_slot, load_holidays_map_in_tx,
    log_quota_audit_in_tx, reconcile_po_quotas_in_tx, OutletPoRule, QuotaDayRow,
};
use crate::services::queue_service::format_queue_label;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CalendarQuery {
    pub outlet_id: Uuid,
    pub date_from: Option<NaiveDate>,
    pub days: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PoQuotaCalendarDayDto {
    pub quota_id: Option<Uuid>,
    pub date: NaiveDate,
    pub weekday: u32,
    pub status: String,
    pub is_override: bool,
    pub is_closed: bool,
    pub is_unlimited: bool,
    pub is_recurring_closed: bool,
    pub closed_by_holiday: bool,
    pub holiday_name: Option<String>,
    pub holiday_is_national: Option<bool>,
    pub quota_limit: i32,
    pub quota_reserved: i32,
    pub quota_confirmed: i32,
    pub quota_available: i32,
    pub actual_reserved: i32,
    pub actual_confirmed: i32,
    pub has_drift: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PoQuotaCalendarSummaryDto {
    pub total_days: i64,
    pub open_days: i64,
    pub closed_days: i64,
    pub full_days: i64,
    pub unlimited_days: i64,
    pub total_capacity: i64,
    pub total_used: i64,
    pub total_available: i64,
    pub drift_days: i64,
    pub total_drift_slots: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PoQuotaCalendarDto {
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub today_iso: NaiveDate,
    pub daily_po_quota: i32,
    pub po_quota_unlimited: bool,
    pub closed_weekdays: Vec<i16>,
    pub auto_close_national_holidays: bool,
    pub po_cutoff_time: Option<String>,
    pub po_reservation_ttl_minutes: i32,
    pub summary: PoQuotaCalendarSummaryDto,
    pub days: Vec<PoQuotaCalendarDayDto>,
}

#[derive(Debug, Deserialize)]
pub struct QuotaOrdersQuery {
    pub outlet_id: Uuid,
    pub target_date: NaiveDate,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PoQuotaOrderRefDto {
    pub id: Uuid,
    pub order_no: String,
    pub queue_label: Option<String>,
    pub status: String,
    pub customer_name: Option<String>,
    pub fulfillment_type: String,
    pub quota_weight: i32,
    pub counts_as: String,
    pub reservation_expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReconcileRequest {
    pub outlet_id: Option<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReconcileResultDto {
    pub reconciled_count: u32,
    pub total_delta_reserved: i64,
    pub total_delta_confirmed: i64,
}

#[derive(Debug, Deserialize)]
pub struct HolidayYearQuery {
    pub year: Option<i32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct HolidayItemDto {
    pub id: Uuid,
    pub holiday_date: NaiveDate,
    pub name: String,
    pub is_national: bool,
    pub is_tenant_custom: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct HolidayYearStatusDto {
    pub year: i32,
    pub total_holidays: i64,
    pub national_count: i64,
    pub tenant_count: i64,
    pub feed_configured: bool,
    pub holidays: Vec<HolidayItemDto>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ImportHolidaysRequest {
    pub entries: Vec<HolidayEntryInput>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct HolidaySyncResultDto {
    pub year: i32,
    pub fetched_or_received: u32,
    pub inserted_count: u32,
    pub skipped_count: u32,
}

pub async fn get_po_quota_calendar(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<CalendarQuery>,
) -> AppResult<Json<ApiEnvelope<PoQuotaCalendarDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let days_count = q.days.unwrap_or(30).clamp(1, 90);
    let dto = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        type CalOutletTuple = (String, i32, bool, Vec<i16>, bool, Option<NaiveTime>, i32);
        let outlet: Option<CalOutletTuple> = sqlx::query_as(
            "SELECT name, daily_po_quota, po_quota_unlimited, closed_weekdays, auto_close_national_holidays, po_cutoff_time, po_reservation_ttl_minutes \
             FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(q.outlet_id).bind(t.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some((oname, def_q, unlim, closed_wd, auto_hol, cutoff, ttl)) = outlet else {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        };
        let (today, local_now) = tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
        let start = q.date_from.unwrap_or(today);
        let end = start + Duration::days(i64::from(days_count) - 1);
        let rule = OutletPoRule { daily_po_quota: def_q, po_quota_unlimited: unlim, closed_weekdays: closed_wd.clone(), auto_close_national_holidays: auto_hol };

        let rows: Vec<(Uuid, NaiveDate, i32, i32, i32, bool, bool)> = sqlx::query_as(
            "SELECT id, target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited \
             FROM po_daily_quotas WHERE tenant_id=$1 AND outlet_id=$2 AND target_date BETWEEN $3 AND $4",
        )
        .bind(t.tenant_id).bind(q.outlet_id).bind(start).bind(end)
        .fetch_all(&mut *tx).await.map_err(map_db_err)?;
        let mut by_date: HashMap<NaiveDate, (Uuid, QuotaDayRow)> = HashMap::new();
        for (id, d, lim, res, conf, closed, is_u) in rows {
            by_date.insert(d, (id, QuotaDayRow { quota_limit: lim, quota_reserved: res, quota_confirmed: conf, is_closed: closed, is_unlimited: is_u }));
        }
        let holidays = load_holidays_map_in_tx(&mut tx, t.tenant_id, start, end).await?;
        let actual = compute_actual_po_weights_in_tx(&mut tx, t.tenant_id, Some(q.outlet_id)).await?;

        let mut days = Vec::with_capacity(days_count as usize);
        let (mut open_d, mut closed_d, mut full_d, mut unlim_d) = (0i64, 0i64, 0i64, 0i64);
        let (mut cap, mut used, mut avail, mut drift_d, mut drift_slots) = (0i64, 0i64, 0i64, 0i64, 0i64);
        for off in 0..i64::from(days_count) {
            let date = start + Duration::days(off);
            let ov = by_date.get(&date).copied();
            let hol = holidays.get(&date).cloned();
            let (real_r, real_c) = actual.get(&(q.outlet_id, date)).copied().unwrap_or((0, 0));
            let cut_passed = date == today && cutoff.is_some_and(|c| local_now > c);
            let ev = evaluate_po_slot(date, &rule, ov.map(|x| x.1), hol.as_ref().map(|h| h.1), cut_passed);
            let (sr, sc) = ov.map(|x| (x.1.quota_reserved, x.1.quota_confirmed)).unwrap_or((0, 0));
            let has_drift = sr != real_r || sc != real_c;
            if has_drift {
                drift_d += 1;
                drift_slots += i64::from((sr - real_r).abs() + (sc - real_c).abs());
            }
            if date >= today {
                if ev.is_closed { closed_d += 1; }
                else {
                    open_d += 1;
                    if ev.is_unlimited { unlim_d += 1; }
                    else {
                        cap += i64::from(ev.quota_limit);
                        used += i64::from(sr + sc);
                        avail += i64::from(ev.quota_remaining);
                        if ev.quota_remaining == 0 { full_d += 1; }
                    }
                }
            }
            days.push(PoQuotaCalendarDayDto {
                quota_id: ov.map(|x| x.0), date, weekday: date.weekday().number_from_monday(),
                status: ev.status.to_owned(), is_override: ov.is_some(), is_closed: ev.is_closed,
                is_unlimited: ev.is_unlimited, is_recurring_closed: ev.is_recurring_closed,
                closed_by_holiday: ev.closed_by_holiday, holiday_name: hol.as_ref().map(|h| h.0.clone()),
                holiday_is_national: hol.map(|h| h.1), quota_limit: ev.quota_limit,
                quota_reserved: sr, quota_confirmed: sc, quota_available: ev.quota_remaining,
                actual_reserved: real_r, actual_confirmed: real_c, has_drift,
            });
        }
        Ok((PoQuotaCalendarDto {
            outlet_id: q.outlet_id, outlet_name: oname, today_iso: today,
            daily_po_quota: def_q, po_quota_unlimited: unlim, closed_weekdays: closed_wd,
            auto_close_national_holidays: auto_hol, po_cutoff_time: cutoff.map(|c| c.format("%H:%M").to_string()),
            po_reservation_ttl_minutes: ttl,
            summary: PoQuotaCalendarSummaryDto {
                total_days: i64::from(days_count), open_days: open_d, closed_days: closed_d,
                full_days: full_d, unlimited_days: unlim_d, total_capacity: cap, total_used: used,
                total_available: avail, drift_days: drift_d, total_drift_slots: drift_slots,
            },
            days,
        }, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Kalender kapasitas kuota PO")))
}

pub async fn list_po_quota_orders(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<QuotaOrdersQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PoQuotaOrderRefDto>>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let rows = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        #[derive(sqlx::FromRow)]
        struct QuotaOrderRow {
            id: Uuid,
            order_no: String,
            queue_prefix: Option<String>,
            queue_no: Option<i32>,
            status: String,
            display_name: Option<String>,
            fulfillment_type: String,
            weight: i64,
            reservation_expires_at: Option<chrono::DateTime<chrono::Utc>>,
        }
        let list: Vec<QuotaOrderRow> = sqlx::query_as(
            "SELECT o.id, o.order_no, o.queue_prefix, o.queue_no, o.status::text AS status, tc.display_name, \
                    o.fulfillment_type::text AS fulfillment_type, COALESCE(SUM(CEIL(oi.qty * oi.po_quota_weight_snapshot)), 0)::bigint AS weight, \
                    o.reservation_expires_at \
             FROM orders o \
             LEFT JOIN tenant_customers tc ON tc.id = o.customer_id AND tc.tenant_id = o.tenant_id \
             LEFT JOIN order_items oi ON oi.order_id = o.id AND oi.tenant_id = o.tenant_id \
             WHERE o.tenant_id=$1 AND o.outlet_id=$2 AND o.order_type='PRE_ORDER' AND o.pickup_date=$3 \
             GROUP BY o.id, tc.display_name ORDER BY o.created_at DESC",
        )
        .bind(t.tenant_id).bind(q.outlet_id).bind(q.target_date)
        .fetch_all(&mut *tx).await.map_err(map_db_err)?;
        let out = list.into_iter().map(|r| {
            let counts_as = match r.status.as_str() {
                "PENDING_PAYMENT" | "AWAITING_VERIFICATION" => "RESERVED",
                "CONFIRMED" | "IN_PRODUCTION" | "READY" | "COMPLETED" => "CONFIRMED",
                _ => "RELEASED",
            };
            PoQuotaOrderRefDto {
                id: r.id, order_no: r.order_no, queue_label: format_queue_label(r.queue_prefix.as_deref(), r.queue_no),
                status: r.status, customer_name: r.display_name, fulfillment_type: r.fulfillment_type,
                quota_weight: r.weight.max(0) as i32, counts_as: counts_as.to_owned(), reservation_expires_at: r.reservation_expires_at,
            }
        }).collect::<Vec<_>>();
        Ok((out, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(rows, "Daftar pesanan PO per tanggal")))
}

pub async fn reconcile_po_quotas(
    State(st): State<AppState>,
    t: TenantContext,
    Json(req): Json<ReconcileRequest>,
) -> AppResult<Json<ApiEnvelope<ReconcileResultDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let res = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let out = reconcile_po_quotas_in_tx(&mut tx, t.tenant_id, req.outlet_id).await?;
        log_quota_audit_in_tx(&mut tx, t.tenant_id, t.user.user_id, "PO_QUOTA_RECONCILE", req.outlet_id,
            json!({"reconciled_count": out.reconciled_count, "delta_reserved": out.total_delta_reserved, "delta_confirmed": out.total_delta_confirmed})).await?;
        Ok((ReconcileResultDto { reconciled_count: out.reconciled_count, total_delta_reserved: out.total_delta_reserved, total_delta_confirmed: out.total_delta_confirmed }, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(res, "Rekonsiliasi kuota PO selesai")))
}

pub async fn get_holidays_year_status(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<HolidayYearQuery>,
) -> AppResult<Json<ApiEnvelope<HolidayYearStatusDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let feed_configured = st.config.holiday_feed_url.is_some();
    let dto = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let (today, _) = tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
        let year = q.year.unwrap_or_else(|| today.year());
        let rows: Vec<(Uuid, NaiveDate, String, bool, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, holiday_date, name, is_national, tenant_id FROM public_holidays \
             WHERE (tenant_id IS NULL OR tenant_id=$1) AND EXTRACT(YEAR FROM holiday_date)::int = $2 \
             ORDER BY holiday_date ASC, tenant_id NULLS FIRST",
        )
        .bind(t.tenant_id).bind(year).fetch_all(&mut *tx).await.map_err(map_db_err)?;
        let nat_cnt = rows.iter().filter(|r| r.4.is_none()).count() as i64;
        let ten_cnt = rows.iter().filter(|r| r.4.is_some()).count() as i64;
        Ok((HolidayYearStatusDto {
            year, total_holidays: rows.len() as i64, national_count: nat_cnt, tenant_count: ten_cnt,
            feed_configured,
            holidays: rows.into_iter().map(|r| HolidayItemDto { id: r.0, holiday_date: r.1, name: r.2, is_national: r.3, is_tenant_custom: r.4.is_some() }).collect(),
        }, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Status kalender hari libur")))
}

pub async fn sync_holidays_from_env_feed(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<HolidayYearQuery>,
) -> AppResult<Json<ApiEnvelope<HolidaySyncResultDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    let Some(feed_url) = st.config.holiday_feed_url.clone() else {
        return Err(AppError::validation(
            "HOLIDAY_FEED_URL",
            "Feed libur otomatis belum dikonfigurasi di .env server (HOLIDAY_FEED_URL). Gunakan fitur Impor Jadwal Libur manual atau atur HOLIDAY_FEED_URL.",
        ));
    };
    let year = match q.year {
        Some(y) if (2020..=2100).contains(&y) => y,
        Some(_) => return Err(AppError::validation("year", "Tahun wajib di antara 2020 dan 2100")),
        None => with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
            let (today, _) = tenant_local_now_in_tx(&mut tx, t.tenant_id).await?;
            Ok((today.year(), tx))
        }).await?,
    };
    let entries = fetch_holidays_from_feed(&feed_url, year).await?;
    let fetched = entries.len() as u32;
    let inserted = upsert_national_holidays(&st.pg, &entries).await?;
    Ok(Json(ApiEnvelope::ok(
        HolidaySyncResultDto { year, fetched_or_received: fetched, inserted_count: inserted, skipped_count: fetched.saturating_sub(inserted) },
        "Sinkronisasi hari libur nasional selesai",
    )))
}

pub async fn import_tenant_holidays(
    State(st): State<AppState>,
    t: TenantContext,
    Json(req): Json<ImportHolidaysRequest>,
) -> AppResult<Json<ApiEnvelope<HolidaySyncResultDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN])?;
    if req.entries.is_empty() || req.entries.len() > 100 {
        return Err(AppError::validation("entries", "Jumlah tanggal libur wajib 1 hingga 100 entri"));
    }
    let year = req.entries[0].holiday_date.year();
    let count_in = req.entries.len() as u32;
    let (inserted, skipped) = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let pair = import_tenant_holidays_in_tx(&mut tx, t.tenant_id, &req.entries).await?;
        log_quota_audit_in_tx(&mut tx, t.tenant_id, t.user.user_id, "PO_HOLIDAY_IMPORT", None,
            json!({"inserted": pair.0, "skipped": pair.1})).await?;
        Ok((pair, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(
        HolidaySyncResultDto { year, fetched_or_received: count_in, inserted_count: inserted, skipped_count: skipped },
        "Jadwal libur tenant berhasil diimpor",
    )))
}
