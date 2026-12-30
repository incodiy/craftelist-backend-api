use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::Json;
use chrono::NaiveDate;
use craftelist_core::{check_entitlement_access, AccessDecision, ModuleTier, ResolvedEntitlement};
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_auth_tx, with_tenant_tx};
use crate::error::AppResult;
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{
    require_roles, role_in, OPERATIONAL_PULSE_ROLES, OWNER_COCKPIT_ROLES, PULSE_OPERATIONS_ROLES,
};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::alerts_service::{get_inventory_alerts_cached, get_inventory_alerts_with_refresh};
use crate::services::cockpit_analytics_service::{
    resolve_cockpit_period, validate_optional_channel,
};
use crate::services::cockpit_drilldown_service::{
    fetch_cockpit_drilldown_in_tx, CockpitDrilldownDto, DrilldownFilter,
};
use crate::services::cockpit_enterprise_service::CockpitEntitlementFlags;
use crate::services::cockpit_service::{
    compute_owner_cockpit_in_tx, CockpitParams, OwnerCockpitDto,
};
use crate::services::entitlement_service::resolve_all_tenant_entitlements;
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
    pub refresh: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CockpitDrilldownQuery {
    pub mode: Option<String>,
    pub outlet_id: Option<Uuid>,
    pub preset: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub channel: Option<String>,
    pub order_type: Option<String>,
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

async fn resolve_cockpit_entitlement_flags(
    state: &AppState,
    tenant_id: Uuid,
    user_id: Uuid,
) -> AppResult<CockpitEntitlementFlags> {
    let all = match resolve_all_tenant_entitlements(state, tenant_id, user_id).await {
        Ok(list) => list,
        Err(crate::error::AppError::NotFound(_)) => {
            return Ok(CockpitEntitlementFlags {
                finance_full_read: false,
                hr_read: false,
            });
        }
        Err(err) => return Err(err),
    };
    let can_read = |code: &str, min: ModuleTier| -> bool {
        let Some(dto) = all.iter().find(|e| e.module_code == code) else {
            return false;
        };
        let resolved = ResolvedEntitlement {
            active_tier: ModuleTier::parse(&dto.active_tier).unwrap_or(ModuleTier::Off),
            archived_tiers: dto
                .archived_tiers
                .iter()
                .filter_map(|s| ModuleTier::parse(s).ok())
                .collect(),
            config: dto.config.clone(),
            override_active: dto.override_active,
        };
        matches!(check_entitlement_access(&resolved, min, false), AccessDecision::Allow)
    };
    Ok(CockpitEntitlementFlags {
        finance_full_read: can_read("finance", ModuleTier::Full),
        hr_read: can_read("hr", ModuleTier::Lite),
    })
}

/// `GET /api/v1/finance/owner-cockpit` — Executive multi-outlet summary (`PRD-F-21`, `OWNER_COCKPIT_ROLES`).
pub async fn get_owner_cockpit(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OwnerCockpitQuery>,
) -> AppResult<Json<ApiEnvelope<OwnerCockpitDto>>> {
    require_roles(&ctx.role, OWNER_COCKPIT_ROLES)?;
    let channel = validate_optional_channel(q.channel.as_deref())?;
    let outlet_id = q.outlet_id;
    let preset = q.preset;
    let date_from = q.date_from;
    let date_to = q.date_to;
    let bypass = q.refresh.unwrap_or(false);

    let flags = resolve_cockpit_entitlement_flags(&state, ctx.tenant_id, ctx.user.user_id).await?;
    let alerts_res =
        get_inventory_alerts_with_refresh(&state, ctx.tenant_id, ctx.user.user_id, outlet_id, bypass).await?;
    let alerts_real_counts = match (
        alerts_res.total_real_count,
        alerts_res.critical_real_count,
        alerts_res.warn_real_count,
    ) {
        (Some(t), Some(c), Some(w)) => Some((t, c, w)),
        _ => None,
    };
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
                    flags,
                    alerts_real_counts,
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

/// `GET /api/v1/finance/owner-cockpit/drilldown` — Cross-filtered paginated rows (`OWNER_COCKPIT_ROLES`).
pub async fn get_owner_cockpit_drilldown(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<CockpitDrilldownQuery>,
) -> AppResult<Json<ApiEnvelope<CockpitDrilldownDto>>> {
    require_roles(&ctx.role, OWNER_COCKPIT_ROLES)?;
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
                    order_type: q.order_type,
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

/// `GET /api/v1/workspace/operational-pulse` — Role-scoped staff dashboard (`OPERATIONAL_PULSE_ROLES`, zero cost/HPP/`PRIBADI` leak).
pub async fn get_operational_pulse(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<OperationalPulseQuery>,
) -> AppResult<Json<ApiEnvelope<OperationalPulseDto>>> {
    require_roles(&ctx.role, OPERATIONAL_PULSE_ROLES)?;
    let outlet_id = q.outlet_id;
    let flags = resolve_cockpit_entitlement_flags(&state, ctx.tenant_id, ctx.user.user_id).await?;
    let alerts = if role_in(&ctx.role, PULSE_OPERATIONS_ROLES) {
        get_inventory_alerts_cached(&state, ctx.tenant_id, ctx.user.user_id, outlet_id)
            .await?
            .alerts
    } else {
        Vec::new()
    };
    let actor_role = ctx.role.clone();

    let (dto, raw_shifts) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = compute_operational_pulse_in_tx(
                &mut tx, ctx.tenant_id, &actor_role, flags, outlet_id, alerts,
            ).await?;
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
