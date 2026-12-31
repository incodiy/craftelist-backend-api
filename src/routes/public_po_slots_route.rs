use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{Duration, NaiveDate, NaiveTime};
use std::collections::HashMap;

use crate::db::rls_tx::with_public_tx;
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::routes::public_storefront_dto::{PoSlotDayDto, PoSlotsQuery};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::po_quota_service::{
    evaluate_po_slot, load_holidays_map_in_tx, OutletPoRule, QuotaDayRow,
};
use crate::services::public_storefront_service::resolve_public_tenant;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

/// `GET /api/v1/public/tenants/{slug}/po-slots?outlet_id=...&days=14`
/// Returns authoritative multi-day Pre-Order slot availability using tenant timezone,
/// explicit `is_closed`/`is_unlimited`, recurring `closed_weekdays`, and `public_holidays`.
pub async fn get_public_po_slots(
    State(st): State<AppState>,
    Path(slug): Path<String>,
    Query(q): Query<PoSlotsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PoSlotDayDto>>>> {
    let tenant = resolve_public_tenant(&st, &slug).await?;
    let tid = tenant.id;
    let oid = q.outlet_id;
    let days = q.days.unwrap_or(14).clamp(1, 30);

    let slots = with_public_tx(&st.pg, Some(tid), move |mut tx| async move {
        type SlotOutletRule = (i32, bool, Vec<i16>, bool, Option<NaiveTime>);
        let outlet: Option<SlotOutletRule> = sqlx::query_as(
            "SELECT daily_po_quota, po_quota_unlimited, closed_weekdays, auto_close_national_holidays, po_cutoff_time \
             FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(oid)
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((default_quota, po_unlim, closed_wd, auto_hol, cutoff_time)) = outlet else {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        };
        let rule = OutletPoRule {
            daily_po_quota: default_quota,
            po_quota_unlimited: po_unlim,
            closed_weekdays: closed_wd,
            auto_close_national_holidays: auto_hol,
        };

        let (today, local_now_time) = tenant_local_now_in_tx(&mut tx, tid).await?;
        let end_date = today + Duration::days(i64::from(days) - 1);

        let rows: Vec<(NaiveDate, i32, i32, i32, bool, bool)> = sqlx::query_as(
            "SELECT target_date, quota_limit, quota_reserved, quota_confirmed, is_closed, is_unlimited \
             FROM po_daily_quotas \
             WHERE tenant_id=$1 AND outlet_id=$2 AND target_date BETWEEN $3 AND $4",
        )
        .bind(tid)
        .bind(oid)
        .bind(today)
        .bind(end_date)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let mut map: HashMap<NaiveDate, QuotaDayRow> = HashMap::new();
        for (d, lim, res, conf, closed, is_u) in rows {
            map.insert(
                d,
                QuotaDayRow {
                    quota_limit: lim,
                    quota_reserved: res,
                    quota_confirmed: conf,
                    is_closed: closed,
                    is_unlimited: is_u,
                },
            );
        }
        let holidays = load_holidays_map_in_tx(&mut tx, tid, today, end_date).await?;

        let mut out = Vec::with_capacity(days as usize);
        for offset in 0..i64::from(days) {
            let date = today + Duration::days(offset);
            let hol = holidays.get(&date);
            let cutoff_passed =
                date == today && cutoff_time.is_some_and(|cut| local_now_time > cut);
            let ev = evaluate_po_slot(
                date,
                &rule,
                map.get(&date).copied(),
                hol.map(|h| h.1),
                cutoff_passed,
            );
            out.push(PoSlotDayDto {
                date,
                quota_limit: ev.quota_limit,
                quota_remaining: ev.quota_remaining,
                is_unlimited: ev.is_unlimited,
                holiday_name: hol.map(|h| h.0.clone()),
                status: ev.status.to_owned(),
                cutoff_time,
            });
        }
        Ok((out, tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(slots, "Jadwal slot Pre-Order tersedia")))
}
