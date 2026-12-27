use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::routes::purchase_detail_routes::{fetch_po_previews_batch, PurchaseItemPreviewDto};
use crate::services::inventory_fefo_service::{invalidate_alerts_cache, require_idempotency_key};
use crate::services::master_validation::MasterListQuery;
use crate::services::purchase_service::{create_purchase_in_tx, parse_and_validate_purchase};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

pub type PoRow = (
    Uuid,
    String,
    Uuid,
    String,
    Uuid,
    String,
    String,
    Option<String>,
    NaiveDate,
    Decimal,
    Decimal,
    String,
    Option<NaiveDate>,
    String,
);

#[derive(Debug, Deserialize, ToSchema)]
pub struct PurchaseOrderItemInput {
    pub inventory_item_id: Uuid,
    pub qty_purchased: String,
    pub qty_base_received: String,
    pub pack_price: String,
    pub actual_total_cost: String,
    pub update_reference_cost: Option<bool>,
    pub lot_code: String,
    pub expiry_date: Option<NaiveDate>,
    pub storage_location_id: Uuid,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreatePurchaseRequest {
    pub outlet_id: Uuid,
    pub supplier_id: Uuid,
    pub purchase_date: NaiveDate,
    pub payment_status: String,
    pub paid_amount: Option<String>,
    pub payment_method_id: Option<Uuid>,
    pub due_date: Option<NaiveDate>,
    pub items: Vec<PurchaseOrderItemInput>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PurchaseOrderDto {
    pub id: Uuid,
    pub po_number: String,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub supplier_id: Uuid,
    pub supplier_code: String,
    pub supplier_name: String,
    pub supplier_phone: Option<String>,
    pub purchase_date: NaiveDate,
    pub total_amount: String,
    pub paid_amount: String,
    pub payment_status: String,
    pub due_date: Option<NaiveDate>,
    pub status: String,
    pub item_count: i64,
    pub items_preview: Vec<PurchaseItemPreviewDto>,
}

pub fn map_po(
    r: PoRow,
    item_count: i64,
    items_preview: Vec<PurchaseItemPreviewDto>,
) -> PurchaseOrderDto {
    PurchaseOrderDto {
        id: r.0,
        po_number: r.1,
        outlet_id: r.2,
        outlet_name: r.3,
        supplier_id: r.4,
        supplier_code: r.5,
        supplier_name: r.6,
        supplier_phone: r.7,
        purchase_date: r.8,
        total_amount: r.9.to_string(),
        paid_amount: r.10.to_string(),
        payment_status: r.11,
        due_date: r.12,
        status: r.13,
        item_count,
        items_preview,
    }
}

pub async fn list_purchases(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PurchaseOrderDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let p = q.page.unwrap_or(1).max(1);
    let pp = q.per_page.unwrap_or(20).clamp(1, 100);
    let off = (p - 1) * pp;
    let oid = q.outlet_id;
    let (items, tot): (Vec<PurchaseOrderDto>, i64) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM purchase_orders \
                 WHERE tenant_id=$1 AND deleted_at IS NULL AND ($2::uuid IS NULL OR outlet_id=$2)",
            )
            .bind(ctx.tenant_id)
            .bind(oid)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let rows: Vec<PoRow> = sqlx::query_as(
                "SELECT po.id, po.po_number, po.outlet_id, o.name, po.supplier_id, \
                        s.code, s.name, s.phone, po.purchase_date, po.total_amount, \
                        po.paid_amount, po.payment_status::text, po.due_date, po.status::text \
                 FROM purchase_orders po \
                 JOIN outlets o ON o.id = po.outlet_id \
                 JOIN suppliers s ON s.id = po.supplier_id \
                 WHERE po.tenant_id=$1 AND po.deleted_at IS NULL \
                   AND ($2::uuid IS NULL OR po.outlet_id=$2) \
                 ORDER BY po.purchase_date DESC, po.created_at DESC LIMIT $3 OFFSET $4",
            )
            .bind(ctx.tenant_id)
            .bind(oid)
            .bind(i64::from(pp))
            .bind(i64::from(off))
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let po_ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
            let (mut counts, mut previews) =
                fetch_po_previews_batch(&mut tx, ctx.tenant_id, &po_ids).await?;
            let items = rows
                .into_iter()
                .map(|r| {
                    let id = r.0;
                    let cnt = counts.remove(&id).unwrap_or(0);
                    let prev = previews.remove(&id).unwrap_or_default();
                    map_po(r, cnt, prev)
                })
                .collect();
            Ok(((items, tot.0), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        page_meta(p, pp, tot),
        "Daftar pembelian bahan",
    )))
}

pub async fn create_purchase(
    State(st): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Json(req): Json<CreatePurchaseRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<PurchaseOrderDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let idem = require_idempotency_key(&headers)?;
    let validated = parse_and_validate_purchase(&req)?;
    let outlet_id = req.outlet_id;

    let (replayed, dto): (bool, PurchaseOrderDto) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res =
                create_purchase_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &idem, &req, &validated)
                    .await?;
            Ok((res, tx))
        },
    )
    .await?;

    if !replayed {
        invalidate_alerts_cache(&st.redis, ctx.tenant_id, Some(outlet_id)).await;
    }
    let status = if replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    let msg = if replayed {
        "Pembelian sudah pernah dicatat (idempoten)"
    } else {
        "Pembelian dicatat dan lot FEFO diterbitkan"
    };
    Ok((status, Json(ApiEnvelope::ok(dto, msg))))
}
