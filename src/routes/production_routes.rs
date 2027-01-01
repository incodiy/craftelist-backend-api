use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use craftelist_core::{round_scale4, ProductionBatchStatus};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::routes::production_dto::{
    parse_sub_map, BatchStockCheckDto, BatchStockItemDto, BatchSummaryQuery,
    CompleteProductionBatchRequest, CreateProductionBatchRequest, ListBatchesQuery,
    ProductionBatchDetailDto, ProductionBatchDto, ProductionBatchSummaryDto,
    ProductionRecipeContextDto, RecipeProductionContextQuery, UpdateProductionBatchRequest,
};
use crate::services::inventory_fefo_service::{
    expand_recipe_demand_in_tx, invalidate_alerts_cache, require_idempotency_key,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::production_complete_service::complete_batch_in_tx;
use crate::services::production_context_service::fetch_recipe_production_context_in_tx;
use crate::services::production_ops_service::{
    delete_batch_in_tx, enrich_batches_actor_names, enrich_single_batch_actors,
    fetch_batch_summary_in_tx, update_batch_in_tx,
};
use crate::services::production_service::{
    create_batch_in_tx, fetch_batch_detail_in_tx, fetch_batches_in_tx,
    transition_batch_simple_in_tx, BatchListFilter,
};
use crate::services::production_stock_helper::{
    fetch_item_stock_in_tx, fetch_sub_candidates_in_tx, fetch_tenant_today_in_tx,
    resolve_production_source_warehouse, ProductionStockScope,
};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_service::{
    can_view_production_costs_in_tx, ensure_outlet_access_in_tx, ensure_production_manage_in_tx,
    resolve_allowed_outlet_ids_in_tx,
};
use crate::AppState;

const ALLOWED_READ_ROLES: &[&str] = &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN, ROLE_FINANCE_ADMIN];
const ALLOWED_MANAGE_ROLES: &[&str] = &[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN];

fn extract_optional_idem(headers: &HeaderMap) -> Option<String> {
    headers
        .get("idempotency-key")
        .or_else(|| headers.get("Idempotency-Key"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| s.len() >= 8 && s.len() <= 120)
        .map(str::to_owned)
}

async fn ensure_batch_outlet_access(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ctx: &TenantContext,
    batch_id: Uuid,
) -> AppResult<Uuid> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT outlet_id FROM production_batches \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(batch_id)
    .bind(ctx.tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((outlet_id,)) = row else {
        return Err(AppError::NotFound("Batch produksi tidak ditemukan".to_owned()));
    };
    ensure_outlet_access_in_tx(
        tx,
        ctx.tenant_id,
        ctx.user.user_id,
        &ctx.role,
        ctx.user.is_superadmin,
        outlet_id,
    )
    .await?;
    Ok(outlet_id)
}

pub async fn list_batches(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListBatchesQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ProductionBatchDto>>>> {
    ctx.require_roles(ALLOWED_READ_ROLES)?;
    let (p, pp, off) = normalize_pagination(&MasterPaginationQuery {
        page: q.page,
        per_page: q.per_page,
    });
    let (pairs, tot) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let cost_visible = can_view_production_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let res = fetch_batches_in_tx(
                &mut tx,
                ctx.tenant_id,
                BatchListFilter {
                    outlet_id: q.outlet_id,
                    allowed_outlets: &allowed,
                    status: q.status.as_deref(),
                    search: q.search.as_deref(),
                    per_page: pp,
                    offset: off,
                    cost_visible,
                },
            ).await?;
            Ok((res, tx))
        },
    ).await?;
    let items = enrich_batches_actor_names(&st.pg, pairs).await?;

    Ok(Json(ApiEnvelope::ok_paginated(items, page_meta(p, pp, tot), "Daftar batch produksi")))
}

pub async fn get_batch_summary(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<BatchSummaryQuery>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchSummaryDto>>> {
    ctx.require_roles(ALLOWED_READ_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id,
            ).await?;
            let cost_visible = can_view_production_costs_in_tx(
                &mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin,
            ).await?;
            let sum = fetch_batch_summary_in_tx(&mut tx, ctx.tenant_id, &allowed, q.outlet_id, cost_visible).await?;
            Ok((sum, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Ringkasan batch produksi")))
}

pub async fn get_recipe_production_context(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Query(q): Query<RecipeProductionContextQuery>,
) -> AppResult<Json<ApiEnvelope<ProductionRecipeContextDto>>> {
    ctx.require_roles(ALLOWED_MANAGE_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_production_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            ensure_outlet_access_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, q.outlet_id).await?;
            let cost_visible = can_view_production_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let res = fetch_recipe_production_context_in_tx(
                &mut tx, ctx.tenant_id, recipe_id, q.outlet_id, q.exclude_batch_id, cost_visible,
            ).await?;
            Ok((res, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Konteks produksi resep")))
}

pub async fn get_batch_detail(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDetailDto>>> {
    ctx.require_roles(ALLOWED_READ_ROLES)?;
    let (mut dto, actors) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let _ = ensure_batch_outlet_access(&mut tx, &ctx, batch_id).await?;
            let cost_visible = can_view_production_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let detail = fetch_batch_detail_in_tx(&mut tx, ctx.tenant_id, batch_id, cost_visible).await?;
            Ok((detail, tx))
        },
    ).await?;
    dto.batch = enrich_single_batch_actors(&st.pg, dto.batch, actors).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Detail batch produksi")))
}

pub async fn create_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    headers: HeaderMap,
    Json(req): Json<CreateProductionBatchRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductionBatchDto>>)> {
    ctx.require_roles(ALLOWED_MANAGE_ROLES)?;
    let idem_key = extract_optional_idem(&headers);
    let (replayed, dto) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_production_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            ensure_outlet_access_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, req.outlet_id).await?;
            let cost_visible = can_view_production_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let res = create_batch_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, idem_key.as_deref(), cost_visible, &req).await?;
            Ok((res, tx))
        },
    ).await?;
    let code = if replayed { StatusCode::OK } else { StatusCode::CREATED };
    Ok((code, Json(ApiEnvelope::ok(dto, "Batch produksi direncanakan"))))
}

pub async fn update_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
    Json(req): Json<UpdateProductionBatchRequest>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(ALLOWED_MANAGE_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_production_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let _ = ensure_batch_outlet_access(&mut tx, &ctx, batch_id).await?;
            if let Some(new_oid) = req.outlet_id {
                ensure_outlet_access_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, &ctx.role, ctx.user.is_superadmin, new_oid).await?;
            }
            let cost_visible = can_view_production_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let res = update_batch_in_tx(&mut tx, ctx.tenant_id, batch_id, cost_visible, &req).await?;
            Ok((res, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Batch produksi diperbarui")))
}

pub async fn delete_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(ALLOWED_MANAGE_ROLES)?;
    with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_production_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let _ = ensure_batch_outlet_access(&mut tx, &ctx, batch_id).await?;
            delete_batch_in_tx(&mut tx, ctx.tenant_id, batch_id).await?;
            Ok(((), tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "deleted": true }), "Batch dibatalkan dihapus")))
}

pub async fn check_batch_stock(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<BatchStockCheckDto>>> {
    ctx.require_roles(ALLOWED_READ_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let outlet_id = ensure_batch_outlet_access(&mut tx, &ctx, batch_id).await?;
            let cost_visible = can_view_production_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let today = fetch_tenant_today_in_tx(&mut tx, ctx.tenant_id).await?;
            let (source_wh_id, source_wh_name) =
                resolve_production_source_warehouse(&mut tx, ctx.tenant_id, outlet_id).await?;

            let b: (Uuid, Decimal, Option<serde_json::Value>, Option<i32>) = sqlx::query_as(
                "SELECT pb.recipe_id, pb.multiplier, pb.substitution_map_json, ii.default_shelf_life_days \
                 FROM production_batches pb \
                 JOIN recipes r ON r.id = pb.recipe_id \
                 JOIN inventory_items ii ON ii.id = r.output_inventory_item_id \
                 WHERE pb.id = $1 AND pb.tenant_id = $2 AND pb.deleted_at IS NULL",
            )
            .bind(batch_id)
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let sub_map = parse_sub_map(b.2);
            let demand = expand_recipe_demand_in_tx(&mut tx, ctx.tenant_id, b.0, b.1, &sub_map).await?;
            let mut items = Vec::with_capacity(demand.len());
            let mut all_ok = true;
            let mut any_expired = false;
            let mut est_cost = Decimal::ZERO;

            for (iid, (name, req_qty)) in demand {
                let meta: (String, String, Decimal) = sqlx::query_as(
                    "SELECT ii.sku_code, u.code, ii.reference_unit_cost FROM inventory_items ii \
                     JOIN units u ON u.id = ii.base_unit_id WHERE ii.id = $1 AND ii.tenant_id = $2",
                )
                .bind(iid).bind(ctx.tenant_id).fetch_one(&mut *tx).await.map_err(map_db_err)?;

                let scope = ProductionStockScope {
                    tenant_id: ctx.tenant_id,
                    outlet_id: Some(outlet_id),
                    source_wh_id,
                    allowed_outlets: &[],
                    cutoff_date: today,
                };
                let (avail, exp_qty) = fetch_item_stock_in_tx(&mut tx, scope, iid).await?;
                let (_, sub_cands) =
                    fetch_sub_candidates_in_tx(&mut tx, scope, iid, cost_visible).await?;
                let ok = avail >= req_qty;
                let has_exp = exp_qty > Decimal::ZERO;
                if !ok { all_ok = false; }
                if has_exp { any_expired = true; }
                est_cost += req_qty * meta.2;

                items.push(BatchStockItemDto {
                    inventory_item_id: iid,
                    sku_code: meta.0,
                    item_name: name,
                    base_unit_code: meta.1,
                    required_qty: round_scale4(req_qty).to_string(),
                    available_non_expired_qty: avail.to_string(),
                    expired_qty: exp_qty.to_string(),
                    has_expired_lot: has_exp,
                    status: if ok { "CUKUP".to_owned() } else { "BELI".to_owned() },
                    substitution_candidates: sub_cands,
                });
            }
            Ok((
                BatchStockCheckDto {
                    all_sufficient: all_ok,
                    has_expired_lots: any_expired,
                    source_warehouse_name: source_wh_name,
                    default_shelf_life_days: b.3,
                    estimated_material_cost: cost_visible.then(|| round_scale4(est_cost).to_string()),
                    cost_visible,
                    items,
                },
                tx,
            ))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Hasil cek kecukupan stok FEFO")))
}

pub async fn start_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(ALLOWED_MANAGE_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_production_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let _ = ensure_batch_outlet_access(&mut tx, &ctx, batch_id).await?;
            let cost_visible = can_view_production_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let updated = transition_batch_simple_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, batch_id, cost_visible,
                ProductionBatchStatus::InProgress, "IN_PROGRESS",
            ).await?;
            Ok((updated, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Batch produksi dimulai")))
}

pub async fn cancel_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(ALLOWED_MANAGE_ROLES)?;
    let dto = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_production_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let _ = ensure_batch_outlet_access(&mut tx, &ctx, batch_id).await?;
            let cost_visible = can_view_production_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let updated = transition_batch_simple_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, batch_id, cost_visible,
                ProductionBatchStatus::Cancelled, "CANCELLED",
            ).await?;
            Ok((updated, tx))
        },
    ).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Batch produksi dibatalkan")))
}

pub async fn complete_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<CompleteProductionBatchRequest>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(ALLOWED_MANAGE_ROLES)?;
    let idem = require_idempotency_key(&headers)?;
    let tenant_id = ctx.tenant_id;
    let (replayed, outlet_id, dto) = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_production_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let _ = ensure_batch_outlet_access(&mut tx, &ctx, batch_id).await?;
            let cost_visible = can_view_production_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let res = complete_batch_in_tx(
                &mut tx, ctx.tenant_id, ctx.user.user_id, batch_id, &idem, cost_visible, &req,
            ).await?;
            Ok((res, tx))
        },
    ).await?;
    if !replayed {
        invalidate_alerts_cache(&st.redis, tenant_id, outlet_id).await;
    }
    Ok(Json(ApiEnvelope::ok(dto, "Penyelesaian batch produksi berhasil")))
}
