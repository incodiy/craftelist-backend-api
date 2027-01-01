use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

use crate::db::rls_tx::with_auth_tx;

use crate::error::{AppError, AppResult};
use crate::routes::recipe_dto::{
    fetch_recipe_ing_dtos_batch, fetch_recipe_meta_batch, map_recipe_full, norm_dec, RecipeDto,
    RecipeHistoryDto, RecipeHistoryEventDto, RecipeListQuery, RecipeRow, RecipeSummaryDto,
    RecipeVersionNodeDto, RECIPE_R_COLS,
};
use crate::services::recipe_hpp_service::simulate_recipe_hpp_in_tx;
use crate::services::recipe_hpp_types::{map_db_err, HppSimulateInput};

fn escape_like(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

async fn compute_eroded_recipe_ids_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<Vec<Uuid>> {
    let pairs: Vec<(Uuid, Decimal)> = sqlx::query_as(
        "SELECT r.id, pv.selling_price \
         FROM recipes r \
         JOIN product_variants pv \
           ON pv.linked_inventory_item_id = r.output_inventory_item_id \
          AND pv.tenant_id = r.tenant_id \
          AND pv.deleted_at IS NULL AND pv.is_active = TRUE \
         WHERE r.tenant_id = $1 AND r.deleted_at IS NULL AND r.is_active = TRUE",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut eroded = HashSet::new();
    for (rid, sell_price) in pairs {
        if eroded.contains(&rid) {
            continue;
        }
        let sim_in = HppSimulateInput {
            custom_selling_price: Some(sell_price.to_string()),
            ..Default::default()
        };
        if let Ok(sim) = simulate_recipe_hpp_in_tx(tx, tenant_id, rid, &sim_in).await {
            if sim.negative_margin_warning {
                eroded.insert(rid);
            }
        }
    }
    Ok(eroded.into_iter().collect())
}

fn push_recipe_filters<'a>(
    qb: &mut QueryBuilder<'a, Postgres>,
    tenant_id: Uuid,
    q: &'a RecipeListQuery,
    eroded_ids: Option<&'a [Uuid]>,
) {
    qb.push(" WHERE r.tenant_id = ").push_bind(tenant_id);
    qb.push(" AND r.deleted_at IS NULL");

    if let Some(flag) = q.is_active {
        qb.push(" AND r.is_active = ").push_bind(flag);
    } else if q.include_inactive != Some(true) {
        qb.push(" AND r.is_active = TRUE");
    }

    if let Some(out_id) = q.output_inventory_item_id {
        qb.push(" AND r.output_inventory_item_id = ").push_bind(out_id);
    }
    if let Some(t) = q.output_item_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qb.push(" AND ii.item_type::text = ").push_bind(t);
    }
    if let Some(raw_s) = q.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let pat = format!("%{}%", escape_like(raw_s));
        qb.push(" AND (r.name ILIKE ")
            .push_bind(pat.clone())
            .push(" ESCAPE '\\' OR ii.sku_code ILIKE ")
            .push_bind(pat.clone())
            .push(" ESCAPE '\\' OR ii.name ILIKE ")
            .push_bind(pat)
            .push(" ESCAPE '\\')");
    }
    if q.has_sub_recipe == Some(true) {
        qb.push(
            " AND EXISTS (SELECT 1 FROM recipe_ingredients ri \
              JOIN inventory_items sub ON sub.id = ri.inventory_item_id AND sub.tenant_id = ri.tenant_id AND sub.deleted_at IS NULL \
              WHERE ri.tenant_id = r.tenant_id AND ri.recipe_id = r.id AND ri.deleted_at IS NULL AND sub.item_type = 'SUB_RECIPE')",
        );
    }
    if q.has_packaging == Some(true) {
        qb.push(
            " AND EXISTS (SELECT 1 FROM recipe_ingredients ri \
              JOIN inventory_items pkg ON pkg.id = ri.inventory_item_id AND pkg.tenant_id = ri.tenant_id AND pkg.deleted_at IS NULL \
              WHERE ri.tenant_id = r.tenant_id AND ri.recipe_id = r.id AND ri.deleted_at IS NULL \
                AND (ri.is_packaging = TRUE OR pkg.item_type = 'PACKAGING'))",
        );
    }
    if q.has_bake_loss == Some(true) {
        qb.push(" AND r.bake_loss_pct > 0");
    }
    if let Some(ids) = eroded_ids {
        qb.push(" AND r.id = ANY(").push_bind(ids).push(")");
    }
}

pub async fn list_recipes_filtered_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    q: &RecipeListQuery,
    page: u32,
    per_page: u32,
    include_cost: bool,
) -> AppResult<(Vec<RecipeDto>, i64)> {
    let eroded_ids = if q.has_margin_erosion == Some(true) && include_cost {
        Some(compute_eroded_recipe_ids_in_tx(tx, tenant_id).await?)
    } else {
        None
    };

    let mut count_qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT COUNT(*) FROM recipes r \
         JOIN inventory_items ii ON ii.id = r.output_inventory_item_id AND ii.tenant_id = r.tenant_id",
    );
    push_recipe_filters(&mut count_qb, tenant_id, q, eroded_ids.as_deref());
    let total: (i64,) = count_qb
        .build_query_as()
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;

    let offset = i64::from((page - 1) * per_page);
    let mut list_qb: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "SELECT {RECIPE_R_COLS} FROM recipes r \
         JOIN inventory_items ii ON ii.id = r.output_inventory_item_id AND ii.tenant_id = r.tenant_id"
    ));
    push_recipe_filters(&mut list_qb, tenant_id, q, eroded_ids.as_deref());
    list_qb
        .push(" ORDER BY r.is_active DESC, r.updated_at DESC, r.name ASC LIMIT ")
        .push_bind(i64::from(per_page))
        .push(" OFFSET ")
        .push_bind(offset);

    let rows: Vec<RecipeRow> = list_qb
        .build_query_as()
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;

    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut metas = fetch_recipe_meta_batch(tx, tenant_id, &ids).await?;
    let mut ings_map = fetch_recipe_ing_dtos_batch(tx, tenant_id, &ids, include_cost).await?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let id = r.id;
        if let Some(meta) = metas.remove(&id) {
            out.push(map_recipe_full(
                r,
                meta,
                ings_map.remove(&id).unwrap_or_default(),
                include_cost,
            ));
        }
    }
    Ok((out, total.0))
}

pub async fn get_recipes_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    include_cost: bool,
) -> AppResult<RecipeSummaryDto> {
    let counts: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT \
            COUNT(*) FILTER (WHERE r.is_active = TRUE), \
            COUNT(*) FILTER (WHERE r.is_active = FALSE), \
            COUNT(*) FILTER (WHERE r.is_active = TRUE AND EXISTS ( \
                SELECT 1 FROM recipe_ingredients ri \
                JOIN inventory_items sub ON sub.id = ri.inventory_item_id AND sub.tenant_id = ri.tenant_id AND sub.deleted_at IS NULL \
                WHERE ri.tenant_id = r.tenant_id AND ri.recipe_id = r.id AND ri.deleted_at IS NULL AND sub.item_type = 'SUB_RECIPE')), \
            COUNT(*) FILTER (WHERE r.is_active = TRUE AND EXISTS ( \
                SELECT 1 FROM recipe_ingredients ri \
                JOIN inventory_items pkg ON pkg.id = ri.inventory_item_id AND pkg.tenant_id = ri.tenant_id AND pkg.deleted_at IS NULL \
                WHERE ri.tenant_id = r.tenant_id AND ri.recipe_id = r.id AND ri.deleted_at IS NULL AND (ri.is_packaging = TRUE OR pkg.item_type = 'PACKAGING'))), \
            COUNT(*) FILTER (WHERE r.is_active = TRUE AND r.bake_loss_pct > 0), \
            COUNT(*) FILTER (WHERE r.is_active = TRUE AND EXISTS ( \
                SELECT 1 FROM recipe_ingredients ri \
                WHERE ri.tenant_id = r.tenant_id AND ri.recipe_id = r.id AND ri.deleted_at IS NULL AND ri.qty_per_base_recipe = 0)) \
         FROM recipes r WHERE r.tenant_id = $1 AND r.deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let margin_erosion_count = if include_cost {
        Some(compute_eroded_recipe_ids_in_tx(tx, tenant_id).await?.len() as i64)
    } else {
        None
    };

    Ok(RecipeSummaryDto {
        total_active: counts.0,
        total_inactive: counts.1,
        with_sub_recipe: counts.2,
        with_packaging: counts.3,
        with_bake_loss: counts.4,
        zero_qty_count: counts.5,
        margin_erosion_count,
        cost_visible: include_cost,
    })
}

pub async fn get_recipe_history_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
) -> AppResult<(RecipeHistoryDto, Vec<Uuid>)> {
    let target: Option<(Uuid,)> = sqlx::query_as(
        "SELECT output_inventory_item_id FROM recipes \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((output_item_id,)) = target else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };

    type VerRow = (
        Uuid, String, i32, bool, Option<Uuid>, Option<String>,
        Option<Uuid>, i64, Decimal, Decimal, i64, DateTime<Utc>,
    );
    let ver_rows: Vec<VerRow> = sqlx::query_as(
        "SELECT r.id, r.name, r.version, r.is_active, r.previous_recipe_id, r.change_note, \
                r.created_by_user_id, \
                (SELECT COUNT(*) FROM recipe_ingredients ri WHERE ri.tenant_id = r.tenant_id AND ri.recipe_id = r.id AND ri.deleted_at IS NULL), \
                r.bake_loss_pct, r.expected_yield_qty, \
                (SELECT COUNT(*) FROM production_batches pb WHERE pb.tenant_id = r.tenant_id AND pb.recipe_id = r.id AND pb.deleted_at IS NULL), \
                r.created_at \
         FROM recipes r \
         WHERE r.tenant_id = $1 AND r.output_inventory_item_id = $2 AND r.deleted_at IS NULL \
         ORDER BY r.version DESC, r.created_at DESC",
    )
    .bind(tenant_id)
    .bind(output_item_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut actor_ids = Vec::new();
    let version_ids: Vec<Uuid> = ver_rows.iter().map(|v| v.0).collect();
    let versions = ver_rows
        .into_iter()
        .map(|v| {
            if let Some(uid) = v.6 {
                actor_ids.push(uid);
            }
            RecipeVersionNodeDto {
                id: v.0,
                name: v.1,
                version: v.2,
                is_active: v.3,
                previous_recipe_id: v.4,
                change_note: v.5,
                created_by_email: v.6.map(|u| u.to_string()),
                ingredient_count: v.7,
                bake_loss_pct: norm_dec(v.8),
                expected_yield_qty: norm_dec(v.9),
                production_batch_count: v.10,
                created_at: v.11.to_rfc3339(),
            }
        })
        .collect();

    type AuditRow = (Uuid, String, Option<Uuid>, Option<Uuid>, Option<serde_json::Value>, DateTime<Utc>);
    let audit_rows: Vec<AuditRow> = if version_ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "SELECT sal.id, sal.action, sal.entity_id, sal.actor_user_id, sal.metadata_json, sal.occurred_at \
             FROM security_audit_logs sal \
             WHERE sal.tenant_id = $1 AND sal.entity_table = 'recipes' AND sal.entity_id = ANY($2) \
             ORDER BY sal.occurred_at DESC LIMIT 100",
        )
        .bind(tenant_id)
        .bind(&version_ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?
    };
    let audit_events = audit_rows
        .into_iter()
        .map(|a| {
            if let Some(uid) = a.3 {
                actor_ids.push(uid);
            }
            RecipeHistoryEventDto {
                id: a.0,
                action: a.1,
                entity_id: a.2,
                actor_email: a.3.map(|u| u.to_string()),
                metadata_json: a.4.unwrap_or_else(|| serde_json::json!({})),
                occurred_at: a.5.to_rfc3339(),
            }
        })
        .collect();

    actor_ids.sort_unstable();
    actor_ids.dedup();
    Ok((
        RecipeHistoryDto {
            output_inventory_item_id: output_item_id,
            versions,
            audit_events,
        },
        actor_ids,
    ))
}

/// Resolves user emails via least-privilege `craftelist_role_auth` outside the tenant tx.
pub async fn enrich_recipe_history_emails(
    pg: &PgPool,
    hist: &mut RecipeHistoryDto,
    actor_ids: Vec<Uuid>,
) -> AppResult<()> {
    if actor_ids.is_empty() {
        return Ok(());
    }
    let rows: Vec<(Uuid, Option<String>)> = with_auth_tx(pg, move |mut tx| async move {
        let list = sqlx::query_as("SELECT id, email FROM users WHERE id = ANY($1)")
            .bind(&actor_ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;
        Ok((list, tx))
    })
    .await?;
    let email_map: HashMap<String, String> = rows
        .into_iter()
        .filter_map(|(id, em)| em.map(|e| (id.to_string(), e)))
        .collect();
    for v in &mut hist.versions {
        v.created_by_email = v
            .created_by_email
            .as_deref()
            .and_then(|k| email_map.get(k).cloned());
    }
    for ev in &mut hist.audit_events {
        ev.actor_email = ev
            .actor_email
            .as_deref()
            .and_then(|k| email_map.get(k).cloned());
    }
    Ok(())
}
