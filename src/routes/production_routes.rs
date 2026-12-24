use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::Utc;
use craftelist_core::{compute_actual_unit_cogs, ProductionBatchStatus};
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::routes::production_dto::{
    map_batch, parse_sub_map, BatchRow, BatchStockCheckDto, BatchStockItemDto,
    CompleteProductionBatchRequest, CreateProductionBatchRequest, ProductionBatchDto,
};
use crate::services::inventory_fefo_service::{
    deduct_fefo_in_tx, expand_recipe_demand_in_tx, guard_batch_transition, invalidate_alerts_cache,
    require_idempotency_key, FefoDeductParams,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec, parse_pos_dec};
use crate::AppState;

const BATCH_COLS: &str = "id, batch_code, outlet_id, recipe_id, multiplier, expected_yield_qty, \
    actual_yield_qty, total_actual_material_cost, unit_direct_cogs, waste_spoilage_expense, \
    waste_reason_id, status::text, output_lot_id";

pub async fn list_batches(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<ProductionBatchDto>>>> {
    let (p, pp, off) = normalize_pagination(&q);
    let sql = format!(
        "SELECT {BATCH_COLS} FROM production_batches WHERE tenant_id=$1 AND deleted_at IS NULL \
         ORDER BY created_at DESC LIMIT $2 OFFSET $3"
    );
    let (rows, tot): (Vec<BatchRow>, i64) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM production_batches WHERE tenant_id=$1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let rows: Vec<BatchRow> = sqlx::query_as(&sql)
                .bind(ctx.tenant_id)
                .bind(i64::from(pp))
                .bind(i64::from(off))
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?;
            Ok(((rows, tot.0), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        rows.into_iter().map(map_batch).collect(),
        page_meta(p, pp, tot),
        "Daftar batch produksi",
    )))
}

pub async fn create_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CreateProductionBatchRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductionBatchDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let mult = parse_pos_dec("multiplier", &req.multiplier)?;
    let batch_id = Uuid::now_v7();
    let batch_hex = batch_id.simple().to_string();
    let short_tag = batch_hex[batch_hex.len() - 8..].to_ascii_uppercase();
    let batch_code = format!("BATCH-{}-{short_tag}", Utc::now().format("%Y%m%d"));
    let sub_json = if req.substitution_map.is_empty() {
        None
    } else {
        Some(serde_json::to_value(&req.substitution_map).unwrap_or(serde_json::Value::Null))
    };
    let ins_sql = format!(
        "INSERT INTO production_batches \
            (id, tenant_id, outlet_id, recipe_id, batch_code, multiplier, \
             expected_yield_qty, status, substitution_map_json) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,'PLANNED'::production_batch_status,$8) \
         RETURNING {BATCH_COLS}"
    );
    let dto: ProductionBatchDto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let rec: Option<(Decimal, Decimal)> = sqlx::query_as(
                "SELECT base_recipe_multiplier, expected_yield_qty FROM recipes \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(req.recipe_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((base_mult, base_yield)) = rec else {
                return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
            };
            let exp_yield = base_yield * (mult / base_mult);
            let row: BatchRow = sqlx::query_as(&ins_sql)
                .bind(batch_id)
                .bind(ctx.tenant_id)
                .bind(req.outlet_id)
                .bind(req.recipe_id)
                .bind(&batch_code)
                .bind(mult)
                .bind(exp_yield)
                .bind(sub_json)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;

            for link in &req.linked_orders {
                let qty = parse_pos_dec("allocated_qty", &link.allocated_qty)?;
                let Some(oi_id) = link.order_item_id else {
                    return Err(AppError::validation(
                        "linked_orders.order_item_id",
                        "order_item_id wajib diisi untuk tautan batch PO",
                    ));
                };
                sqlx::query(
                    "INSERT INTO production_batch_orders \
                        (id, tenant_id, production_batch_id, order_id, order_item_id, allocated_qty) \
                     VALUES ($1,$2,$3,$4,$5,$6)",
                )
                .bind(Uuid::now_v7())
                .bind(ctx.tenant_id)
                .bind(batch_id)
                .bind(link.order_id)
                .bind(oi_id)
                .bind(qty)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
            }
            Ok((map_batch(row), tx))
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
    let dto: BatchStockCheckDto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let b: Option<(Uuid, Uuid, Decimal, Option<serde_json::Value>)> = sqlx::query_as(
                "SELECT outlet_id, recipe_id, multiplier, substitution_map_json \
                 FROM production_batches WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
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
            for (iid, (name, req_qty)) in demand {
                let avail: (Decimal,) = sqlx::query_as(
                    "SELECT COALESCE(SUM(qty_remaining), 0) FROM inventory_lots \
                     WHERE tenant_id=$1 AND outlet_id=$2 AND inventory_item_id=$3 \
                       AND deleted_at IS NULL AND qty_remaining > 0 \
                       AND (expiry_date IS NULL OR expiry_date >= CURRENT_DATE)",
                )
                .bind(ctx.tenant_id)
                .bind(outlet_id)
                .bind(iid)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;
                let ok = avail.0 >= req_qty;
                if !ok {
                    all_ok = false;
                }
                items.push(BatchStockItemDto {
                    inventory_item_id: iid,
                    item_name: name,
                    required_qty: req_qty.to_string(),
                    available_non_expired_qty: avail.0.to_string(),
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
                    items,
                },
                tx,
            ))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Hasil cek kecukupan stok FEFO")))
}

async fn transition_batch_simple(
    st: &AppState,
    ctx: &TenantContext,
    batch_id: Uuid,
    target: ProductionBatchStatus,
    target_sql: &'static str,
    ok_msg: &'static str,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let upd_sql = format!(
        "UPDATE production_batches SET status='{target_sql}'::production_batch_status, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 RETURNING {BATCH_COLS}"
    );
    let tenant_id = ctx.tenant_id;
    let user_id = ctx.user.user_id;
    let dto: ProductionBatchDto =
        with_tenant_tx(&st.pg, tenant_id, user_id, move |mut tx| async move {
            let cur: Option<(String,)> = sqlx::query_as(
                "SELECT status::text FROM production_batches \
             WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(batch_id)
            .bind(tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some((status_str,)) = cur else {
                return Err(AppError::NotFound(
                    "Batch produksi tidak ditemukan".to_owned(),
                ));
            };
            guard_batch_transition(&status_str, target)?;
            let row: BatchRow = sqlx::query_as(&upd_sql)
                .bind(batch_id)
                .bind(tenant_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;
            Ok((map_batch(row), tx))
        })
        .await?;
    Ok(Json(ApiEnvelope::ok(dto, ok_msg)))
}

pub async fn start_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    transition_batch_simple(
        &st,
        &ctx,
        batch_id,
        ProductionBatchStatus::InProgress,
        "IN_PROGRESS",
        "Batch produksi dimulai",
    )
    .await
}

pub async fn cancel_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    transition_batch_simple(
        &st,
        &ctx,
        batch_id,
        ProductionBatchStatus::Cancelled,
        "CANCELLED",
        "Batch produksi dibatalkan",
    )
    .await
}

pub async fn complete_batch(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(batch_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<CompleteProductionBatchRequest>,
) -> AppResult<Json<ApiEnvelope<ProductionBatchDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let idem = require_idempotency_key(&headers)?;
    let actual_yield = parse_non_neg_dec("actual_yield_qty", &req.actual_yield_qty)?;
    if actual_yield.is_zero() && req.waste_reason_id.is_none() {
        return Err(AppError::validation(
            "waste_reason_id",
            "waste_reason_id wajib diisi ketika actual_yield_qty = 0",
        ));
    }
    let sel_sql =
        format!("SELECT {BATCH_COLS} FROM production_batches WHERE id=$1 AND tenant_id=$2");
    let upd_sql = format!(
        "UPDATE production_batches SET status=$3::production_batch_status, actual_yield_qty=$4, \
         total_actual_material_cost=$5, unit_direct_cogs=$6, waste_spoilage_expense=$7, \
         waste_reason_id=$8, output_lot_id=$9, completed_at=NOW(), updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 RETURNING {BATCH_COLS}"
    );
    let today = Utc::now().date_naive();
    let (replayed, outlet_id, dto): (bool, Option<Uuid>, ProductionBatchDto) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cur: Option<(Uuid, Uuid, Decimal, String, Option<serde_json::Value>)> = sqlx::query_as(
                "SELECT outlet_id, recipe_id, multiplier, status::text, substitution_map_json \
                 FROM production_batches WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(batch_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            let Some((outlet_id, recipe_id, mult, status_str, sub_raw)) = cur else {
                return Err(AppError::NotFound("Batch produksi tidak ditemukan".to_owned()));
            };
            let replay_key = format!("prod_complete:{idem}:%");
            let seen: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM stock_movements \
                 WHERE tenant_id=$1 AND ref_table='production_batches' AND ref_id=$2 AND idempotency_key LIKE $3",
            )
            .bind(ctx.tenant_id).bind(batch_id).bind(&replay_key).fetch_one(&mut *tx).await.map_err(map_db_err)?;
            if seen.0 > 0 {
                let row: BatchRow = sqlx::query_as(&sel_sql).bind(batch_id).bind(ctx.tenant_id).fetch_one(&mut *tx).await.map_err(map_db_err)?;
                return Ok(((true, None, map_batch(row)), tx));
            }
            guard_batch_transition(&status_str, ProductionBatchStatus::Completed)?;
            let sub_map = parse_sub_map(sub_raw);
            let demand = expand_recipe_demand_in_tx(&mut tx, ctx.tenant_id, recipe_id, mult, &sub_map).await?;
            let mut total_cost = Decimal::ZERO;
            for (item_id, (_name, req_qty)) in demand {
                let prefix = format!("prod_complete:{idem}:{item_id}");
                total_cost += deduct_fefo_in_tx(&mut tx, FefoDeductParams {
                    tenant_id: ctx.tenant_id, outlet_id, item_id, required_qty: req_qty,
                    reference_date: today, movement_type: "PRODUCTION_CONSUME",
                    ref_table: "production_batches", ref_id: batch_id,
                    idem_prefix: &prefix, user_id: Some(ctx.user.user_id),
                }).await?;
            }
            let costing = compute_actual_unit_cogs(total_cost, actual_yield)
                .map_err(|e| AppError::validation("actual_yield_qty", e.to_string()))?;
            let (new_status, unit_cogs, waste_exp, out_lot_id) = if let Some(u_cogs) = costing.unit_cogs {
                let out_item: (Uuid, Option<Uuid>) = sqlx::query_as(
                    "SELECT ii.id, ii.default_storage_location_id FROM recipes r \
                     JOIN inventory_items ii ON ii.id = r.output_inventory_item_id \
                     WHERE r.id=$1 AND r.tenant_id=$2",
                )
                .bind(recipe_id).bind(ctx.tenant_id).fetch_one(&mut *tx).await.map_err(map_db_err)?;
                let loc_id = match req.output_storage_location_id.or(out_item.1) {
                    Some(id) => id,
                    None => sqlx::query_as::<_, (Uuid,)>(
                        "SELECT id FROM storage_locations WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at ASC LIMIT 1",
                    ).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?
                    .map(|r| r.0)
                    .ok_or_else(|| AppError::validation("output_storage_location_id", "Lokasi penyimpanan output belum tersedia"))?,
                };
                let lid = Uuid::now_v7();
                let lid_hex = lid.simple().to_string();
                let lot_code = format!("PRD-{}-{}", today.format("%Y%m%d"), lid_hex[lid_hex.len() - 8..].to_ascii_uppercase());
                sqlx::query(
                    "INSERT INTO inventory_lots (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, source_type, source_ref_id, produced_at, expiry_date, qty_initial, qty_remaining, initial_total_value, remaining_value, actual_unit_cost) \
                     VALUES ($1,$2,$3,$4,$5,$6,'PRODUCTION'::inventory_lot_source_type,$7,NOW(),$8,$9,$9,$10,$10,$11)",
                )
                .bind(lid).bind(ctx.tenant_id).bind(outlet_id).bind(loc_id).bind(out_item.0)
                .bind(&lot_code).bind(batch_id).bind(req.output_expiry_date).bind(actual_yield)
                .bind(total_cost).bind(u_cogs).execute(&mut *tx).await.map_err(map_db_err)?;
                sqlx::query(
                    "INSERT INTO stock_movements (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, qty_delta, value_delta, ref_table, ref_id, idempotency_key, created_by_user_id) \
                     VALUES ($1,$2,$3,$4,$5,'PRODUCTION_OUT'::stock_movement_type,$6,$7,'production_batches',$8,$9,$10)",
                )
                .bind(Uuid::now_v7()).bind(ctx.tenant_id).bind(outlet_id).bind(lid).bind(out_item.0)
                .bind(actual_yield).bind(total_cost).bind(batch_id)
                .bind(format!("prod_complete:{idem}:out")).bind(ctx.user.user_id)
                .execute(&mut *tx).await.map_err(map_db_err)?;
                ("COMPLETED", u_cogs, Decimal::ZERO, Some(lid))
            } else {
                // ADR-017 / AC #5: Single-source waste ONLY on production_batches (ZERO lot_write_offs row!)
                ("FAILED_WRITTEN_OFF", Decimal::ZERO, costing.waste_spoilage_expense, None)
            };
            let row: BatchRow = sqlx::query_as(&upd_sql)
                .bind(batch_id).bind(ctx.tenant_id).bind(new_status).bind(actual_yield)
                .bind(total_cost).bind(unit_cogs).bind(waste_exp).bind(req.waste_reason_id).bind(out_lot_id)
                .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            Ok(((false, Some(outlet_id), map_batch(row)), tx))
        },
    ).await?;
    if !replayed {
        invalidate_alerts_cache(&st.redis, ctx.tenant_id, outlet_id).await;
    }
    Ok(Json(ApiEnvelope::ok(
        dto,
        "Penyelesaian batch produksi berhasil",
    )))
}
