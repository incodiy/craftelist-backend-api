use axum::extract::{Query, State};
use axum::Json;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::order_dto::{
    ListOrdersQuery, OrderProductionBatchDto, OrderSummaryDto,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::order_service::{can_view_order_cost, OrderHeaderRow};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

fn norm_upper(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
}

/// Parses either a single status (`READY`) or comma-separated group (`CONFIRMED,IN_PRODUCTION`).
fn norm_status_list(raw: Option<&str>) -> Option<Vec<String>> {
    let list: Vec<String> = raw?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    if list.is_empty() {
        None
    } else {
        Some(list)
    }
}

fn norm_like(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{s}%"))
}

pub async fn list_orders_filtered_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    q: &ListOrdersQuery,
) -> AppResult<(Vec<OrderHeaderRow>, i64, u32, u32)> {
    let (page, per_page, offset) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let statuses = norm_status_list(q.status.as_deref());
    let order_type = norm_upper(q.order_type.as_deref());
    let fulfillment = norm_upper(q.fulfillment_type.as_deref());
    let like_q = norm_like(q.q.as_deref());
    let has_bal = q.has_balance_due.unwrap_or(false);

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) \
         FROM orders o \
         LEFT JOIN tenant_customers tc ON tc.id = o.customer_id AND tc.tenant_id = o.tenant_id \
         WHERE o.tenant_id=$1 \
           AND ($2::uuid IS NULL OR o.outlet_id=$2) \
           AND ($3::text[] IS NULL OR o.status::text = ANY($3::text[])) \
           AND ($4::text IS NULL OR o.order_type::text=$4) \
           AND ($5::text IS NULL OR o.fulfillment_type::text=$5) \
           AND ($6::date IS NULL OR o.pickup_date=$6) \
           AND ($7::date IS NULL OR COALESCE(o.pickup_date, (o.created_at AT TIME ZONE COALESCE(NULLIF((SELECT timezone FROM tenants WHERE id=$1), ''), 'Asia/Jakarta'))::date) >= $7) \
           AND ($8::date IS NULL OR COALESCE(o.pickup_date, (o.created_at AT TIME ZONE COALESCE(NULLIF((SELECT timezone FROM tenants WHERE id=$1), ''), 'Asia/Jakarta'))::date) <= $8) \
           AND ($9::boolean = FALSE OR (o.status NOT IN ('VOIDED','REFUNDED','EXPIRED') AND o.paid_amount < o.total_amount)) \
           AND ($10::text IS NULL OR o.order_no ILIKE $10 \
                OR COALESCE(tc.display_name,'') ILIKE $10 \
                OR COALESCE(tc.phone,'') ILIKE $10 \
                OR COALESCE(o.queue_prefix || '-' || LPAD(o.queue_no::text, 3, '0'), '') ILIKE $10 \
                OR EXISTS (SELECT 1 FROM order_items oi WHERE oi.tenant_id=o.tenant_id AND oi.order_id=o.id AND (oi.sku_snapshot ILIKE $10 OR oi.name_snapshot ILIKE $10)))",
    )
    .bind(tenant_id)
    .bind(q.outlet_id)
    .bind(&statuses)
    .bind(&order_type)
    .bind(&fulfillment)
    .bind(q.pickup_date)
    .bind(q.date_from)
    .bind(q.date_to)
    .bind(has_bal)
    .bind(&like_q)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let list: Vec<OrderHeaderRow> = sqlx::query_as(
        "SELECT o.id, o.order_no, o.outlet_id, out.name AS outlet_name, o.cashier_shift_id, o.channel::text AS channel, \
                o.order_type::text AS order_type, o.fulfillment_type::text AS fulfillment_type, \
                o.status::text AS status, o.pickup_date, o.production_start_date, o.serving_at, o.reservation_expires_at, \
                o.subtotal_amount, o.discount_amount, o.tax_amount, o.service_charge_amount, o.delivery_fee_amount, \
                o.total_amount, o.paid_amount, o.deposit_liability_amount, \
                o.total_direct_cogs_snapshot, o.queue_prefix, o.queue_no, o.estimated_ready_at, \
                tc.display_name AS customer_name, tc.phone AS customer_phone, tc.email AS customer_email, o.delivery_address, \
                o.courier_id, c.name AS courier_name, c.courier_kind::text AS courier_kind, \
                o.delivery_driver_name, o.delivery_driver_phone, o.delivery_tracking_ref, \
                o.delivery_status::text AS delivery_status, \
                o.void_reason_kind::text AS void_reason_kind, o.voided_at, o.refunded_at, o.offline_stock_conflict, o.notes, \
                o.completed_at, o.created_at \
         FROM orders o \
         LEFT JOIN outlets out ON out.id = o.outlet_id AND out.tenant_id = o.tenant_id \
         LEFT JOIN tenant_customers tc ON tc.id = o.customer_id AND tc.tenant_id = o.tenant_id \
         LEFT JOIN couriers c ON c.id = o.courier_id AND c.tenant_id = o.tenant_id \
         WHERE o.tenant_id=$1 \
           AND ($2::uuid IS NULL OR o.outlet_id=$2) \
           AND ($3::text[] IS NULL OR o.status::text = ANY($3::text[])) \
           AND ($4::text IS NULL OR o.order_type::text=$4) \
           AND ($5::text IS NULL OR o.fulfillment_type::text=$5) \
           AND ($6::date IS NULL OR o.pickup_date=$6) \
           AND ($7::date IS NULL OR COALESCE(o.pickup_date, (o.created_at AT TIME ZONE COALESCE(NULLIF((SELECT timezone FROM tenants WHERE id=$1), ''), 'Asia/Jakarta'))::date) >= $7) \
           AND ($8::date IS NULL OR COALESCE(o.pickup_date, (o.created_at AT TIME ZONE COALESCE(NULLIF((SELECT timezone FROM tenants WHERE id=$1), ''), 'Asia/Jakarta'))::date) <= $8) \
           AND ($9::boolean = FALSE OR (o.status NOT IN ('VOIDED','REFUNDED','EXPIRED') AND o.paid_amount < o.total_amount)) \
           AND ($10::text IS NULL OR o.order_no ILIKE $10 \
                OR COALESCE(tc.display_name,'') ILIKE $10 \
                OR COALESCE(tc.phone,'') ILIKE $10 \
                OR COALESCE(o.queue_prefix || '-' || LPAD(o.queue_no::text, 3, '0'), '') ILIKE $10 \
                OR EXISTS (SELECT 1 FROM order_items oi WHERE oi.tenant_id=o.tenant_id AND oi.order_id=o.id AND (oi.sku_snapshot ILIKE $10 OR oi.name_snapshot ILIKE $10))) \
         ORDER BY o.created_at DESC LIMIT $11 OFFSET $12",
    )
    .bind(tenant_id)
    .bind(q.outlet_id)
    .bind(&statuses)
    .bind(&order_type)
    .bind(&fulfillment)
    .bind(q.pickup_date)
    .bind(q.date_from)
    .bind(q.date_to)
    .bind(has_bal)
    .bind(&like_q)
    .bind(i64::from(per_page))
    .bind(i64::from(offset))
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok((list, total, page, per_page))
}

pub async fn load_order_production_batches_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    order_id: Uuid,
) -> AppResult<Vec<OrderProductionBatchDto>> {
    let rows: Vec<(Uuid, String, String, Decimal)> = sqlx::query_as(
        "SELECT pb.id, pb.batch_code, pb.status::text, SUM(pbo.allocated_qty) \
         FROM production_batch_orders pbo \
         JOIN production_batches pb ON pb.id = pbo.production_batch_id AND pb.tenant_id = pbo.tenant_id \
         WHERE pbo.tenant_id=$1 AND pbo.order_id=$2 AND pb.deleted_at IS NULL \
         GROUP BY pb.id, pb.batch_code, pb.status \
         ORDER BY pb.created_at DESC",
    )
    .bind(tenant_id)
    .bind(order_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|(batch_id, batch_code, status, qty)| OrderProductionBatchDto {
            batch_id,
            batch_code,
            status,
            allocated_qty: round_scale4(qty).to_string(),
        })
        .collect())
}

/// `GET /api/v1/orders/summary` — Server-authoritative KPI aggregates across all matching rows
/// (not limited to the current paginated slice).
pub async fn get_orders_summary(
    State(st): State<AppState>,
    t: TenantContext,
    Query(q): Query<ListOrdersQuery>,
) -> AppResult<Json<ApiEnvelope<OrderSummaryDto>>> {
    t.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_CASHIER, ROLE_KITCHEN])?;
    let include_cost = can_view_order_cost(&t.role, t.user.is_superadmin);
    let order_type = norm_upper(q.order_type.as_deref());
    let fulfillment = norm_upper(q.fulfillment_type.as_deref());
    let like_q = norm_like(q.q.as_deref());

    #[derive(sqlx::FromRow)]
    struct SumRow {
        total: i64,
        po_count: i64,
        walk_in_count: i64,
        awaiting_count: i64,
        pending_payment_count: i64,
        awaiting_verification_count: i64,
        confirmed_count: i64,
        in_prod_count: i64,
        ready_count: i64,
        completed_count: i64,
        terminal_count: i64,
        voided_count: i64,
        refunded_count: i64,
        expired_count: i64,
        outstanding_count: i64,
        gross_total: Decimal,
        paid_total: Decimal,
        outstanding_total: Decimal,
        total_cogs: Decimal,
    }

    let dto = with_tenant_tx(&st.pg, t.tenant_id, t.user.user_id, move |mut tx| async move {
        let r: SumRow = sqlx::query_as(
            "SELECT \
               COUNT(*)::bigint AS total, \
               COUNT(*) FILTER (WHERE o.order_type='PRE_ORDER')::bigint AS po_count, \
               COUNT(*) FILTER (WHERE o.order_type='WALK_IN')::bigint AS walk_in_count, \
               COUNT(*) FILTER (WHERE o.status IN ('PENDING_PAYMENT','AWAITING_VERIFICATION'))::bigint AS awaiting_count, \
               COUNT(*) FILTER (WHERE o.status='PENDING_PAYMENT')::bigint AS pending_payment_count, \
               COUNT(*) FILTER (WHERE o.status='AWAITING_VERIFICATION')::bigint AS awaiting_verification_count, \
               COUNT(*) FILTER (WHERE o.status='CONFIRMED')::bigint AS confirmed_count, \
               COUNT(*) FILTER (WHERE o.status='IN_PRODUCTION')::bigint AS in_prod_count, \
               COUNT(*) FILTER (WHERE o.status='READY')::bigint AS ready_count, \
               COUNT(*) FILTER (WHERE o.status='COMPLETED')::bigint AS completed_count, \
               COUNT(*) FILTER (WHERE o.status IN ('VOIDED','REFUNDED','EXPIRED'))::bigint AS terminal_count, \
               COUNT(*) FILTER (WHERE o.status='VOIDED')::bigint AS voided_count, \
               COUNT(*) FILTER (WHERE o.status='REFUNDED')::bigint AS refunded_count, \
               COUNT(*) FILTER (WHERE o.status='EXPIRED')::bigint AS expired_count, \
               COUNT(*) FILTER (WHERE o.status NOT IN ('VOIDED','REFUNDED','EXPIRED') AND o.paid_amount < o.total_amount)::bigint AS outstanding_count, \
               COALESCE(SUM(o.total_amount) FILTER (WHERE o.status NOT IN ('VOIDED','REFUNDED','EXPIRED')), 0) AS gross_total, \
               COALESCE(SUM(o.paid_amount) FILTER (WHERE o.status NOT IN ('VOIDED','REFUNDED','EXPIRED')), 0) AS paid_total, \
               COALESCE(SUM(GREATEST(o.total_amount - o.paid_amount, 0)) FILTER (WHERE o.status NOT IN ('VOIDED','REFUNDED','EXPIRED')), 0) AS outstanding_total, \
               COALESCE(SUM(o.total_direct_cogs_snapshot) FILTER (WHERE o.status='COMPLETED'), 0) AS total_cogs \
             FROM orders o \
             LEFT JOIN tenant_customers tc ON tc.id = o.customer_id AND tc.tenant_id = o.tenant_id \
             WHERE o.tenant_id=$1 \
               AND ($2::uuid IS NULL OR o.outlet_id=$2) \
               AND ($3::text IS NULL OR o.order_type::text=$3) \
               AND ($4::text IS NULL OR o.fulfillment_type::text=$4) \
               AND ($5::date IS NULL OR COALESCE(o.pickup_date, (o.created_at AT TIME ZONE COALESCE(NULLIF((SELECT timezone FROM tenants WHERE id=$1), ''), 'Asia/Jakarta'))::date) >= $5) \
               AND ($6::date IS NULL OR COALESCE(o.pickup_date, (o.created_at AT TIME ZONE COALESCE(NULLIF((SELECT timezone FROM tenants WHERE id=$1), ''), 'Asia/Jakarta'))::date) <= $6) \
               AND ($7::text IS NULL OR o.order_no ILIKE $7 \
                    OR COALESCE(tc.display_name,'') ILIKE $7 \
                    OR COALESCE(tc.phone,'') ILIKE $7 \
                    OR COALESCE(o.queue_prefix || '-' || LPAD(o.queue_no::text, 3, '0'), '') ILIKE $7 \
                    OR EXISTS (SELECT 1 FROM order_items oi WHERE oi.tenant_id=o.tenant_id AND oi.order_id=o.id AND (oi.sku_snapshot ILIKE $7 OR oi.name_snapshot ILIKE $7)))",
        )
        .bind(t.tenant_id)
        .bind(q.outlet_id)
        .bind(&order_type)
        .bind(&fulfillment)
        .bind(q.date_from)
        .bind(q.date_to)
        .bind(&like_q)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let sum_dto = OrderSummaryDto {
            total: r.total,
            po_count: r.po_count,
            walk_in_count: r.walk_in_count,
            awaiting_count: r.awaiting_count,
            pending_payment_count: r.pending_payment_count,
            awaiting_verification_count: r.awaiting_verification_count,
            confirmed_count: r.confirmed_count,
            in_prod_count: r.in_prod_count,
            ready_count: r.ready_count,
            completed_count: r.completed_count,
            terminal_count: r.terminal_count,
            voided_count: r.voided_count,
            refunded_count: r.refunded_count,
            expired_count: r.expired_count,
            outstanding_count: r.outstanding_count,
            gross_total: round_scale4(r.gross_total).to_string(),
            paid_total: round_scale4(r.paid_total).to_string(),
            outstanding_total: round_scale4(r.outstanding_total).to_string(),
            total_direct_cogs: include_cost.then(|| round_scale4(r.total_cogs).to_string()),
        };
        Ok((sum_dto, tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan pesanan")))
}
