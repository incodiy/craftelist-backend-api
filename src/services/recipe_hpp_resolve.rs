//! Shared ingredient override, M:N pivot substitution, and active supplier quote resolver
//! for HPP Simulator (`recipe_hpp_service.rs`). Zero self-substitution, strict priority order.

use std::collections::HashMap;

use chrono::Utc;
use craftelist_core::{
    apply_substitution_ratio, resolve_weight_grams_per_unit, ComponentKind, RecipeLineInput,
    SubRecipeSpec, SubstitutionRule,
};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::{map_db_err, HppSimulateInput, IngredientJoinedRow};
use crate::services::supplier_price_service::convert_unit_cost;

pub type LineMetaMap = HashMap<String, (Decimal, String, Option<String>)>;

pub fn kind_from_row(item_type: &str, is_packaging: bool) -> ComponentKind {
    if item_type == "SUB_RECIPE" {
        ComponentKind::SubRecipe
    } else if is_packaging || item_type == "PACKAGING" {
        ComponentKind::Packaging
    } else {
        ComponentKind::RawMaterial
    }
}

pub fn kind_label(kind: ComponentKind) -> &'static str {
    match kind {
        ComponentKind::RawMaterial => "RAW_MATERIAL",
        ComponentKind::Packaging => "PACKAGING",
        ComponentKind::SubRecipe => "SUB_RECIPE",
    }
}

pub async fn load_recipe_ingredients(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
) -> AppResult<Vec<IngredientJoinedRow>> {
    sqlx::query_as(
        "SELECT ri.inventory_item_id, ri.qty_per_base_recipe, ri.scales_with_yield, \
                ri.is_packaging, COALESCE(sg.code, ri.substitution_group), ri.substitution_group_id, \
                ii.sku_code, ii.name, ii.item_type::text, ii.reference_unit_cost, \
                ii.substitution_group, ii.substitution_group_id, u.code, ii.grams_per_base_unit, ii.base_unit_id \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.tenant_id = ri.tenant_id AND ii.deleted_at IS NULL \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
         LEFT JOIN substitution_groups sg ON sg.id = COALESCE(ri.substitution_group_id, ii.substitution_group_id) AND sg.tenant_id = ri.tenant_id AND sg.deleted_at IS NULL \
         WHERE ri.tenant_id = $1 AND ri.recipe_id = $2 AND ri.deleted_at IS NULL \
         ORDER BY ri.created_at ASC, ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)
}

async fn resolve_quote_override(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    item_id: Uuid,
    quote_id: Uuid,
) -> AppResult<(Decimal, String)> {
    let today = Utc::now().date_naive();
    let row: Option<(Decimal, String, bool, Option<chrono::NaiveDate>)> = sqlx::query_as(
        "SELECT sip.unit_price_base, sup.name, sip.is_active, sip.expires_at \
         FROM supplier_item_prices sip \
         JOIN suppliers sup ON sup.id = sip.supplier_id AND sup.tenant_id = sip.tenant_id \
         WHERE sip.id = $1 AND sip.tenant_id = $2 AND sip.inventory_item_id = $3 AND sip.deleted_at IS NULL",
    )
    .bind(quote_id)
    .bind(tenant_id)
    .bind(item_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    match row {
        Some((price, sname, true, exp)) if exp.is_none_or(|d| d >= today) => Ok((price, sname)),
        Some(_) => Err(AppError::validation(
            "supplier_price_overrides",
            "Penawaran harga supplier sudah nonaktif atau kedaluwarsa",
        )),
        None => Err(AppError::validation(
            "supplier_price_overrides",
            "Penawaran harga supplier tidak ditemukan pada tenant ini",
        )),
    }
}

async fn resolve_sub_target_id(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    row: &IngredientJoinedRow,
    sim: &HppSimulateInput,
) -> AppResult<Option<Uuid>> {
    let row_id_str = row.0.to_string();
    // Strict priority: per-item `line_substitutions` -> legacy per-item `substitutions` -> legacy group code.
    if let Some(id) = sim
        .line_substitutions
        .get(&row.6)
        .or_else(|| sim.line_substitutions.get(&row_id_str))
        .or_else(|| sim.substitutions.get(&row.6))
        .or_else(|| sim.substitutions.get(&row_id_str))
        .copied()
    {
        return Ok(Some(id));
    }
    if sim.substitutions.is_empty() {
        return Ok(None);
    }
    let direct_key = row.4.as_deref().or(row.10.as_deref());
    if let Some(id) = direct_key.and_then(|k| sim.substitutions.get(k)).copied() {
        return Ok(Some(id));
    }
    let pivot_codes: Vec<(String,)> = sqlx::query_as(
        "SELECT sg.code FROM inventory_item_substitution_groups m \
         JOIN substitution_groups sg ON sg.id = m.substitution_group_id AND sg.tenant_id = m.tenant_id \
         WHERE m.tenant_id = $1 AND m.inventory_item_id = $2 AND m.deleted_at IS NULL AND sg.deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(row.0)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(pivot_codes
        .into_iter()
        .find_map(|(c,)| sim.substitutions.get(&c).copied()))
}

pub async fn resolve_line_override_and_sub(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    row: &IngredientJoinedRow,
    sim: &HppSimulateInput,
    conv_map: &HashMap<(Uuid, Uuid), Decimal>,
    subs_out: &mut Vec<SubstitutionRule>,
    line_meta: &mut LineMetaMap,
) -> AppResult<(Decimal, String, Option<String>)> {
    let target_opt = resolve_sub_target_id(tx, tenant_id, row, sim).await?;
    // Skip no-op self-substitution so we never emit a bogus `Pengganti` badge.
    let repl_opt = target_opt.filter(|id| *id != row.0);

    let Some(replacement_id) = repl_opt else {
        if let Some(&qid) = sim.supplier_price_overrides.get(&row.0) {
            let (qprice, sname) = resolve_quote_override(tx, tenant_id, row.0, qid).await?;
            line_meta.insert(
                row.6.clone(),
                (qprice, "SELECTED_QUOTE".to_owned(), Some(sname.clone())),
            );
            return Ok((qprice, "SELECTED_QUOTE".to_owned(), Some(sname)));
        }
        line_meta.insert(row.6.clone(), (row.9, "REFERENCE".to_owned(), None));
        return Ok((row.9, "REFERENCE".to_owned(), None));
    };

    let repl: Option<(String, String, Decimal, Uuid)> = sqlx::query_as(
        "SELECT sku_code, name, reference_unit_cost, base_unit_id FROM inventory_items \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(replacement_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((repl_code, repl_name, raw_repl_cost, repl_unit_id)) = repl else {
        return Err(AppError::validation(
            "substitutions",
            "Bahan pengganti tidak ditemukan pada tenant ini",
        ));
    };

    let (base_repl_cost, src_label, sup_label) =
        if let Some(&qid) = sim.supplier_price_overrides.get(&replacement_id) {
            let (qp, sn) = resolve_quote_override(tx, tenant_id, replacement_id, qid).await?;
            (qp, "SUBSTITUTION".to_owned(), Some(sn))
        } else {
            (raw_repl_cost, "SUBSTITUTION".to_owned(), None)
        };

    let unit_norm_cost = convert_unit_cost(base_repl_cost, repl_unit_id, row.14, conv_map)
        .map(|(_, c)| c)
        .unwrap_or(base_repl_cost);

    // Resolve ratio across ALL shared active M:N pivot groups (preferring line/item default group).
    let pref_sg = row.5.or(row.11);
    let ratios: Option<(Decimal, Decimal)> = sqlx::query_as(
        "SELECT src_p.substitution_ratio, rep_p.substitution_ratio \
         FROM inventory_item_substitution_groups src_p \
         JOIN inventory_item_substitution_groups rep_p \
           ON rep_p.tenant_id = src_p.tenant_id AND rep_p.substitution_group_id = src_p.substitution_group_id \
          AND rep_p.inventory_item_id = $3 AND rep_p.deleted_at IS NULL \
         WHERE src_p.tenant_id = $1 AND src_p.inventory_item_id = $2 AND src_p.deleted_at IS NULL \
         ORDER BY (src_p.substitution_group_id = $4) DESC NULLS LAST, src_p.is_default DESC \
         LIMIT 1",
    )
    .bind(tenant_id)
    .bind(row.0)
    .bind(replacement_id)
    .bind(pref_sg)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let eff_repl_cost = if let Some((src_ratio, rep_ratio)) = ratios {
        apply_substitution_ratio(unit_norm_cost, rep_ratio, src_ratio)
            .map_err(|e| AppError::validation("substitutions", e.to_string()))?
    } else {
        unit_norm_cost
    };

    if !subs_out.iter().any(|s| s.source_item_code == row.6) {
        subs_out.push(SubstitutionRule {
            source_item_code: row.6.clone(),
            replacement_item_code: repl_code,
            replacement_item_name: Some(repl_name),
            replacement_unit_cost: Some(eff_repl_cost),
            replacement_package_price: None,
            replacement_package_size: None,
        });
    }
    line_meta.insert(
        row.6.clone(),
        (eff_repl_cost, src_label.clone(), sup_label.clone()),
    );
    Ok((eff_repl_cost, src_label, sup_label))
}

#[allow(clippy::too_many_arguments)]
pub async fn build_line_and_subs(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    row: &IngredientJoinedRow,
    depth: u8,
    sim: &HppSimulateInput,
    conv_map: &HashMap<(Uuid, Uuid), Decimal>,
    subs_out: &mut Vec<SubstitutionRule>,
    line_meta: &mut LineMetaMap,
    eff_costs: &mut HashMap<Uuid, (Decimal, String, Option<String>)>,
    sub_specs: &mut HashMap<Uuid, (SubRecipeSpec, Decimal)>,
) -> AppResult<RecipeLineInput> {
    let kind = kind_from_row(&row.8, row.3);
    if kind == ComponentKind::SubRecipe {
        if depth >= 1 {
            return Err(AppError::validation(
                "ingredients",
                "Sub-recipe maksimal 1 level (rekursi 2-level dilarang)",
            ));
        }
        let child_hdr: Option<(Uuid, Decimal, Decimal, Decimal)> = sqlx::query_as(
            "SELECT id, base_recipe_multiplier, expected_yield_qty, bake_loss_pct FROM recipes \
             WHERE tenant_id = $1 AND output_inventory_item_id = $2 \
               AND is_active = true AND deleted_at IS NULL \
             ORDER BY version DESC LIMIT 1",
        )
        .bind(tenant_id)
        .bind(row.0)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((child_id, child_mult, child_yield, child_loss)) = child_hdr else {
            return Err(AppError::validation(
                "ingredients",
                format!("Sub-recipe '{}' belum memiliki resep aktif", row.6),
            ));
        };
        let eff_child_yield = if child_loss > Decimal::ZERO {
            child_yield * (Decimal::ONE - child_loss / Decimal::from(100))
        } else {
            child_yield
        };
        let child_rows = load_recipe_ingredients(tx, tenant_id, child_id).await?;
        let mut child_lines = Vec::with_capacity(child_rows.len());
        let mut child_lines_raw = Vec::with_capacity(child_rows.len());
        for crow in &child_rows {
            let ckind = kind_from_row(&crow.8, crow.3);
            if ckind == ComponentKind::SubRecipe {
                return Err(AppError::validation(
                    "ingredients",
                    "Sub-recipe maksimal 1 level (rekursi 2-level dilarang)",
                ));
            }
            let (ccost, _, _) = resolve_line_override_and_sub(
                tx, tenant_id, crow, sim, conv_map, subs_out, line_meta,
            )
            .await?;
            let qty = if crow.2 {
                crow.1 * child_mult
            } else {
                crow.1
            };
            let wt = resolve_weight_grams_per_unit(
                crow.13,
                &crow.12,
                ckind == ComponentKind::Packaging,
            )
            .0;
            let rl = RecipeLineInput {
                item_code: crow.6.clone(),
                item_name: crow.7.clone(),
                kind: ckind,
                qty_per_recipe: qty,
                unit_cost: Some(ccost),
                package_price: None,
                package_size: None,
                weight_grams_per_unit: wt,
                scale_with_multiplier: true,
                sub_recipe: None,
            };
            child_lines_raw.push(rl.clone());
            child_lines.push(rl);
        }
        sub_specs.insert(
            row.0,
            (
                SubRecipeSpec {
                    code: row.6.clone(),
                    yield_qty: child_yield,
                    lines: child_lines_raw,
                },
                child_loss,
            ),
        );
        eff_costs.insert(row.0, (Decimal::ZERO, "SUB_RECIPE_EXPANDED".to_owned(), None));
        return Ok(RecipeLineInput {
            item_code: row.6.clone(),
            item_name: row.7.clone(),
            kind,
            qty_per_recipe: row.1,
            unit_cost: None,
            package_price: None,
            package_size: None,
            weight_grams_per_unit: Decimal::ZERO,
            scale_with_multiplier: row.2,
            sub_recipe: Some(SubRecipeSpec {
                code: row.6.clone(),
                yield_qty: eff_child_yield,
                lines: child_lines,
            }),
        });
    }

    let (eff_cost, src, sup) =
        resolve_line_override_and_sub(tx, tenant_id, row, sim, conv_map, subs_out, line_meta)
            .await?;
    eff_costs.insert(row.0, (eff_cost, src, sup));
    Ok(RecipeLineInput {
        item_code: row.6.clone(),
        item_name: row.7.clone(),
        kind,
        qty_per_recipe: row.1,
        unit_cost: Some(eff_cost),
        package_price: None,
        package_size: None,
        weight_grams_per_unit: resolve_weight_grams_per_unit(
            row.13,
            &row.12,
            kind == ComponentKind::Packaging,
        )
        .0,
        scale_with_multiplier: row.2,
        sub_recipe: None,
    })
}
