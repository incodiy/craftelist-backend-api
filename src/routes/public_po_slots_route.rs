use axum::extract::{Path, Query, State};
use axum::Json;
use chrono::{Duration, NaiveDate, NaiveTime};
use std::collections::HashMap;

use crate::db::rls_tx::with_public_tx;
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::routes::public_storefront_dto::{PoSlotDayDto, PoSlotsQuery};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::public_storefront_service::resolve_public_tenant;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

/// `GET /api/v1/public/tenants/{slug}/po-slots?outlet_id=...&days=14`
/// Returns authoritative multi-day Pre-Order slot availability using tenant local timezone.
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
        let outlet: Option<(i32, Option<NaiveTime>)> = sqlx::query_as(
            "SELECT daily_po_quota, po_cutoff_time \
             FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(oid)
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((default_quota, cutoff_time)) = outlet else {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        };

        let (today, local_now_time) = tenant_local_now_in_tx(&mut tx, tid).await?;
        let end_date = today + Duration::days(i64::from(days) - 1);

        let rows: Vec<(NaiveDate, i32, i32, i32)> = sqlx::query_as(
            "SELECT target_date, quota_limit, quota_reserved, quota_confirmed \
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

        let mut map: HashMap<NaiveDate, (i32, i32, i32)> = HashMap::new();
        for (d, lim, res, conf) in rows {
            map.insert(d, (lim, res, conf));
        }

        let mut out = Vec::with_capacity(days as usize);
        for offset in 0..i64::from(days) {
            let date = today + Duration::days(offset);
            let (limit, reserved, confirmed) = map.get(&date).copied().unwrap_or((default_quota, 0, 0));
            let remaining = (limit - reserved - confirmed).max(0);
            let cutoff_passed =
                date == today && cutoff_time.is_some_and(|cut| local_now_time > cut);
            let status = if cutoff_passed {
                "CUTOFF_PASSED"
            } else if remaining <= 0 {
                "FULL"
            } else {
                "AVAILABLE"
            };
            out.push(PoSlotDayDto {
                date,
                quota_limit: limit.max(0),
                quota_remaining: remaining,
                status: status.to_owned(),
                cutoff_time,
            });
        }
        Ok((out, tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(slots, "Jadwal slot Pre-Order tersedia")))
}
