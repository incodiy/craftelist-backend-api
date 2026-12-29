use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::{
    map_db_err, parse_dec, RecipeIngredientInput,
};
use crate::services::substitution_group_service::resolve_dual_sub_group;

pub(crate) type RecipeRow = (
    Uuid,
    Uuid,
    String,
    i32,
    bool,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    Decimal,
    i32,
    Decimal,
);

type RecipeIngRow = (
    Uuid,
    Decimal,
    bool,
    bool,
    Option<String>,
    Option<Uuid>,
    String,
    String,
    String,
    Decimal,
);

#[derive(Debug, Serialize, ToSchema)]
pub struct RecipeIngredientDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub reference_unit_cost: String,
    pub qty_per_base_recipe: String,
    pub scales_with_yield: bool,
    pub is_packaging: bool,
    pub substitution_group: Option<String>,
    pub substitution_group_id: Option<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RecipeDto {
    pub id: Uuid,
    pub output_inventory_item_id: Uuid,
    pub name: String,
    pub version: i32,
    pub is_active: bool,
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
    pub ingredients: Vec<RecipeIngredientInput>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CloneRecipeRequest {
    pub new_name: String,
    pub target_output_inventory_item_id: Uuid,
}

pub(crate) fn map_recipe(r: RecipeRow, ingredients: Vec<RecipeIngredientDto>) -> RecipeDto {
    RecipeDto {
        id: r.0,
        output_inventory_item_id: r.1,
        name: r.2,
        version: r.3,
        is_active: r.4,
        base_recipe_multiplier: r.5.to_string(),
        expected_yield_qty: r.6.to_string(),
        labor_low_pct: r.7.to_string(),
        labor_high_pct: r.8.to_string(),
        ops_low_pct: r.9.to_string(),
        ops_high_pct: r.10.to_string(),
        risk_pct: r.11.to_string(),
        profit_low_pct: r.12.to_string(),
        profit_high_pct: r.13.to_string(),
        estimated_prep_minutes: r.14,
        bake_loss_pct: r.15.normalize().to_string(),
        ingredients,
    }
}

pub(crate) async fn fetch_recipe_ing_dtos(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
) -> AppResult<Vec<RecipeIngredientDto>> {
    let rows: Vec<RecipeIngRow> = sqlx::query_as(
        "SELECT ri.inventory_item_id, ri.qty_per_base_recipe, ri.scales_with_yield, \
                ri.is_packaging, COALESCE(sg.code, ri.substitution_group, ii.substitution_group), \
                COALESCE(ri.substitution_group_id, ii.substitution_group_id), \
                ii.sku_code, ii.name, ii.item_type::text, ii.reference_unit_cost \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.deleted_at IS NULL \
         LEFT JOIN substitution_groups sg ON sg.id = COALESCE(ri.substitution_group_id, ii.substitution_group_id) AND sg.tenant_id = ri.tenant_id AND sg.deleted_at IS NULL \
         WHERE ri.tenant_id = $1 AND ri.recipe_id = $2 AND ri.deleted_at IS NULL \
         ORDER BY ri.created_at ASC, ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|x| RecipeIngredientDto {
            inventory_item_id: x.0,
            qty_per_base_recipe: x.1.to_string(),
            scales_with_yield: x.2,
            is_packaging: x.3,
            substitution_group: x.4,
            substitution_group_id: x.5,
            sku_code: x.6,
            item_name: x.7,
            item_type: x.8,
            reference_unit_cost: x.9.to_string(),
        })
        .collect())
}

pub(crate) async fn fetch_recipe_ing_dtos_batch(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_ids: &[Uuid],
) -> AppResult<HashMap<Uuid, Vec<RecipeIngredientDto>>> {
    let mut grouped: HashMap<Uuid, Vec<RecipeIngredientDto>> = HashMap::new();
    if recipe_ids.is_empty() {
        return Ok(grouped);
    }
    type RecipeIngDbRow = (
        Uuid,
        Uuid,
        Decimal,
        bool,
        bool,
        Option<String>,
        Option<Uuid>,
        String,
        String,
        String,
        Decimal,
    );
    let rows: Vec<RecipeIngDbRow> = sqlx::query_as(
        "SELECT ri.recipe_id, ri.inventory_item_id, ri.qty_per_base_recipe, ri.scales_with_yield, \
                ri.is_packaging, COALESCE(sg.code, ri.substitution_group, ii.substitution_group), \
                COALESCE(ri.substitution_group_id, ii.substitution_group_id), \
                ii.sku_code, ii.name, ii.item_type::text, ii.reference_unit_cost \
         FROM recipe_ingredients ri \
         JOIN inventory_items ii ON ii.id = ri.inventory_item_id AND ii.deleted_at IS NULL \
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
            qty_per_base_recipe: x.2.to_string(),
            scales_with_yield: x.3,
            is_packaging: x.4,
            substitution_group: x.5,
            substitution_group_id: x.6,
            sku_code: x.7,
            item_name: x.8,
            item_type: x.9,
            reference_unit_cost: x.10.to_string(),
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
            tx,
            tenant_id,
            ing.substitution_group_id,
            ing.substitution_group.as_deref(),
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
                deleted_at = NULL, \
                updated_at = NOW()",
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
            tx,
            tenant_id,
            ing.substitution_group_id,
            ing.substitution_group.as_deref(),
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
