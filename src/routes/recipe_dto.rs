use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::{map_db_err, parse_dec, RecipeIngredientInput};
use crate::services::substitution_group_service::resolve_dual_sub_group;

#[derive(Debug, sqlx::FromRow)]
pub(crate) struct RecipeRow {
    pub id: Uuid,
    pub output_inventory_item_id: Uuid,
    pub name: String,
    pub version: i32,
    pub is_active: bool,
    pub base_recipe_multiplier: Decimal,
    pub expected_yield_qty: Decimal,
    pub labor_low_pct: Decimal,
    pub labor_high_pct: Decimal,
    pub ops_low_pct: Decimal,
    pub ops_high_pct: Decimal,
    pub risk_pct: Decimal,
    pub profit_low_pct: Decimal,
    pub profit_high_pct: Decimal,
    pub estimated_prep_minutes: i32,
    pub bake_loss_pct: Decimal,
    pub previous_recipe_id: Option<Uuid>,
    pub change_note: Option<String>,
    pub created_by_user_id: Option<Uuid>,
}

pub(crate) type RecipeEnrichedMeta = (
    String,
    String,
    String,
    String,
    Option<Uuid>,
    i64,
    i64,
);

pub(crate) const RECIPE_COLS: &str = "id, output_inventory_item_id, name, version, is_active, \
    base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
    ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
    estimated_prep_minutes, bake_loss_pct, previous_recipe_id, change_note, created_by_user_id";

pub(crate) const RECIPE_R_COLS: &str = "r.id, r.output_inventory_item_id, r.name, r.version, r.is_active, \
    r.base_recipe_multiplier, r.expected_yield_qty, r.labor_low_pct, r.labor_high_pct, \
    r.ops_low_pct, r.ops_high_pct, r.risk_pct, r.profit_low_pct, r.profit_high_pct, \
    r.estimated_prep_minutes, r.bake_loss_pct, r.previous_recipe_id, r.change_note, r.created_by_user_id";

#[derive(Debug, Serialize, ToSchema)]
pub struct RecipeIngredientDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub unit_code: String,
    pub reference_unit_cost: Option<String>,
    pub cost_visible: bool,
    pub qty_per_base_recipe: String,
    pub scales_with_yield: bool,
    pub is_packaging: bool,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
    pub substitution_group_name: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RecipeDto {
    pub id: Uuid,
    pub output_inventory_item_id: Uuid,
    pub output_item_sku: String,
    pub output_item_name: String,
    pub output_item_type: String,
    pub output_unit_code: String,
    pub name: String,
    pub version: i32,
    pub is_active: bool,
    pub previous_recipe_id: Option<Uuid>,
    pub change_note: Option<String>,
    pub created_by_user_id: Option<Uuid>,
    pub base_recipe_multiplier: String,
    pub expected_yield_qty: String,
    pub labor_low_pct: String,
    pub labor_high_pct: String,
    pub ops_low_pct: String,
    pub ops_high_pct: String,
    pub risk_pct: String,
    pub profit_low_pct: String,
    pub profit_high_pct: String,
    pub estimated_prep_minutes: i32,
    pub bake_loss_pct: String,
    pub source_plan_id: Option<Uuid>,
    pub production_batch_count: i64,
    pub parent_recipe_count: i64,
    pub has_zero_qty: bool,
    pub cost_visible: bool,
    pub ingredients: Vec<RecipeIngredientDto>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertRecipeRequest {
    pub output_inventory_item_id: Uuid,
    pub name: String,
    pub base_recipe_multiplier: Option<String>,
    pub expected_yield_qty: String,
    pub labor_low_pct: Option<String>,
    pub labor_high_pct: Option<String>,
    pub ops_low_pct: Option<String>,
    pub ops_high_pct: Option<String>,
    pub risk_pct: Option<String>,
    pub profit_low_pct: Option<String>,
    pub profit_high_pct: Option<String>,
    pub estimated_prep_minutes: Option<i32>,
    pub bake_loss_pct: Option<String>,
    pub change_note: Option<String>,
    pub ingredients: Vec<RecipeIngredientInput>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CloneRecipeRequest {
    pub new_name: String,
    pub target_output_inventory_item_id: Uuid,
    pub change_note: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct RecipeListQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub search: Option<String>,
    pub output_item_type: Option<String>,
    pub output_inventory_item_id: Option<Uuid>,
    pub has_sub_recipe: Option<bool>,
    pub has_packaging: Option<bool>,
    pub has_bake_loss: Option<bool>,
    pub has_margin_erosion: Option<bool>,
    pub is_active: Option<bool>,
    pub include_inactive: Option<bool>,
}

#[derive(Debug, Deserialize, Default, ToSchema)]
pub struct ActivateRecipeRequest {
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ToggleRecipeActiveRequest {
    pub is_active: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RecipeSummaryDto {
    pub total_active: i64,
    pub total_inactive: i64,
    pub with_sub_recipe: i64,
    pub with_packaging: i64,
    pub with_bake_loss: i64,
    pub zero_qty_count: i64,
    pub margin_erosion_count: Option<i64>,
    pub cost_visible: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RecipeVersionNodeDto {
    pub id: Uuid,
    pub name: String,
    pub version: i32,
    pub is_active: bool,
    pub previous_recipe_id: Option<Uuid>,
    pub change_note: Option<String>,
    pub created_by_email: Option<String>,
    pub ingredient_count: i64,
    pub bake_loss_pct: String,
    pub expected_yield_qty: String,
    pub production_batch_count: i64,
    pub created_at: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RecipeHistoryEventDto {
    pub id: Uuid,
    pub action: String,
    pub entity_id: Option<Uuid>,
    pub actor_email: Option<String>,
    pub metadata_json: serde_json::Value,
    pub occurred_at: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RecipeHistoryDto {
    pub output_inventory_item_id: Uuid,
    pub versions: Vec<RecipeVersionNodeDto>,
    pub audit_events: Vec<RecipeHistoryEventDto>,
}

pub(crate) fn norm_dec(v: Decimal) -> String {
    v.normalize().to_string()
}

pub(crate) fn map_recipe_full(
    r: RecipeRow,
    meta: RecipeEnrichedMeta,
    ingredients: Vec<RecipeIngredientDto>,
    include_cost: bool,
) -> RecipeDto {
    let has_zero_qty = ingredients
        .iter()
        .any(|i| i.qty_per_base_recipe.parse::<Decimal>().is_ok_and(|d| d.is_zero()));
    RecipeDto {
        id: r.id,
        output_inventory_item_id: r.output_inventory_item_id,
        output_item_sku: meta.0,
        output_item_name: meta.1,
        output_item_type: meta.2,
        output_unit_code: meta.3,
        name: r.name,
        version: r.version,
        is_active: r.is_active,
        previous_recipe_id: r.previous_recipe_id,
        change_note: r.change_note,
        created_by_user_id: r.created_by_user_id,
        base_recipe_multiplier: norm_dec(r.base_recipe_multiplier),
        expected_yield_qty: norm_dec(r.expected_yield_qty),
        labor_low_pct: norm_dec(r.labor_low_pct),
        labor_high_pct: norm_dec(r.labor_high_pct),
        ops_low_pct: norm_dec(r.ops_low_pct),
        ops_high_pct: norm_dec(r.ops_high_pct),
        risk_pct: norm_dec(r.risk_pct),
        profit_low_pct: norm_dec(r.profit_low_pct),
        profit_high_pct: norm_dec(r.profit_high_pct),
        estimated_prep_minutes: r.estimated_prep_minutes,
        bake_loss_pct: norm_dec(r.bake_loss_pct),
        source_plan_id: meta.4,
        production_batch_count: meta.5,
        parent_recipe_count: meta.6,
        has_zero_qty,
        cost_visible: include_cost,
        ingredients,
    }
}

pub(crate) async fn fetch_recipe_meta_batch(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_ids: &[Uuid],
) -> AppResult<HashMap<Uuid, RecipeEnrichedMeta>> {
    let mut map = HashMap::new();
    if recipe_ids.is_empty() {
        return Ok(map);
    }
    type MetaRow = (Uuid, String, String, String, String, Option<Uuid>, i64, i64);
    let rows: Vec<MetaRow> = sqlx::query_as(
        "SELECT r.id, ii.sku_code, ii.name, ii.item_type::text, u.code, \
                (SELECT pp.id FROM product_plans pp \
                  WHERE pp.tenant_id=r.tenant_id AND pp.launched_recipe_id=r.id AND pp.deleted_at IS NULL \
                  ORDER BY pp.created_at DESC LIMIT 1) AS source_plan_id, \
                (SELECT COUNT(*) FROM production_batches pb \
                  WHERE pb.tenant_id=r.tenant_id AND pb.recipe_id=r.id AND pb.deleted_at IS NULL) AS batch_cnt, \
                (SELECT COUNT(DISTINCT pr.id) FROM recipe_ingredients pri \
                  JOIN recipes pr ON pr.id=pri.recipe_id AND pr.tenant_id=pri.tenant_id \
                  WHERE pri.tenant_id=r.tenant_id AND pri.inventory_item_id=r.output_inventory_item_id \
                    AND pri.deleted_at IS NULL AND pr.deleted_at IS NULL AND pr.is_active=TRUE) AS parent_cnt \
         FROM recipes r \
         JOIN inventory_items ii ON ii.id=r.output_inventory_item_id AND ii.tenant_id=r.tenant_id \
         JOIN units u ON u.id=ii.base_unit_id AND u.tenant_id=ii.tenant_id \
         WHERE r.tenant_id=$1 AND r.id=ANY($2)",
    )
    .bind(tenant_id)
    .bind(recipe_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    for m in rows {
        map.insert(m.0, (m.1, m.2, m.3, m.4, m.5, m.6, m.7));
    }
    Ok(map)
}

pub(crate) async fn fetch_recipe_ing_dtos_scoped(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    include_cost: bool,
) -> AppResult<Vec<RecipeIngredientDto>> {
    let mut map = fetch_recipe_ing_dtos_batch(tx, tenant_id, &[recipe_id], include_cost).await?;
    Ok(map.remove(&recipe_id).unwrap_or_default())
}

pub(crate) async fn fetch_recipe_ing_dtos_batch(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_ids: &[Uuid],
    include_cost: bool,
) -> AppResult<HashMap<Uuid, Vec<RecipeIngredientDto>>> {
    let mut grouped: HashMap<Uuid, Vec<RecipeIngredientDto>> = HashMap::new();
    if recipe_ids.is_empty() {
        return Ok(grouped);
    }
    type DbRow = (
        Uuid, Uuid, Decimal, bool, bool,
        Option<String>, Option<Uuid>, Option<String>,
        String, String, String, String, Decimal,
    );
    let rows: Vec<DbRow> = sqlx::query_as(
        "SELECT ri.recipe_id, ri.inventory_item_id, ri.qty_per_base_recipe, ri.scales_with_yield, \
                ri.is_packaging, COALESCE(sg.code, ri.substitution_group, ii.substitution_group), \
                COALESCE(ri.substitution_group_id, ii.substitution_group_id), sg.name, \
                ii.sku_code, ii.name, ii.item_type::text, u.code, ii.reference_unit_cost \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.tenant_id = ri.tenant_id AND ii.deleted_at IS NULL \
         JOIN units u ON u.id = ii.base_unit_id AND u.tenant_id = ii.tenant_id \
         LEFT JOIN substitution_groups sg ON sg.id = COALESCE(ri.substitution_group_id, ii.substitution_group_id) AND sg.tenant_id = ri.tenant_id AND sg.deleted_at IS NULL \
         WHERE ri.tenant_id = $1 AND ri.recipe_id = ANY($2) AND ri.deleted_at IS NULL \
         ORDER BY ri.created_at ASC, ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(recipe_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for x in rows {
        grouped.entry(x.0).or_default().push(RecipeIngredientDto {
            inventory_item_id: x.1,
            qty_per_base_recipe: norm_dec(x.2),
            scales_with_yield: x.3,
            is_packaging: x.4,
            substitution_group: x.5,
            substitution_group_id: x.6,
            substitution_group_name: x.7,
            sku_code: x.8,
            item_name: x.9,
            item_type: x.10,
            unit_code: x.11,
            reference_unit_cost: if include_cost { Some(norm_dec(x.12)) } else { None },
            cost_visible: include_cost,
        });
    }
    Ok(grouped)
}

pub(crate) async fn sync_recipe_ingredients(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    ingredients: &[RecipeIngredientInput],
) -> AppResult<()> {
    let active_ids: Vec<Uuid> = ingredients.iter().map(|i| i.inventory_item_id).collect();
    sqlx::query(
        "UPDATE recipe_ingredients SET deleted_at = NOW(), updated_at = NOW() \
         WHERE tenant_id = $1 AND recipe_id = $2 AND deleted_at IS NULL \
           AND inventory_item_id <> ALL($3)",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .bind(&active_ids)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for ing in ingredients {
        let qty = parse_dec("qty_per_base_recipe", &ing.qty_per_base_recipe)?;
        let (sg_id, sg_code) = resolve_dual_sub_group(
            tx, tenant_id, ing.substitution_group_id, ing.substitution_group.as_deref(),
        )
        .await?;
        sqlx::query(
            "INSERT INTO recipe_ingredients \
                (id, tenant_id, recipe_id, inventory_item_id, qty_per_base_recipe, \
                 scales_with_yield, is_packaging, substitution_group, substitution_group_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
             ON CONFLICT (tenant_id, recipe_id, inventory_item_id) DO UPDATE SET \
                qty_per_base_recipe = EXCLUDED.qty_per_base_recipe, \
                scales_with_yield = EXCLUDED.scales_with_yield, \
                is_packaging = EXCLUDED.is_packaging, \
                substitution_group = EXCLUDED.substitution_group, \
                substitution_group_id = EXCLUDED.substitution_group_id, \
                deleted_at = NULL, updated_at = NOW()",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(recipe_id)
        .bind(ing.inventory_item_id)
        .bind(qty)
        .bind(ing.scales_with_yield)
        .bind(ing.is_packaging)
        .bind(sg_code)
        .bind(sg_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok(())
}

pub(crate) async fn insert_recipe_ingredients(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    ingredients: &[RecipeIngredientInput],
) -> AppResult<()> {
    for ing in ingredients {
        let qty = parse_dec("qty_per_base_recipe", &ing.qty_per_base_recipe)?;
        let (sg_id, sg_code) = resolve_dual_sub_group(
            tx, tenant_id, ing.substitution_group_id, ing.substitution_group.as_deref(),
        )
        .await?;
        sqlx::query(
            "INSERT INTO recipe_ingredients \
                (id, tenant_id, recipe_id, inventory_item_id, qty_per_base_recipe, \
                 scales_with_yield, is_packaging, substitution_group, substitution_group_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(recipe_id)
        .bind(ing.inventory_item_id)
        .bind(qty)
        .bind(ing.scales_with_yield)
        .bind(ing.is_packaging)
        .bind(sg_code)
        .bind(sg_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok(())
}

pub(crate) async fn get_output_item_type(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    output_id: Uuid,
) -> AppResult<String> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT item_type::text FROM inventory_items \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(output_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    row.map(|r| r.0).ok_or_else(|| {
        AppError::validation(
            "output_inventory_item_id",
            "Item keluaran resep tidak ditemukan pada tenant ini",
        )
    })
}
