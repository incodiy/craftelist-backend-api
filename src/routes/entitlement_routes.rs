use axum::extract::{Path, State};
use axum::routing::{get, put};
use axum::{Json, Router};
use craftelist_core::{validate_allowed_tier, validate_module_config, ModuleTier};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::db::rls_tx::with_superadmin_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::{AuthUser, TenantContext};
use crate::response::ApiEnvelope;
use crate::services::billing_service::require_superadmin;
use crate::services::entitlement_service::{
    bump_plan_version, compute_tenant_entitlements_in_tx, get_superadmin_tenant_entitlements,
    insert_entitlement_audit, invalidate_tenant_entitlement_cache, load_dependency_flags_in_tx,
    load_feature_modules_in_tx, load_plan_entitlements_in_tx, map_entitlement_db_err,
    parse_allowed_tiers, resolve_all_tenant_entitlements, validate_entitlement_change,
    FeatureModuleDto, PlanEntitlementDto, ResolvedTenantEntitlementDto,
    TenantEntitlementsOverviewDto, UpdatePlanEntitlementsRequest, UpsertTenantOverrideRequest,
};
use crate::AppState;

fn ensure_superadmin(user: &AuthUser) -> AppResult<()> {
    let role = if user.is_superadmin {
        Some("SUPERADMIN")
    } else {
        None
    };
    require_superadmin(role)
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/tenant/entitlements", get(get_tenant_entitlements))
        .route(
            "/api/v1/platform/feature-modules",
            get(list_feature_modules),
        )
        .route(
            "/api/v1/platform/plans/{plan_id}/entitlements",
            get(get_plan_entitlements).put(update_plan_entitlements),
        )
        .route(
            "/api/v1/platform/tenants/{tenant_id}/entitlements",
            get(get_tenant_entitlements_admin),
        )
        .route(
            "/api/v1/platform/tenants/{tenant_id}/entitlements/{module_code}",
            put(upsert_tenant_entitlement_override).delete(delete_tenant_entitlement_override),
        )
}

/// `GET /api/v1/tenant/entitlements`
/// Returns resolved entitlements (`active_tier`, `archived_tiers`, merged `config`) for the active tenant.
pub async fn get_tenant_entitlements(
    State(state): State<AppState>,
    ctx: TenantContext,
) -> AppResult<Json<ApiEnvelope<Vec<ResolvedTenantEntitlementDto>>>> {
    let data = resolve_all_tenant_entitlements(&state, ctx.tenant_id, ctx.user.user_id).await?;
    Ok(Json(ApiEnvelope::ok(
        data,
        "Entitlement modul tenant berhasil dimuat",
    )))
}

/// `GET /api/v1/platform/feature-modules` (SUPERADMIN)
pub async fn list_feature_modules(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<ApiEnvelope<Vec<FeatureModuleDto>>>> {
    ensure_superadmin(&user)?;
    let data = with_superadmin_tx(&state.pg, user.user_id, move |mut tx| async move {
        let rows = load_feature_modules_in_tx(&mut tx).await?;
        Ok((rows, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(
        data,
        "Katalog modul fitur berhasil dimuat",
    )))
}

/// `GET /api/v1/platform/plans/{plan_id}/entitlements` (SUPERADMIN)
pub async fn get_plan_entitlements(
    State(state): State<AppState>,
    user: AuthUser,
    Path(plan_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<Vec<PlanEntitlementDto>>>> {
    ensure_superadmin(&user)?;
    let data = with_superadmin_tx(&state.pg, user.user_id, move |mut tx| async move {
        let rows = load_plan_entitlements_in_tx(&mut tx, plan_id).await?;
        Ok((rows, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(
        data,
        "Matriks entitlement paket berhasil dimuat",
    )))
}

/// `PUT /api/v1/platform/plans/{plan_id}/entitlements` (SUPERADMIN)
pub async fn update_plan_entitlements(
    State(state): State<AppState>,
    user: AuthUser,
    Path(plan_id): Path<Uuid>,
    Json(req): Json<UpdatePlanEntitlementsRequest>,
) -> AppResult<Json<ApiEnvelope<Vec<PlanEntitlementDto>>>> {
    ensure_superadmin(&user)?;
    if req.items.is_empty() {
        return Err(AppError::validation(
            "items",
            "Minimal satu modul wajib dikirim untuk diperbarui",
        ));
    }
    let admin_id = user.user_id;
    let items = req.items;
    let updated = with_superadmin_tx(&state.pg, admin_id, move |mut tx| async move {
        let exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM subscription_plans WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(plan_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_entitlement_db_err)?;
        if exists.is_none() {
            return Err(AppError::NotFound(
                "Paket langganan tidak ditemukan".to_owned(),
            ));
        }

        for item in &items {
            let code = item.module_code.trim();
            let mod_row: Option<(Value,)> = sqlx::query_as(
                "SELECT allowed_tiers FROM feature_modules WHERE code = $1 AND is_active = TRUE",
            )
            .bind(code)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_entitlement_db_err)?;
            let (allowed_json,) = mod_row.ok_or_else(|| {
                AppError::NotFound(format!("Modul fitur '{code}' tidak ditemukan"))
            })?;

            let tier = ModuleTier::parse(&item.tier)
                .map_err(|e| AppError::validation("tier", e.to_string()))?;
            let allowed = parse_allowed_tiers(&allowed_json);
            validate_allowed_tier(tier, &allowed)
                .map_err(|e| AppError::validation("tier", e.to_string()))?;

            let cfg = item.config_json.clone().unwrap_or_else(|| json!({}));
            validate_module_config(code, &cfg)
                .map_err(|e| AppError::validation("config_json", e.to_string()))?;

            sqlx::query(
                "INSERT INTO plan_entitlements (id, plan_id, module_code, tier, config_json) \
                 VALUES ($1, $2, $3, $4::module_tier, $5) \
                 ON CONFLICT (plan_id, module_code) DO UPDATE SET \
                   tier = EXCLUDED.tier, \
                   config_json = EXCLUDED.config_json, \
                   updated_at = NOW()",
            )
            .bind(Uuid::now_v7())
            .bind(plan_id)
            .bind(code)
            .bind(tier.as_str())
            .bind(&cfg)
            .execute(&mut *tx)
            .await
            .map_err(map_entitlement_db_err)?;

            if code == "white_label" {
                sqlx::query(
                    "UPDATE subscription_plans SET white_label_enabled = $2, updated_at = NOW() \
                     WHERE id = $1",
                )
                .bind(plan_id)
                .bind(tier == ModuleTier::Full)
                .execute(&mut *tx)
                .await
                .map_err(map_entitlement_db_err)?;
            }
        }

        insert_entitlement_audit(
            &mut tx,
            None,
            admin_id,
            "PLAN_ENTITLEMENTS_UPDATE",
            "plan_entitlements",
            plan_id,
            json!({ "module_count": items.len() }),
        )
        .await?;

        let rows = load_plan_entitlements_in_tx(&mut tx, plan_id).await?;
        Ok((rows, tx))
    })
    .await?;

    bump_plan_version(&state.redis, plan_id).await;
    Ok(Json(ApiEnvelope::ok(
        updated,
        "Matriks entitlement paket diperbarui",
    )))
}

/// `GET /api/v1/platform/tenants/{tenant_id}/entitlements` (SUPERADMIN)
pub async fn get_tenant_entitlements_admin(
    State(state): State<AppState>,
    user: AuthUser,
    Path(tenant_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<TenantEntitlementsOverviewDto>>> {
    ensure_superadmin(&user)?;
    let data = get_superadmin_tenant_entitlements(&state, user.user_id, tenant_id).await?;
    Ok(Json(ApiEnvelope::ok(
        data,
        "Status entitlement tenant berhasil dimuat",
    )))
}

/// `PUT /api/v1/platform/tenants/{tenant_id}/entitlements/{module_code}` (SUPERADMIN)
pub async fn upsert_tenant_entitlement_override(
    State(state): State<AppState>,
    user: AuthUser,
    Path((tenant_id, module_code)): Path<(Uuid, String)>,
    Json(req): Json<UpsertTenantOverrideRequest>,
) -> AppResult<Json<ApiEnvelope<TenantEntitlementsOverviewDto>>> {
    ensure_superadmin(&user)?;
    let trimmed_reason = req.reason.trim().to_owned();
    if trimmed_reason.chars().count() < 5 {
        return Err(AppError::validation(
            "reason",
            "Alasan override wajib minimal 5 karakter",
        ));
    }
    let code = module_code.trim().to_owned();
    let admin_id = user.user_id;

    let plan_id = with_superadmin_tx(&state.pg, admin_id, move |mut tx| async move {
        let mod_row: Option<(Value,)> = sqlx::query_as(
            "SELECT allowed_tiers FROM feature_modules WHERE code = $1 AND is_active = TRUE",
        )
        .bind(&code)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_entitlement_db_err)?;
        let (allowed_json,) = mod_row
            .ok_or_else(|| AppError::NotFound(format!("Modul fitur '{code}' tidak ditemukan")))?;

        let (plan, current_list, _) =
            compute_tenant_entitlements_in_tx(&mut tx, tenant_id).await?;
        let flags = load_dependency_flags_in_tx(&mut tx, tenant_id).await?;
        let eff_finance = current_list
            .iter()
            .find(|e| e.module_code == "finance")
            .and_then(|e| ModuleTier::parse(&e.active_tier).ok())
            .unwrap_or(ModuleTier::Off);

        let (target_tier, eval) = validate_entitlement_change(
            &code,
            &allowed_json,
            &req.tier,
            req.config_json.as_ref(),
            &flags,
            eff_finance,
        )?;
        if let Some(block_msg) = eval.blocks.first() {
            return Err(AppError::conflict_code(
                "DEPENDENCY_BLOCKED",
                block_msg.clone(),
            ));
        }

        sqlx::query(
            "INSERT INTO tenant_entitlement_overrides \
             (id, tenant_id, module_code, tier, config_json, reason, override_by_user_id, expires_at) \
             VALUES ($1, $2, $3, $4::module_tier, $5, $6, $7, $8) \
             ON CONFLICT (tenant_id, module_code) DO UPDATE SET \
               tier = EXCLUDED.tier, \
               config_json = EXCLUDED.config_json, \
               reason = EXCLUDED.reason, \
               override_by_user_id = EXCLUDED.override_by_user_id, \
               expires_at = EXCLUDED.expires_at, \
               updated_at = NOW()",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(&code)
        .bind(target_tier.as_str())
        .bind(&req.config_json)
        .bind(&trimmed_reason)
        .bind(admin_id)
        .bind(req.expires_at)
        .execute(&mut *tx)
        .await
        .map_err(map_entitlement_db_err)?;

        insert_entitlement_audit(
            &mut tx,
            Some(tenant_id),
            admin_id,
            "TENANT_ENTITLEMENT_OVERRIDE",
            "tenant_entitlement_overrides",
            tenant_id,
            json!({
                "module_code": code,
                "tier": target_tier.as_str(),
                "reason": trimmed_reason,
                "expires_at": req.expires_at,
                "warnings": eval.warnings,
            }),
        )
        .await?;

        Ok((plan.0, tx))
    })
    .await?;

    invalidate_tenant_entitlement_cache(&state.redis, tenant_id, Some(plan_id)).await;
    let overview = get_superadmin_tenant_entitlements(&state, admin_id, tenant_id).await?;
    Ok(Json(ApiEnvelope::ok(
        overview,
        "Override entitlement tenant berhasil disimpan",
    )))
}

/// `DELETE /api/v1/platform/tenants/{tenant_id}/entitlements/{module_code}` (SUPERADMIN)
pub async fn delete_tenant_entitlement_override(
    State(state): State<AppState>,
    user: AuthUser,
    Path((tenant_id, module_code)): Path<(Uuid, String)>,
) -> AppResult<Json<ApiEnvelope<TenantEntitlementsOverviewDto>>> {
    ensure_superadmin(&user)?;
    let code = module_code.trim().to_owned();
    let admin_id = user.user_id;

    let plan_id = with_superadmin_tx(&state.pg, admin_id, move |mut tx| async move {
        let (plan, current_list, _) = compute_tenant_entitlements_in_tx(&mut tx, tenant_id).await?;
        let flags = load_dependency_flags_in_tx(&mut tx, tenant_id).await?;
        let fallback_tier = current_list
            .iter()
            .find(|e| e.module_code == code)
            .map(|e| e.plan_tier.clone())
            .ok_or_else(|| AppError::NotFound(format!("Modul fitur '{code}' tidak ditemukan")))?;
        let eff_finance = current_list
            .iter()
            .find(|e| e.module_code == "finance")
            .and_then(|e| ModuleTier::parse(&e.active_tier).ok())
            .unwrap_or(ModuleTier::Off);

        if code == "finance" && fallback_tier == "OFF" {
            let eval = craftelist_core::evaluate_dependency_guards(
                "finance",
                ModuleTier::Off,
                flags.active_tempo_po_count,
                flags.has_supplier_payment_history,
                eff_finance,
            );
            if let Some(block_msg) = eval.blocks.first() {
                return Err(AppError::conflict_code(
                    "DEPENDENCY_BLOCKED",
                    block_msg.clone(),
                ));
            }
        }

        sqlx::query(
            "DELETE FROM tenant_entitlement_overrides WHERE tenant_id = $1 AND module_code = $2",
        )
        .bind(tenant_id)
        .bind(&code)
        .execute(&mut *tx)
        .await
        .map_err(map_entitlement_db_err)?;

        insert_entitlement_audit(
            &mut tx,
            Some(tenant_id),
            admin_id,
            "TENANT_ENTITLEMENT_OVERRIDE_DELETE",
            "tenant_entitlement_overrides",
            tenant_id,
            json!({ "module_code": code, "reverted_to_plan_tier": fallback_tier }),
        )
        .await?;

        Ok((plan.0, tx))
    })
    .await?;

    invalidate_tenant_entitlement_cache(&state.redis, tenant_id, Some(plan_id)).await;
    let overview = get_superadmin_tenant_entitlements(&state, admin_id, tenant_id).await?;
    Ok(Json(ApiEnvelope::ok(
        overview,
        "Override entitlement dicabut dan kembali mengikuti paket",
    )))
}
