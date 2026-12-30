use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Serialize;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::{with_public_tx, with_worker_tx};
use crate::error::{AppError, AppResult};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::public_storefront_service::resolve_public_tenant;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

pub const QUEUE_PREFIX_WALK_IN: &str = "A";
pub const QUEUE_PREFIX_PRE_ORDER: &str = "P";

#[derive(Debug, Clone)]
pub struct AllocatedQueue {
    pub prefix: String,
    pub queue_no: i32,
    pub label: String,
    pub estimated_ready_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicQueueItemDto {
    pub queue_label: String,
    pub order_type: String,
    pub status: String,
    pub estimated_ready_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicQueueBoardDto {
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub timezone: String,
    pub queue_date: NaiveDate,
    pub preparing: Vec<PublicQueueItemDto>,
    pub ready: Vec<PublicQueueItemDto>,
}

pub fn format_queue_label(prefix: Option<&str>, queue_no: Option<i32>) -> Option<String> {
    match (prefix, queue_no) {
        (Some(p), Some(n)) if !p.trim().is_empty() && n > 0 => Some(format!("{}-{n:03}", p.trim())),
        _ => None,
    }
}

pub fn compute_estimated_ready_at(
    now: DateTime<Utc>,
    order_type: &str,
    max_prep_minutes: i32,
    active_ahead: i64,
) -> Option<DateTime<Utc>> {
    if order_type != "WALK_IN" {
        return None;
    }
    let prep = i64::from(max_prep_minutes.max(0));
    let ahead = active_ahead.max(0);
    let wait_minutes = if prep == 0 {
        (2 + ahead * 2).min(120)
    } else {
        (prep + ahead * 3).min(240)
    };
    Some(now + Duration::minutes(wait_minutes))
}

pub async fn max_prep_minutes_for_variants_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    variant_ids: &[Uuid],
) -> AppResult<i32> {
    if variant_ids.is_empty() {
        return Ok(0);
    }
    let (max_prep,): (i32,) = sqlx::query_as(
        "SELECT COALESCE(MAX(prep_time_minutes), 0) \
         FROM product_variants \
         WHERE tenant_id=$1 AND id = ANY($2)",
    )
    .bind(tenant_id)
    .bind(variant_ids)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(max_prep.max(0))
}

pub async fn count_active_walkin_ahead_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    exclude_order_id: Uuid,
    local_today: NaiveDate,
    timezone: &str,
) -> AppResult<i64> {
    let tz = if timezone.trim().is_empty() {
        "Asia/Jakarta"
    } else {
        timezone.trim()
    };
    let (cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM orders \
         WHERE tenant_id=$1 AND outlet_id=$2 AND id <> $3 \
           AND order_type='WALK_IN'::order_type \
           AND status IN ('PENDING_PAYMENT','AWAITING_VERIFICATION','CONFIRMED','IN_PRODUCTION') \
           AND (created_at AT TIME ZONE $4)::date = $5",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(exclude_order_id)
    .bind(tz)
    .bind(local_today)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(cnt)
}

/// Atomically allocates the next daily queue number per `(tenant_id, outlet_id, queue_date, prefix)`
/// using `FOR UPDATE` locking to guarantee gap-free race-safe ordering under concurrent checkouts.
pub async fn allocate_order_queue_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    queue_date: NaiveDate,
    order_type: &str,
    max_prep_minutes: i32,
    active_ahead: i64,
) -> AppResult<AllocatedQueue> {
    let prefix = if order_type == "PRE_ORDER" {
        QUEUE_PREFIX_PRE_ORDER
    } else {
        QUEUE_PREFIX_WALK_IN
    };

    sqlx::query(
        "INSERT INTO outlet_daily_queue_counters \
            (id, tenant_id, outlet_id, queue_date, prefix, last_no) \
         VALUES ($1,$2,$3,$4,$5,0) \
         ON CONFLICT (tenant_id, outlet_id, queue_date, prefix) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(queue_date)
    .bind(prefix)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (counter_id, last_no): (Uuid, i32) = sqlx::query_as(
        "SELECT id, last_no FROM outlet_daily_queue_counters \
         WHERE tenant_id=$1 AND outlet_id=$2 AND queue_date=$3 AND prefix=$4 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(queue_date)
    .bind(prefix)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let next_no = last_no.saturating_add(1);
    sqlx::query(
        "UPDATE outlet_daily_queue_counters SET last_no=$3, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(counter_id)
    .bind(tenant_id)
    .bind(next_no)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let label = format!("{prefix}-{next_no:03}");
    let estimated_ready_at =
        compute_estimated_ready_at(Utc::now(), order_type, max_prep_minutes, active_ahead);
    Ok(AllocatedQueue {
        prefix: prefix.to_owned(),
        queue_no: next_no,
        label,
        estimated_ready_at,
    })
}

/// Zero-PII public live queue board (`preparing` vs `ready`) scoped strictly to tenant + outlet + local date.
pub async fn get_public_queue_board(
    st: &AppState,
    slug: &str,
    requested_outlet_id: Option<Uuid>,
) -> AppResult<PublicQueueBoardDto> {
    let tenant = resolve_public_tenant(st, slug).await?;
    let tid = tenant.id;
    let tz = if tenant.timezone.trim().is_empty() {
        "Asia/Jakarta".to_owned()
    } else {
        tenant.timezone.clone()
    };

    let (outlet_id, outlet_name, today) = with_public_tx(&st.pg, Some(tid), move |mut tx| async move {
        let outlet: Option<(Uuid, String)> = if let Some(oid) = requested_outlet_id {
            sqlx::query_as(
                "SELECT id, name FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(oid)
            .bind(tid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?
        } else {
            sqlx::query_as(
                "SELECT id, name FROM outlets WHERE tenant_id=$1 AND deleted_at IS NULL \
                 ORDER BY is_open DESC, created_at ASC LIMIT 1",
            )
            .bind(tid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?
        };
        let Some((oid, oname)) = outlet else {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        };
        let (local_today, _) = tenant_local_now_in_tx(&mut tx, tid).await?;
        Ok(((oid, oname, local_today), tx))
    })
    .await?;

    let tz_query = tz.clone();
    type QueueRow = (Option<String>, Option<i32>, String, String, Option<DateTime<Utc>>);
    let rows: Vec<QueueRow> = with_worker_tx(&st.pg, Some(tid), move |mut tx| async move {
        let list: Vec<QueueRow> = sqlx::query_as(
            "SELECT queue_prefix, queue_no, order_type::text, status::text, estimated_ready_at \
             FROM orders \
             WHERE tenant_id=$1 AND outlet_id=$2 AND queue_no IS NOT NULL \
               AND status IN ('CONFIRMED','IN_PRODUCTION','READY') \
               AND (created_at AT TIME ZONE $3)::date = $4 \
             ORDER BY queue_no ASC \
             LIMIT 100",
        )
        .bind(tid)
        .bind(outlet_id)
        .bind(&tz_query)
        .bind(today)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;
        Ok((list, tx))
    })
    .await?;

    let mut preparing = Vec::new();
    let mut ready = Vec::new();
    for (prefix, qno, otype, status, eta) in rows {
        let Some(label) = format_queue_label(prefix.as_deref(), qno) else {
            continue;
        };
        let item = PublicQueueItemDto {
            queue_label: label,
            order_type: otype,
            status: status.clone(),
            estimated_ready_at: eta,
        };
        if status == "READY" {
            ready.push(item);
        } else {
            preparing.push(item);
        }
    }

    Ok(PublicQueueBoardDto {
        outlet_id,
        outlet_name,
        timezone: tz,
        queue_date: today,
        preparing,
        ready,
    })
}
