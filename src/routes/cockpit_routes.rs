use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::require_roles;
use crate::response::ApiEnvelope;
use crate::services::alerts_service::get_inventory_alerts_cached;
use crate::services::cockpit_service::{compute_owner_cockpit_in_tx, OwnerCockpitDto};
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct OwnerCockpitQuery {
    pub outlet_id: Option<Uuid>,
}

/// `GET /api/v1/finance/owner-cockpit` — Executive multi-outlet summary (`PRD-F-21`, `OWNER` only).
pub async fn get_owner_cockpit(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OwnerCockpitQuery>,
) -> AppResult<Json<ApiEnvelope<OwnerCockpitDto>>> {
    require_roles(&ctx.role, &["OWNER"])?;
    let outlet_id = q.outlet_id;

    let alerts_res =
        get_inventory_alerts_cached(&state, ctx.tenant_id, ctx.user.user_id, outlet_id).await?;
    let alerts = alerts_res.alerts;

    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res =
                compute_owner_cockpit_in_tx(&mut tx, ctx.tenant_id, outlet_id, alerts).await?;
            Ok((res, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        dto,
        "Ringkasan Owner Cockpit berhasil dimuat",
    )))
}
