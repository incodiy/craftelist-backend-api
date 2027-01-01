use axum::extract::{Query, State};
use axum::Json;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::production_dto::BatchSubCandidateDto;
use crate::services::production_shortage_service::compute_material_shortages_in_tx;
use crate::services::tenant_rbac_service::{
    can_view_production_costs_in_tx, ensure_production_manage_in_tx,
    resolve_allowed_outlet_ids_in_tx,
};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct MaterialShortageQuery {
    pub outlet_id: Option<Uuid>,
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ShortageContributingOrderDto {
    pub order_id: Uuid,
    pub order_no: String,
    pub order_status: String,
    pub pickup_date: NaiveDate,
    pub demand_qty: String,
    pub source_kind: String,
    pub is_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MaterialShortageItemDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub base_unit_code: String,
    pub image_url: Option<String>,
    pub confirmed_demand_qty: String,
    pub potential_demand_qty: String,
    pub eligible_stock_qty: String,
    pub expired_excluded_qty: String,
    pub has_expired_stock_excluded: bool,
    pub shortage_qty: String,
    pub earliest_pickup_date: Option<NaiveDate>,
    pub status: String,
    pub contributing_orders: Vec<ShortageContributingOrderDto>,
    pub substitution_candidates: Vec<BatchSubCandidateDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MaterialShortageDto {
    pub source_warehouse_id: Option<Uuid>,
    pub source_warehouse_name: String,
    pub is_all_outlets: bool,
    pub outlet_count: i64,
    pub expiry_cutoff_date: NaiveDate,
    pub in_production_order_count: i64,
    pub items: Vec<MaterialShortageItemDto>,
}

/// Projects BOM & `ON_PRODUCTION` modifier shortages for Pre-Orders between `date_from` and `date_to`.
pub async fn get_material_shortages(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MaterialShortageQuery>,
) -> AppResult<Json<ApiEnvelope<MaterialShortageDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;

    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            ensure_production_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
            let allowed = resolve_allowed_outlet_ids_in_tx(
                &mut tx,
                ctx.tenant_id,
                ctx.user.user_id,
                &ctx.role,
                ctx.user.is_superadmin,
                q.outlet_id,
            )
            .await?;
            let cost_visible = can_view_production_costs_in_tx(
                &mut tx,
                ctx.tenant_id,
                &ctx.role,
                ctx.user.is_superadmin,
            )
            .await?;
            let res = compute_material_shortages_in_tx(
                &mut tx,
                ctx.tenant_id,
                &allowed,
                q.outlet_id,
                q.date_from,
                q.date_to,
                cost_visible,
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        dto,
        "Proyeksi kekurangan bahan baku PO",
    )))
}
