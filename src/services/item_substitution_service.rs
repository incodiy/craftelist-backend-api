//! M:N inventory-item <-> substitution-group pivot service (`PRD-F-04`, `PRD-F-05`, Enh-12).
//!
//! Single source of truth for:
//! - Effective substitution group resolution (supports explicit `disable_substitution` opt-out)
//! - Batched pivot reads (zero N+1 queries)
//! - Atomic M:N sync while keeping `inventory_items.substitution_group_id` synchronized

use std::collections::HashMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::master_validation::validate_opt_text_len;
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};

const VALID_TIERS: &[&str] = &["PREMIUM", "STANDARD", "ECONOMY"];

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ItemSubstitutionMembershipInput {
    pub substitution_group_id: Uuid,
    pub substitution_ratio: Option<String>,
    pub quality_tier: Option<String>,
    pub is_default: Option<bool>,
    pub compatibility_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ItemSubstitutionMembershipDto {
    pub id: Uuid,
    pub substitution_group_id: Uuid,
    pub code: String,
    pub name: String,
    pub substitution_ratio: String,
    pub quality_tier: String,
    pub is_default: bool,
    pub compatibility_note: Option<String>,
    pub member_count: i64,
}

#[derive(Debug, Clone)]
pub struct SiblingWithRatio {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub base_unit_id: Uuid,
    pub base_unit_code: String,
    pub reference_unit_cost: Decimal,
    pub sibling_ratio: Decimal,
    pub target_ratio: Decimal,
    pub quality_tier: String,
    pub compatibility_note: Option<String>,
}

/// Resolves the effective substitution group for both `/simulate` and `/price-intelligence`.
/// When `disable_substitution` is `true`, item defaults are strictly ignored (no silent fallback).
pub fn resolve_effective_substitution_group(
    item_default_sg: Option<Uuid>,
    line_override_sg: Option<Uuid>,
    disable_substitution: bool,
) -> Option<Uuid> {
    if disable_substitution {
        None
    } else {
        line_override_sg.or(item_default_sg)
    }
}

fn validate_tier(raw: Option<&str>) -> AppResult<String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok("STANDARD".to_owned()),
        Some(t) => {
            let up = t.to_ascii_uppercase();
            if VALID_TIERS.contains(&up.as_str()) {
                Ok(up)
            } else {
                Err(AppError::validation(
                    "quality_tier",
                    "Tier kualitas harus PREMIUM, STANDARD, atau ECONOMY",
                ))
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct MembershipRow {
    id: Uuid,
    inventory_item_id: Uuid,
    substitution_group_id: Uuid,
    code: String,
    name: String,
    substitution_ratio: Decimal,
    quality_tier: String,
    is_default: bool,
    compatibility_note: Option<String>,
    member_count: i64,
}

/// Batched load of active M:N substitution memberships for multiple inventory items.
pub async fn list_memberships_for_items(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_ids: &[Uuid],
) -> AppResult<HashMap<Uuid, Vec<ItemSubstitutionMembershipDto>>> {
    let mut map: HashMap<Uuid, Vec<ItemSubstitutionMembershipDto>> = HashMap::new();
    if item_ids.is_empty() {
        return Ok(map);
    }
    let rows: Vec<MembershipRow> = sqlx::query_as(
        "SELECT m.id, m.inventory_item_id, m.substitution_group_id, sg.code, sg.name, \
                m.substitution_ratio, m.quality_tier::text AS quality_tier, m.is_default, \
                m.compatibility_note, \
                (SELECT COUNT(*) FROM inventory_item_substitution_groups m2 \
                 JOIN inventory_items ii2 ON ii2.id = m2.inventory_item_id AND ii2.tenant_id = m2.tenant_id AND ii2.deleted_at IS NULL \
                 WHERE m2.tenant_id = m.tenant_id AND m2.substitution_group_id = m.substitution_group_id AND m2.deleted_at IS NULL) AS member_count \
         FROM inventory_item_substitution_groups m \
         JOIN substitution_groups sg ON sg.id = m.substitution_group_id AND sg.tenant_id = m.tenant_id AND sg.deleted_at IS NULL \
         WHERE m.tenant_id = $1 AND m.inventory_item_id = ANY($2) AND m.deleted_at IS NULL \
         ORDER BY m.is_default DESC, sg.name ASC",
    )
    .bind(tenant_id)
    .bind(item_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for r in rows {
        map.entry(r.inventory_item_id)
            .or_default()
            .push(ItemSubstitutionMembershipDto {
                id: r.id,
                substitution_group_id: r.substitution_group_id,
                code: r.code,
                name: r.name,
                substitution_ratio: r.substitution_ratio.normalize().to_string(),
                quality_tier: r.quality_tier,
                is_default: r.is_default,
                compatibility_note: r.compatibility_note,
                member_count: r.member_count,
            });
    }
    Ok(map)
}

/// Replaces the item's M:N memberships atomically and returns the synced default `(id, code)`.
pub async fn sync_item_memberships(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
    inputs: &[ItemSubstitutionMembershipInput],
) -> AppResult<(Option<Uuid>, Option<String>)> {
    let mut seen = Vec::with_capacity(inputs.len());
    let mut validated = Vec::with_capacity(inputs.len());
    let mut any_default = false;

    for inp in inputs {
        if seen.contains(&inp.substitution_group_id) {
            return Err(AppError::validation(
                "substitution_memberships",
                "Grup substitusi tidak boleh duplikat pada item yang sama",
            ));
        }
        let sg_row: Option<(String,)> = sqlx::query_as(
            "SELECT code FROM substitution_groups WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(inp.substitution_group_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((code,)) = sg_row else {
            return Err(AppError::validation(
                "substitution_group_id",
                "Grup substitusi tidak ditemukan pada tenant ini",
            ));
        };
        let ratio = match inp.substitution_ratio.as_deref() {
            Some(s) if !s.trim().is_empty() => parse_pos_dec("substitution_ratio", s)?,
            _ => Decimal::ONE,
        };
        let tier = validate_tier(inp.quality_tier.as_deref())?;
        let note = validate_opt_text_len("compatibility_note", inp.compatibility_note.clone(), 300)?;
        let is_def = inp.is_default.unwrap_or(false);
        if is_def && any_default {
            return Err(AppError::validation(
                "is_default",
                "Hanya satu grup substitusi yang boleh menjadi default",
            ));
        }
        any_default |= is_def;
        seen.push(inp.substitution_group_id);
        validated.push((inp.substitution_group_id, code, ratio, tier, is_def, note));
    }
    if !any_default {
        if let Some(first) = validated.first_mut() {
            first.4 = true;
        }
    }

    // Clear existing defaults first to avoid partial unique index collisions during swap.
    sqlx::query(
        "UPDATE inventory_item_substitution_groups SET is_default = FALSE, updated_at = NOW() \
         WHERE tenant_id = $1 AND inventory_item_id = $2 AND deleted_at IS NULL AND is_default = TRUE",
    )
    .bind(tenant_id)
    .bind(item_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    // Soft-delete memberships removed by user.
    if seen.is_empty() {
        sqlx::query(
            "UPDATE inventory_item_substitution_groups SET deleted_at = NOW(), is_default = FALSE, updated_at = NOW() \
             WHERE tenant_id = $1 AND inventory_item_id = $2 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(item_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    } else {
        sqlx::query(
            "UPDATE inventory_item_substitution_groups SET deleted_at = NOW(), is_default = FALSE, updated_at = NOW() \
             WHERE tenant_id = $1 AND inventory_item_id = $2 AND deleted_at IS NULL \
               AND NOT (substitution_group_id = ANY($3))",
        )
        .bind(tenant_id)
        .bind(item_id)
        .bind(&seen)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    let mut default_pair: (Option<Uuid>, Option<String>) = (None, None);
    for (sg_id, code, ratio, tier, is_def, note) in validated {
        if is_def {
            default_pair = (Some(sg_id), Some(code));
        }
        let upd = sqlx::query(
            "UPDATE inventory_item_substitution_groups \
             SET substitution_ratio = $4, quality_tier = $5::substitution_tier, \
                 is_default = $6, compatibility_note = $7, updated_at = NOW() \
             WHERE tenant_id = $1 AND inventory_item_id = $2 AND substitution_group_id = $3 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(item_id)
        .bind(sg_id)
        .bind(ratio)
        .bind(&tier)
        .bind(is_def)
        .bind(&note)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if upd.rows_affected() == 0 {
            sqlx::query(
                "INSERT INTO inventory_item_substitution_groups \
                 (id, tenant_id, inventory_item_id, substitution_group_id, substitution_ratio, \
                  quality_tier, is_default, compatibility_note) \
                 VALUES ($1, $2, $3, $4, $5, $6::substitution_tier, $7, $8)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(item_id)
            .bind(sg_id)
            .bind(ratio)
            .bind(&tier)
            .bind(is_def)
            .bind(&note)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
    }
    Ok(default_pair)
}

/// Syncs single-column pointer updates into the M:N pivot table (backward compatibility).
pub async fn sync_single_default_membership(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
    sg_id_opt: Option<Uuid>,
) -> AppResult<()> {
    let inputs = sg_id_opt
        .map(|id| {
            vec![ItemSubstitutionMembershipInput {
                substitution_group_id: id,
                substitution_ratio: None,
                quality_tier: None,
                is_default: Some(true),
                compatibility_note: None,
            }]
        })
        .unwrap_or_default();
    let _ = sync_item_memberships(tx, tenant_id, item_id, &inputs).await?;
    Ok(())
}

/// Counts active distinct items inside a substitution group (including pivot M:N members).
pub async fn count_group_members(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    sg_id: Uuid,
) -> AppResult<i64> {
    let (cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(DISTINCT m.inventory_item_id) \
         FROM inventory_item_substitution_groups m \
         JOIN inventory_items ii ON ii.id = m.inventory_item_id AND ii.tenant_id = m.tenant_id AND ii.deleted_at IS NULL \
         WHERE m.tenant_id = $1 AND m.substitution_group_id = $2 AND m.deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(sg_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(cnt)
}

/// Fetches sibling items in `sg_id` with their M:N substitution ratio, tier, and notes.
pub async fn fetch_group_siblings_with_ratio(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    target_item_id: Uuid,
    sg_id: Uuid,
) -> AppResult<Vec<SiblingWithRatio>> {
    let target_ratio: Decimal = sqlx::query_scalar(
        "SELECT substitution_ratio FROM inventory_item_substitution_groups \
         WHERE tenant_id = $1 AND inventory_item_id = $2 AND substitution_group_id = $3 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(target_item_id)
    .bind(sg_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?
    .unwrap_or(Decimal::ONE);

    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid,
        sku_code: String,
        name: String,
        base_unit_id: Uuid,
        base_unit_code: String,
        reference_unit_cost: Decimal,
        substitution_ratio: Decimal,
        quality_tier: String,
        compatibility_note: Option<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT ii.id, ii.sku_code, ii.name, ii.base_unit_id, bu.code AS base_unit_code, \
                ii.reference_unit_cost, m.substitution_ratio, m.quality_tier::text AS quality_tier, \
                m.compatibility_note \
         FROM inventory_item_substitution_groups m \
         JOIN inventory_items ii ON ii.id = m.inventory_item_id AND ii.tenant_id = m.tenant_id AND ii.deleted_at IS NULL \
         JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
         WHERE m.tenant_id = $1 AND m.substitution_group_id = $2 AND ii.id <> $3 AND m.deleted_at IS NULL \
         ORDER BY m.quality_tier ASC, ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(sg_id)
    .bind(target_item_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| SiblingWithRatio {
            inventory_item_id: r.id,
            sku_code: r.sku_code,
            name: r.name,
            base_unit_id: r.base_unit_id,
            base_unit_code: r.base_unit_code,
            reference_unit_cost: r.reference_unit_cost,
            sibling_ratio: r.substitution_ratio,
            target_ratio,
            quality_tier: r.quality_tier,
            compatibility_note: r.compatibility_note,
        })
        .collect())
}
