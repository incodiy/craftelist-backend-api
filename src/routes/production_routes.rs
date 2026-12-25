use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use craftelist_core::{round_scale4, ProductionBatchStatus};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::routes::production_dto::{
    parse_sub_map, BatchStockCheckDto, BatchStockItemDto, CompleteProductionBatchRequest,
    CreateProductionBatchRequest, ListBatchesQuery, ProductionBatchDetailDto, ProductionBatchDto,
};
use crate::services::inventory_fefo_service::{
    expand_recipe_demand_in_tx, invalidate_alerts_cache, require_idempotency_key,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::production_complete_service::complete_batch_in_tx;
use crate::services::production_service::{
    create_batch_in_tx, fetch_batch_detail_in_tx, fetch_batches_in_tx,
    transition_batch_simple_in_tx,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

const ALLOWED_PRODUCTION_ROLES: &[&str] = &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN];

pub async fn list_batches(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListBatchesQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ProductionBatchDto>>>> {
    ctx.require_roles(ALLOWED_PRODUCTION_ROLES)?;
    let (p, pp, off) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let outlet_id = q.outlet_id;
    let status = q.status;
    let search = q.search;

    let (items, tot) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = fetch_batches_in_tx(
                &mut tx,
                ctx.tenant_id,
                outlet_id,
                status.as_deref(),
                search.as_deref(),
                pp,
                off,
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        page_meta(p, pp, tot),
        "Daftar batch produksi",
    )))
}

pub async fn get_batch_detail(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDetailDto>>> {
    ctx.require_roles(ALLOWED_PRODUCTION_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let detail = fetch_batch_detail_in_tx(&mut tx, ctx.tenant_id, batch_id).await?;
            Ok((detail, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail batch produksi")))
}

pub async fn create_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateProductionBatchRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductionBatchDto>>)> {
    ctx.require_roles(ALLOWED_PRODUCTION_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let created = create_batch_in_tx(&mut tx, ctx.tenant_id, &req).await?;
            Ok((created, tx))
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Batch produksi direncanakan")),
    ))
}

pub async fn check_batch_stock(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<BatchStockCheckDto>>> {
    ctx.require_roles(ALLOWED_PRODUCTION_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let b: Option<(Uuid, Uuid, Decimal, Option<serde_json::Value>)> = sqlx::query_as(
                "SELECT outlet_id, recipe_id, multiplier, substitution_map_json
                 FROM production_batches WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
            )
            .bind(batch_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((outlet_id, recipe_id, mult, sub_raw)) = b else {
                return Err(AppError::NotFound(
                    "Batch produksi tidak ditemukan".to_owned(),
                ));
            };
            let sub_map = parse_sub_map(sub_raw);
            let demand =
                expand_recipe_demand_in_tx(&mut tx, ctx.tenant_id, recipe_id, mult, &sub_map)
                    .await?;
            let mut items = Vec::with_capacity(demand.len());
            let mut all_ok = true;
            let mut any_expired = false;

            for (iid, (name, req_qty)) in demand {
                let meta: (String, String) = sqlx::query_as(
                    "SELECT ii.sku_code, u.code FROM inventory_items ii
                     JOIN units u ON u.id = ii.base_unit_id WHERE ii.id = $1 AND ii.tenant_id = $2",
                )
                .bind(iid)
                .bind(ctx.tenant_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;

                let stock: (Decimal, Decimal) = sqlx::query_as(
                    "SELECT
                        COALESCE(SUM(qty_remaining) FILTER (WHERE expiry_date IS NULL OR expiry_date >= CURRENT_DATE), 0),
                        COALESCE(SUM(qty_remaining) FILTER (WHERE expiry_date < CURRENT_DATE), 0)
                     FROM inventory_lots
                     WHERE tenant_id = $1 AND outlet_id = $2 AND inventory_item_id = $3
                       AND deleted_at IS NULL AND qty_remaining > 0",
                )
                .bind(ctx.tenant_id)
                .bind(outlet_id)
                .bind(iid)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;

                let ok = stock.0 >= req_qty;
                let has_exp = stock.1 > Decimal::ZERO;
                if !ok {
                    all_ok = false;
                }
                if has_exp {
                    any_expired = true;
                }
                items.push(BatchStockItemDto {
                    inventory_item_id: iid,
                    sku_code: meta.0,
                    item_name: name,
                    base_unit_code: meta.1,
                    required_qty: round_scale4(req_qty).to_string(),
                    available_non_expired_qty: round_scale4(stock.0).to_string(),
                    expired_qty: round_scale4(stock.1).to_string(),
                    has_expired_lot: has_exp,
                    status: if ok {
                        "CUKUP".to_owned()
                    } else {
                        "BELI".to_owned()
                    },
                });
            }
            Ok((
                BatchStockCheckDto {
                    all_sufficient: all_ok,
                    has_expired_lots: any_expired,
                    items,
                },
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Hasil cek kecukupan stok FEFO")))
}

pub async fn start_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(ALLOWED_PRODUCTION_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let updated = transition_batch_simple_in_tx(
                &mut tx,
                ctx.tenant_id,
                batch_id,
                ProductionBatchStatus::InProgress,
                "IN_PROGRESS",
            )
            .await?;
            Ok((updated, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Batch produksi dimulai")))
}

pub async fn cancel_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(ALLOWED_PRODUCTION_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let updated = transition_batch_simple_in_tx(
                &mut tx,
                ctx.tenant_id,
                batch_id,
                ProductionBatchStatus::Cancelled,
                "CANCELLED",
            )
            .await?;
            Ok((updated, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Batch produksi dibatalkan")))
}

pub async fn complete_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<CompleteProductionBatchRequest>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(ALLOWED_PRODUCTION_ROLES)?;
    let idem = require_idempotency_key(&headers)?;
    let (replayed, outlet_id, dto) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = complete_batch_in_tx(
                &mut tx,
                ctx.tenant_id,
                ctx.user.user_id,
                batch_id,
                &idem,
                &req,
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;
    if !replayed {
        invalidate_alerts_cache(&st.redis, ctx.tenant_id, outlet_id).await;
    }
    Ok(Json(ApiEnvelope::ok(
        dto,
        "Penyelesaian batch produksi berhasil",
    )))
}
