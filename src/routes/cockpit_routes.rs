use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::Json;
use chrono::NaiveDate;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_auth_tx, with_tenant_tx};
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::require_roles;
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::alerts_service::get_inventory_alerts_cached;
use crate::services::cockpit_analytics_service::{
    resolve_cockpit_period, validate_optional_channel,
};
use crate::services::cockpit_drilldown_service::{
    fetch_cockpit_drilldown_in_tx, CockpitDrilldownDto, DrilldownFilter,
};
use crate::services::cockpit_service::{
    compute_owner_cockpit_in_tx, CockpitParams, OwnerCockpitDto,
};
use crate::services::operational_pulse_service::{
    attach_shift_cashier_names, compute_operational_pulse_in_tx, OperationalPulseDto,
};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct OwnerCockpitQuery {
    pub outlet_id: Option<Uuid>,
    pub preset: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub channel: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CockpitDrilldownQuery {
    pub mode: Option<String>,
    pub outlet_id: Option<Uuid>,
    pub preset: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub channel: Option<String>,
    pub payment_method_id: Option<Uuid>,
    pub order_status: Option<String>,
    pub entry_kind: Option<String>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct OperationalPulseQuery {
    pub outlet_id: Option<Uuid>,
}

/// `GET /api/v1/finance/owner-cockpit` — Executive multi-outlet summary (`PRD-F-21`, `OWNER` only).
pub async fn get_owner_cockpit(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OwnerCockpitQuery>,
) -> AppResult<Json<ApiEnvelope<OwnerCockpitDto>>> {
    require_roles(&ctx.role, &["OWNER"])?;
    let channel = validate_optional_channel(q.channel.as_deref())?;
    let outlet_id = q.outlet_id;
    let preset = q.preset;
    let date_from = q.date_from;
    let date_to = q.date_to;

    let alerts_res =
        get_inventory_alerts_cached(&state, ctx.tenant_id, ctx.user.user_id, outlet_id).await?;
    let alerts = alerts_res.alerts;

    let dto = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = compute_owner_cockpit_in_tx(
                &mut tx,
                ctx.tenant_id,
                CockpitParams {
                    outlet_id,
                    preset: preset.as_deref(),
                    date_from,
                    date_to,
                    channel: channel.as_deref(),
                },
                alerts,
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(
        dto,
        "Ringkasan Owner Cockpit berhasil dimuat",
    )))
}

/// `GET /api/v1/finance/owner-cockpit/drilldown` — Cross-filtered paginated rows (`OWNER` only).
pub async fn get_owner_cockpit_drilldown(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CockpitDrilldownQuery>,
) -> AppResult<Json<ApiEnvelope<CockpitDrilldownDto>>> {
    require_roles(&ctx.role, &["OWNER"])?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(10).clamp(1, 100);
    let mode = q.mode.unwrap_or_else(|| "orders".to_owned());

    let (dto, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let (today, _) = tenant_local_now_in_tx(&mut tx, ctx.tenant_id).await?;
            let period = resolve_cockpit_period(
                today,
                q.preset.as_deref(),
                q.date_from,
                q.date_to,
            )?;
            let res = fetch_cockpit_drilldown_in_tx(
                &mut tx,
                ctx.tenant_id,
                today,
                DrilldownFilter {
                    mode,
                    outlet_id: q.outlet_id,
                    date_from: period.date_from,
                    date_to: period.date_to,
                    channel: q.channel,
                    payment_method_id: q.payment_method_id,
                    order_status: q.order_status,
                    entry_kind: q.entry_kind,
                    page,
                    per_page,
                },
            )
            .await?;
            Ok((res, tx))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok_paginated(
        dto,
        PaginationMeta {
            current_page: page as u64,
            per_page: per_page as u64,
            total: total.max(0) as u64,
        },
        "Rincian data Cockpit berhasil dimuat",
    )))
}

/// `GET /api/v1/workspace/operational-pulse` — Staff-safe dashboard (`ADR-016`, zero cost/HPP/`PRIBADI` leak).
pub async fn get_operational_pulse(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OperationalPulseQuery>,
) -> AppResult<Json<ApiEnvelope<OperationalPulseDto>>> {
    require_roles(
        &ctx.role,
        &["OWNER", "ADMIN_OUTLET", "CASHIER", "KITCHEN_WAREHOUSE"],
    )?;
    let outlet_id = q.outlet_id;
    let alerts_res =
        get_inventory_alerts_cached(&state, ctx.tenant_id, ctx.user.user_id, outlet_id).await?;
    let alerts = alerts_res.alerts;

    let (dto, raw_shifts) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res =
                compute_operational_pulse_in_tx(&mut tx, ctx.tenant_id, outlet_id, alerts).await?;
            Ok((res, tx))
        },
    )
    .await?;

    let cashier_ids: Vec<Uuid> = raw_shifts.iter().map(|s| s.cashier_user_id).collect();
    let names: HashMap<Uuid, String> = if cashier_ids.is_empty() {
        HashMap::new()
    } else {
        with_auth_tx(&state.pg, move |mut tx| async move {
            let rows: Vec<(Uuid, String)> =
                sqlx::query_as("SELECT id, full_name FROM users WHERE id = ANY($1)")
                    .bind(&cashier_ids)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(crate::services::recipe_hpp_types::map_db_err)?;
            Ok((rows.into_iter().collect(), tx))
        })
        .await?
    };
    let final_dto = attach_shift_cashier_names(dto, raw_shifts, &names);

    Ok(Json(ApiEnvelope::ok(
        final_dto,
        "Ringkasan operasional berhasil dimuat",
    )))
}
