//! Product Studio & Supplier Price Intelligence HTTP routes (`PRD-F-04`, `PRD-F-05`).
//! Strictly enforces explicit allowlist RBAC (`ROLE_OWNER` for all pricing/R&D routes).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_readonly_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN_OUTLET, ROLE_KITCHEN_WAREHOUSE, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::page_meta;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::price_intelligence_service::{
    get_item_price_intelligence_in_tx, PriceIntelParams,
};
use crate::services::recipe_hpp_types::parse_opt_dec;
use crate::services::product_plan_bep_service::{
    can_read_finance_full, load_bep_defaults_in_tx, preview_bep, BepDefaultsDto, BepPreviewRequest,
};
use crate::services::product_plan_code_service::{suggest_and_check_code_in_tx, CodeSuggestionDto};
use crate::services::product_plan_promote_service::{
    promote_plan_in_tx, PromotePlanRequest, PromotePlanResponseDto,
};
use crate::services::product_plan_scenario_service::{
    clone_scenario_in_tx, delete_scenario_in_tx, upsert_scenario_in_tx,
};
use crate::services::product_plan_service::{
    create_plan_from_recipe_in_tx, create_plan_in_tx, delete_plan_in_tx, get_plan_detail_in_tx,
    list_plans_in_tx, update_plan_in_tx,
};
use crate::services::product_plan_sim_service::{simulate_plan_in_tx, SimulatePlanRequest};
use crate::services::product_plan_types::{
    CloneScenarioRequest, CreateProductPlanRequest, ProductPlanDetailDto, ProductPlanSummaryDto,
    UpdateProductPlanRequest, UpsertScenarioRequest,
};
use crate::services::substitution_group_service::{
    self, CreateSubstitutionGroupRequest, SubstitutionGroupDto, UpdateSubstitutionGroupRequest,
};
use crate::services::supplier_price_service;
use crate::services::supplier_price_types::{
    CreateSupplierItemPriceRequest, ItemPriceIntelligenceDto, SupplierItemPriceDto,
    UpdateSupplierItemPriceRequest,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct SubGroupQuery { pub page: Option<u32>, pub per_page: Option<u32>, pub search: Option<String> }

#[derive(Debug, Deserialize)]
pub struct SupplierPriceQuery {
    pub page: Option<u32>, pub per_page: Option<u32>,
    pub supplier_id: Option<Uuid>, pub inventory_item_id: Option<Uuid>, pub active_only: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct IntelQuery {
    pub lookback_days: Option<i32>,
    pub substitution_group_id: Option<Uuid>,
    pub disable_substitution: Option<bool>,
    pub batch_qty: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PlanListQuery { pub page: Option<u32>, pub per_page: Option<u32>, pub status: Option<String> }

#[derive(Debug, Deserialize)]
pub struct CodeSuggestionQuery {
    pub name: Option<String>,
    pub code: Option<String>,
    pub exclude_id: Option<Uuid>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/masters/substitution-groups", get(list_sub_groups).post(create_sub_group))
        .route(
            "/api/v1/masters/substitution-groups/{id}",
            get(get_sub_group).patch(update_sub_group).delete(delete_sub_group),
        )
        .route("/api/v1/supplier-item-prices", get(list_supplier_prices).post(create_supplier_price))
        .route(
            "/api/v1/supplier-item-prices/{id}",
            get(get_supplier_price).patch(update_supplier_price).delete(delete_supplier_price),
        )
        .route("/api/v1/inventory-items/{id}/price-intelligence", get(get_price_intelligence))
        .route("/api/v1/product-plans", get(list_plans).post(create_plan))
        .route("/api/v1/product-plans/code-suggestion", get(suggest_plan_code))
        .route("/api/v1/product-plans/bep-defaults", get(get_bep_defaults))
        .route("/api/v1/product-plans/bep-preview", post(post_bep_preview))
        .route("/api/v1/product-plans/simulate", post(simulate_plan))
        .route("/api/v1/product-plans/from-recipe/{recipe_id}", post(create_plan_from_recipe))
        .route("/api/v1/product-plans/{id}", get(get_plan).patch(update_plan).delete(delete_plan))
        .route("/api/v1/product-plans/{id}/scenarios", post(create_scenario))
        .route(
            "/api/v1/product-plans/{id}/scenarios/{sid}",
            patch(update_scenario).delete(delete_scenario),
        )
        .route("/api/v1/product-plans/{id}/scenarios/{sid}/clone", post(clone_scenario))
        .route("/api/v1/product-plans/{id}/promote", post(promote_plan))
}

async fn list_sub_groups(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<SubGroupQuery>) -> AppResult<Json<ApiEnvelope<Vec<SubstitutionGroupDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN_OUTLET, ROLE_KITCHEN_WAREHOUSE])?;
    let (p, pp, _) = normalize_pagination(&MasterPaginationQuery { page: q.page, per_page: q.per_page });
    let (rows, tot) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        let r = substitution_group_service::list_in_tx(&mut tx, ctx.tenant_id, q.search.as_deref(), p, pp).await?;
        Ok((r, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows, page_meta(p, pp, tot), "Daftar grup substitusi")))
}

async fn get_sub_group(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<SubstitutionGroupDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN_OUTLET, ROLE_KITCHEN_WAREHOUSE])?;
    let row = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((substitution_group_service::get_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(row.ok_or_else(|| AppError::NotFound("Grup substitusi tidak ditemukan".to_owned()))?, "Detail grup substitusi")))
}

async fn create_sub_group(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateSubstitutionGroupRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<SubstitutionGroupDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN_OUTLET])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((substitution_group_service::create_in_tx(&mut tx, ctx.tenant_id, req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Grup substitusi dibuat"))))
}

async fn update_sub_group(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateSubstitutionGroupRequest>) -> AppResult<Json<ApiEnvelope<SubstitutionGroupDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN_OUTLET])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((substitution_group_service::update_in_tx(&mut tx, ctx.tenant_id, id, req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto.ok_or_else(|| AppError::NotFound("Grup substitusi tidak ditemukan".to_owned()))?, "Grup substitusi diperbarui")))
}

async fn delete_sub_group(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN_OUTLET])?;
    let ok = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((substitution_group_service::delete_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    }).await?;
    if !ok { return Err(AppError::NotFound("Grup substitusi tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Grup substitusi dihapus")))
}

async fn list_supplier_prices(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<SupplierPriceQuery>) -> AppResult<Json<ApiEnvelope<Vec<SupplierItemPriceDto>>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let (p, pp, _) = normalize_pagination(&MasterPaginationQuery { page: q.page, per_page: q.per_page });
    let active_only = q.active_only.unwrap_or(false);
    let (rows, tot) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((supplier_price_service::list_in_tx(&mut tx, ctx.tenant_id, q.supplier_id, q.inventory_item_id, active_only, p, pp).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows, page_meta(p, pp, tot), "Daftar penawaran harga supplier")))
}

async fn get_supplier_price(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<SupplierItemPriceDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let row = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((supplier_price_service::get_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(row.ok_or_else(|| AppError::NotFound("Penawaran tidak ditemukan".to_owned()))?, "Detail penawaran supplier")))
}

async fn create_supplier_price(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateSupplierItemPriceRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<SupplierItemPriceDto>>)> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((supplier_price_service::create_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Penawaran supplier ditambahkan"))))
}

async fn update_supplier_price(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateSupplierItemPriceRequest>) -> AppResult<Json<ApiEnvelope<SupplierItemPriceDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((supplier_price_service::update_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id, req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto.ok_or_else(|| AppError::NotFound("Penawaran tidak ditemukan".to_owned()))?, "Penawaran supplier diperbarui")))
}

async fn delete_supplier_price(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let ok = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((supplier_price_service::delete_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, id).await?, tx))
    }).await?;
    if !ok { return Err(AppError::NotFound("Penawaran tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Penawaran supplier dihapus")))
}

async fn get_price_intelligence(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Query(q): Query<IntelQuery>) -> AppResult<Json<ApiEnvelope<ItemPriceIntelligenceDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let lb = q.lookback_days.unwrap_or(180);
    let disable_sub = q.disable_substitution.unwrap_or(false);
    if disable_sub && q.substitution_group_id.is_some() {
        return Err(AppError::validation(
            "disable_substitution",
            "Tidak dapat mengunci 'Tanpa Substitusi' sekaligus memilih grup substitusi",
        ));
    }
    let batch_qty = parse_opt_dec("batch_qty", q.batch_qty.as_deref())?;
    let params = PriceIntelParams {
        lookback_days: lb,
        substitution_group_id: q.substitution_group_id,
        disable_substitution: disable_sub,
        batch_qty,
    };
    let dto = with_tenant_readonly_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, 5000, move |mut tx| async move {
        Ok((get_item_price_intelligence_in_tx(&mut tx, ctx.tenant_id, id, params).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Intelijen harga 3-lapis")))
}

async fn list_plans(State(st): State<AppState>, ctx: TenantContext, Query(q): Query<PlanListQuery>) -> AppResult<Json<ApiEnvelope<Vec<ProductPlanSummaryDto>>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let (p, pp, _) = normalize_pagination(&MasterPaginationQuery { page: q.page, per_page: q.per_page });
    let (rows, tot) = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((list_plans_in_tx(&mut tx, ctx.tenant_id, q.status.as_deref(), p, pp).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok_paginated(rows, page_meta(p, pp, tot), "Daftar rencana produk R&D")))
}

async fn get_plan(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<ProductPlanDetailDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((get_plan_detail_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto.ok_or_else(|| AppError::NotFound("Rencana produk tidak ditemukan".to_owned()))?, "Detail rencana produk")))
}

async fn create_plan(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<CreateProductPlanRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductPlanDetailDto>>)> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_plan_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Rencana produk dibuat"))))
}

async fn update_plan(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>, Json(req): Json<UpdateProductPlanRequest>) -> AppResult<Json<ApiEnvelope<ProductPlanDetailDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((update_plan_in_tx(&mut tx, ctx.tenant_id, id, req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto.ok_or_else(|| AppError::NotFound("Rencana produk tidak ditemukan".to_owned()))?, "Rencana produk diperbarui")))
}

async fn delete_plan(State(st): State<AppState>, ctx: TenantContext, Path(id): Path<Uuid>) -> AppResult<Json<ApiEnvelope<()>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let ok = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((delete_plan_in_tx(&mut tx, ctx.tenant_id, id).await?, tx))
    }).await?;
    if !ok { return Err(AppError::NotFound("Rencana produk tidak ditemukan".to_owned())); }
    Ok(Json(ApiEnvelope::ok((), "Rencana produk dihapus")))
}

async fn create_plan_from_recipe(State(st): State<AppState>, ctx: TenantContext, Path(recipe_id): Path<Uuid>) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductPlanDetailDto>>)> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((create_plan_from_recipe_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, recipe_id).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Rencana produk dikloning dari resep"))))
}

async fn suggest_plan_code(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CodeSuggestionQuery>,
) -> AppResult<Json<ApiEnvelope<CodeSuggestionDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_readonly_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, 3000, move |mut tx| async move {
        Ok((suggest_and_check_code_in_tx(&mut tx, ctx.tenant_id, q.name.as_deref(), q.code.as_deref(), q.exclude_id).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Rekomendasi & validasi keunikan kode produk")))
}

async fn get_bep_defaults(
    State(st): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<BepDefaultsDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let has_fin_full = can_read_finance_full(&st, ctx.tenant_id, ctx.user.user_id).await?;
    let dto = with_tenant_readonly_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, 5000, move |mut tx| async move {
        Ok((load_bep_defaults_in_tx(&mut tx, ctx.tenant_id, has_fin_full).await?, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Sumber default BEP Product Studio")))
}

async fn post_bep_preview(
    _ctx: TenantContext,
    Json(req): Json<BepPreviewRequest>,
) -> AppResult<Json<ApiEnvelope<craftelist_core::BepProjectionOutput>>> {
    _ctx.require_roles(&[ROLE_OWNER])?;
    let out = preview_bep(&req)?;
    Ok(Json(ApiEnvelope::ok(out, "Proyeksi BEP 3-lapis")))
}

async fn simulate_plan(State(st): State<AppState>, ctx: TenantContext, Json(req): Json<SimulatePlanRequest>) -> AppResult<Json<ApiEnvelope<craftelist_core::PlanSimulationOutput>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let out = with_tenant_readonly_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, 5000, move |mut tx| async move {
        Ok((simulate_plan_in_tx(&mut tx, ctx.tenant_id, req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(out, "Simulasi kelayakan produk")))
}

async fn create_scenario(State(st): State<AppState>, ctx: TenantContext, Path(plan_id): Path<Uuid>, Json(req): Json<UpsertScenarioRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductPlanDetailDto>>)> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((upsert_scenario_in_tx(&mut tx, ctx.tenant_id, plan_id, None, req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Skenario dibuat"))))
}

async fn update_scenario(State(st): State<AppState>, ctx: TenantContext, Path((plan_id, sid)): Path<(Uuid, Uuid)>, Json(req): Json<UpsertScenarioRequest>) -> AppResult<Json<ApiEnvelope<ProductPlanDetailDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((upsert_scenario_in_tx(&mut tx, ctx.tenant_id, plan_id, Some(sid), req).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Skenario diperbarui")))
}

async fn delete_scenario(State(st): State<AppState>, ctx: TenantContext, Path((plan_id, sid)): Path<(Uuid, Uuid)>) -> AppResult<Json<ApiEnvelope<ProductPlanDetailDto>>> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((delete_scenario_in_tx(&mut tx, ctx.tenant_id, plan_id, sid).await?, tx))
    }).await?;
    Ok(Json(ApiEnvelope::ok(dto, "Skenario dihapus")))
}

async fn clone_scenario(State(st): State<AppState>, ctx: TenantContext, Path((plan_id, sid)): Path<(Uuid, Uuid)>, Json(req): Json<CloneScenarioRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductPlanDetailDto>>)> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((clone_scenario_in_tx(&mut tx, ctx.tenant_id, plan_id, sid, &req.new_name).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Skenario dikloning"))))
}

async fn promote_plan(State(st): State<AppState>, ctx: TenantContext, Path(plan_id): Path<Uuid>, Json(req): Json<PromotePlanRequest>) -> AppResult<(StatusCode, Json<ApiEnvelope<PromotePlanResponseDto>>)> {
    ctx.require_roles(&[ROLE_OWNER])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        Ok((promote_plan_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, plan_id, req).await?, tx))
    }).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Rencana produk berhasil diluncurkan"))))
}
