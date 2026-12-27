use std::collections::HashMap;

use chrono::{DateTime, Utc};
use craftelist_core::{
    check_entitlement_access, compute_cache_ttl_seconds, resolve_entitlement, AccessDecision,
    ModuleTier,
};
use redis::AsyncCommands;
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::db::rls_tx::{with_superadmin_tx, with_tenant_tx};
use crate::error::{AppError, AppResult};
pub use crate::services::entitlement_types::*;
use crate::AppState;

const ENTITLEMENT_CACHE_TTL_SECONDS: u64 = 60;

type ModuleMetaRow = (Uuid, String, String, String, Value, bool, i32);
type PlanEntRow = (String, String, String, Value, String, Value);
type TenantSubPlanRow = (Uuid, String, String);
type OverrideRow = (String, String, Option<Value>, String, Option<DateTime<Utc>>);
type UsageRow = (String, String);

pub async fn get_plan_version(redis: &redis::aio::ConnectionManager, plan_id: Uuid) -> u64 {
    let mut conn = redis.clone();
    let key = format!("plan_ver:{plan_id}");
    match conn.get::<_, Option<u64>>(&key).await {
        Ok(Some(v)) => v,
        Ok(None) => 0,
        Err(err) => {
            tracing::warn!(error = %err, %plan_id, "redis get plan_ver failed; defaulting to 0");
            0
        }
    }
}

pub async fn bump_plan_version(redis: &redis::aio::ConnectionManager, plan_id: Uuid) {
    let mut conn = redis.clone();
    let key = format!("plan_ver:{plan_id}");
    if let Err(err) = conn.incr::<_, _, u64>(&key, 1).await {
        tracing::warn!(error = %err, %plan_id, "redis incr plan_ver failed");
    }
}

pub async fn invalidate_tenant_entitlement_cache(
    redis: &redis::aio::ConnectionManager,
    tenant_id: Uuid,
    plan_id: Option<Uuid>,
) {
    let mut conn = redis.clone();
    if let Some(pid) = plan_id {
        let ver = get_plan_version(redis, pid).await;
        let _ = conn
            .del::<_, ()>(format!("entitlement:{tenant_id}:v{ver}"))
            .await;
    }
    let _ = conn
        .del::<_, ()>(format!("entitlement:{tenant_id}:v0"))
        .await;
    let pointer_key = format!("entitlement_plan:{tenant_id}");
    if let Ok(Some(pid_str)) = conn.get::<_, Option<String>>(&pointer_key).await {
        if let Ok(pid) = Uuid::parse_str(&pid_str) {
            let ver = get_plan_version(redis, pid).await;
            let _ = conn
                .del::<_, ()>(format!("entitlement:{tenant_id}:v{ver}"))
                .await;
        }
    }
    let _ = conn.del::<_, ()>(&pointer_key).await;
}

pub async fn insert_entitlement_audit(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Option<Uuid>,
    actor_user_id: Uuid,
    action: &str,
    entity_table: &str,
    entity_id: Uuid,
    metadata: Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO security_audit_logs \
         (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1, $2, $3, $4, $5, $6, 'ALLOW'::audit_result, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(action)
    .bind(entity_table)
    .bind(entity_id)
    .bind(metadata)
    .execute(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;
    Ok(())
}

pub async fn load_feature_modules_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> AppResult<Vec<FeatureModuleDto>> {
    let rows: Vec<ModuleMetaRow> = sqlx::query_as(
        "SELECT id, code, name, description, allowed_tiers, is_active, sort_order \
         FROM feature_modules WHERE is_active = TRUE ORDER BY sort_order ASC, code ASC",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| FeatureModuleDto {
            id: r.0,
            code: r.1,
            name: r.2,
            description: r.3,
            allowed_tiers: allowed_tiers_strings(&r.4),
            is_active: r.5,
            sort_order: r.6,
        })
        .collect())
}

pub async fn load_plan_entitlements_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    plan_id: Uuid,
) -> AppResult<Vec<PlanEntitlementDto>> {
    let exists: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM subscription_plans WHERE id = $1 AND deleted_at IS NULL")
            .bind(plan_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(map_entitlement_db_err)?;
    if exists.is_none() {
        return Err(AppError::NotFound(
            "Paket langganan tidak ditemukan".to_owned(),
        ));
    }
    let rows: Vec<PlanEntRow> = sqlx::query_as(
        "SELECT fm.code, fm.name, fm.description, fm.allowed_tiers, \
                COALESCE(pe.tier::text, 'OFF'), COALESCE(pe.config_json, '{}'::jsonb) \
         FROM feature_modules fm \
         LEFT JOIN plan_entitlements pe ON pe.module_code = fm.code AND pe.plan_id = $1 \
         WHERE fm.is_active = TRUE \
         ORDER BY fm.sort_order ASC, fm.code ASC",
    )
    .bind(plan_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;
    Ok(rows
        .into_iter()
        .map(|r| PlanEntitlementDto {
            module_code: r.0,
            module_name: r.1,
            description: r.2,
            allowed_tiers: allowed_tiers_strings(&r.3),
            tier: r.4,
            config_json: r.5,
        })
        .collect())
}

pub async fn seed_default_entitlements_for_plan_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    plan_id: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO plan_entitlements (id, plan_id, module_code, tier, config_json) \
         SELECT gen_random_uuid(), $1, fm.code, \
           CASE \
             WHEN fm.code = 'finance' THEN 'LITE'::module_tier \
             WHEN fm.code = 'reporting' THEN 'LITE'::module_tier \
             ELSE 'OFF'::module_tier \
           END, \
           CASE \
             WHEN fm.code = 'reporting' THEN '{\"max_range_days\":90,\"allow_multi_outlet_compare\":false,\"allow_pdf_async\":false,\"allow_schedules\":false,\"allow_enterprise_reports\":false}'::jsonb \
             WHEN fm.code = 'multi_level_bom' THEN '{\"max_nesting_depth\":1}'::jsonb \
             ELSE '{}'::jsonb \
           END \
         FROM feature_modules fm WHERE fm.is_active = TRUE \
         ON CONFLICT (plan_id, module_code) DO NOTHING",
    )
    .bind(plan_id)
    .execute(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;
    Ok(())
}

pub async fn compute_tenant_entitlements_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<(
    TenantSubPlanRow,
    Vec<ResolvedTenantEntitlementDto>,
    Option<i64>,
)> {
    let sub: Option<TenantSubPlanRow> = sqlx::query_as(
        "SELECT sp.id, sp.code, sp.name \
         FROM tenant_subscriptions ts \
         JOIN subscription_plans sp ON sp.id = ts.plan_id \
         WHERE ts.tenant_id = $1 AND ts.deleted_at IS NULL \
         ORDER BY ts.created_at DESC LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;
    let plan =
        sub.ok_or_else(|| AppError::NotFound("Langganan tenant tidak ditemukan".to_owned()))?;

    let plan_rows: Vec<PlanEntRow> = sqlx::query_as(
        "SELECT fm.code, fm.name, fm.description, fm.allowed_tiers, \
                COALESCE(pe.tier::text, 'OFF'), COALESCE(pe.config_json, '{}'::jsonb) \
         FROM feature_modules fm \
         LEFT JOIN plan_entitlements pe ON pe.module_code = fm.code AND pe.plan_id = $1 \
         WHERE fm.is_active = TRUE \
         ORDER BY fm.sort_order ASC, fm.code ASC",
    )
    .bind(plan.0)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;

    let ov_rows: Vec<OverrideRow> = sqlx::query_as(
        "SELECT module_code, tier::text, config_json, reason, expires_at \
         FROM tenant_entitlement_overrides WHERE tenant_id = $1",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;

    let usage_rows: Vec<UsageRow> = sqlx::query_as(
        "SELECT module_code, tier_level::text FROM tenant_module_usage \
         WHERE tenant_id = $1 AND has_historical_data = TRUE",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;

    let ov_map: HashMap<String, OverrideRow> =
        ov_rows.into_iter().map(|r| (r.0.clone(), r)).collect();
    let mut usage_map: HashMap<String, Vec<ModuleTier>> = HashMap::new();
    for (mcode, tstr) in usage_rows {
        if let Ok(t) = ModuleTier::parse(&tstr) {
            usage_map.entry(mcode).or_default().push(t);
        }
    }

    let now = Utc::now();
    let mut earliest_expiry_secs: Option<i64> = None;
    let mut out = Vec::with_capacity(plan_rows.len());

    for (code, name, desc, allowed_val, p_tier_str, p_cfg) in plan_rows {
        let p_tier = ModuleTier::parse(&p_tier_str).unwrap_or(ModuleTier::Off);
        let history = usage_map.get(&code).map(Vec::as_slice).unwrap_or(&[]);
        let (ov_tier, ov_cfg, ov_active, ov_reason, ov_exp) = match ov_map.get(&code) {
            Some((_, tstr, cfg_opt, reason, exp_opt)) => {
                let is_active = match exp_opt {
                    None => true,
                    Some(exp) if *exp > now => {
                        let secs = (*exp - now).num_seconds();
                        earliest_expiry_secs =
                            Some(earliest_expiry_secs.map_or(secs, |cur| cur.min(secs)));
                        true
                    }
                    Some(_) => false,
                };
                (
                    ModuleTier::parse(tstr).ok(),
                    cfg_opt.as_ref(),
                    is_active,
                    is_active.then(|| reason.clone()),
                    if is_active { *exp_opt } else { None },
                )
            }
            None => (None, None, false, None, None),
        };
        let resolved = resolve_entitlement(p_tier, &p_cfg, ov_tier, ov_cfg, ov_active, history);
        out.push(ResolvedTenantEntitlementDto {
            module_code: code,
            module_name: name,
            description: desc,
            allowed_tiers: allowed_tiers_strings(&allowed_val),
            plan_tier: p_tier.as_str().to_owned(),
            active_tier: resolved.active_tier.as_str().to_owned(),
            archived_tiers: resolved
                .archived_tiers
                .into_iter()
                .map(|t| t.as_str().to_owned())
                .collect(),
            config: resolved.config,
            override_active: resolved.override_active,
            override_reason: ov_reason,
            override_expires_at: ov_exp,
        });
    }
    Ok((plan, out, earliest_expiry_secs))
}

/// Resolves all entitlements for a tenant with versioned Redis caching (`plan_ver:{plan_id}`)
/// and TTL capped by the earliest active override expiry (`ADR-022`).
pub async fn resolve_all_tenant_entitlements(
    state: &AppState,
    tenant_id: Uuid,
    user_id: Uuid,
) -> AppResult<Vec<ResolvedTenantEntitlementDto>> {
    let mut conn = state.redis.clone();
    let ptr_key = format!("entitlement_plan:{tenant_id}");
    if let Ok(Some(pid_str)) = conn.get::<_, Option<String>>(&ptr_key).await {
        if let Ok(pid) = Uuid::parse_str(&pid_str) {
            let ver = get_plan_version(&state.redis, pid).await;
            let cache_key = format!("entitlement:{tenant_id}:v{ver}");
            if let Ok(Some(raw)) = conn.get::<_, Option<String>>(&cache_key).await {
                if let Ok(cached) = serde_json::from_str::<CachedTenantEntitlements>(&raw) {
                    return Ok(cached.entitlements);
                }
            }
        }
    }

    let (plan, entitlements, earliest_secs) =
        with_tenant_tx(&state.pg, tenant_id, user_id, move |mut tx| async move {
            let res = compute_tenant_entitlements_in_tx(&mut tx, tenant_id).await?;
            Ok((res, tx))
        })
        .await?;

    let ttl = compute_cache_ttl_seconds(ENTITLEMENT_CACHE_TTL_SECONDS, earliest_secs);
    if ttl > 0 {
        let ver = get_plan_version(&state.redis, plan.0).await;
        let cache_key = format!("entitlement:{tenant_id}:v{ver}");
        let payload = CachedTenantEntitlements {
            plan_id: plan.0,
            entitlements: entitlements.clone(),
        };
        if let Ok(serialized) = serde_json::to_string(&payload) {
            let _: Result<(), _> = conn.set_ex(&cache_key, serialized, ttl).await;
            let _: Result<(), _> = conn
                .set_ex(
                    &ptr_key,
                    plan.0.to_string(),
                    ttl.max(ENTITLEMENT_CACHE_TTL_SECONDS),
                )
                .await;
        }
    }
    Ok(entitlements)
}

/// Checks tenant access to a module/tier and emits structured `ARCHIVE_READ_ONLY` / `FEATURE_NOT_ENTITLED`.
pub async fn assert_module_access(
    state: &AppState,
    tenant_id: Uuid,
    user_id: Uuid,
    module_code: &str,
    required_tier: ModuleTier,
    is_mutation: bool,
) -> AppResult<ResolvedTenantEntitlementDto> {
    let all = resolve_all_tenant_entitlements(state, tenant_id, user_id).await?;
    let dto = all
        .into_iter()
        .find(|e| e.module_code == module_code)
        .ok_or_else(|| {
            AppError::forbidden_code(
                "FEATURE_NOT_ENTITLED",
                format!("Modul '{module_code}' tidak tersedia pada paket Anda"),
            )
        })?;
    let resolved = craftelist_core::ResolvedEntitlement {
        active_tier: ModuleTier::parse(&dto.active_tier).unwrap_or(ModuleTier::Off),
        archived_tiers: dto
            .archived_tiers
            .iter()
            .filter_map(|s| ModuleTier::parse(s).ok())
            .collect(),
        config: dto.config.clone(),
        override_active: dto.override_active,
    };
    match check_entitlement_access(&resolved, required_tier, is_mutation) {
        AccessDecision::Allow => Ok(dto),
        AccessDecision::ArchiveReadOnly => Err(AppError::forbidden_code(
            "ARCHIVE_READ_ONLY",
            format!(
                "Modul '{}' sedang dalam mode Arsip Read-Only. Data historis dapat dibaca dan diekspor, namun perubahan baru dikunci.",
                dto.module_name
            ),
        )),
        AccessDecision::NotEntitled => Err(AppError::forbidden_code(
            "FEATURE_NOT_ENTITLED",
            format!(
                "Modul '{}' tier {} tidak termasuk dalam paket langganan Anda.",
                dto.module_name,
                required_tier.as_str()
            ),
        )),
    }
}

pub async fn load_dependency_flags_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<TenantDependencyFlagsDto> {
    let row: (i64, bool) = sqlx::query_as(
        "SELECT active_tempo_po_count, has_supplier_payment_history \
         FROM get_tenant_dependency_flags($1)",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_entitlement_db_err)?;
    Ok(TenantDependencyFlagsDto {
        active_tempo_po_count: row.0,
        has_supplier_payment_history: row.1,
    })
}

pub async fn get_superadmin_tenant_entitlements(
    state: &AppState,
    admin_id: Uuid,
    tenant_id: Uuid,
) -> AppResult<TenantEntitlementsOverviewDto> {
    with_superadmin_tx(&state.pg, admin_id, move |mut tx| async move {
        let (plan, entitlements, _) = compute_tenant_entitlements_in_tx(&mut tx, tenant_id).await?;
        let flags = load_dependency_flags_in_tx(&mut tx, tenant_id).await?;
        Ok((
            TenantEntitlementsOverviewDto {
                tenant_id,
                plan_id: plan.0,
                plan_code: plan.1,
                plan_name: plan.2,
                entitlements,
                dependency_flags: flags,
            },
            tx,
        ))
    })
    .await
}
