use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::{non_empty, page_meta};
use crate::routes::recipe_dto::{
    fetch_recipe_ing_dtos, fetch_recipe_ing_dtos_batch, get_output_item_type,
    insert_recipe_ingredients, map_recipe, sync_recipe_ingredients, CloneRecipeRequest, RecipeDto,
    RecipeRow, UpsertRecipeRequest,
};
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::recipe_hpp_service::simulate_recipe_hpp_in_tx;
use crate::services::recipe_hpp_types::{
    map_db_err, parse_opt_dec, parse_pct, parse_pos_dec, validate_recipe_ingredients_depth,
    HppSimulateInput, HppSimulationDto, RecipeIngredientInput,
};
use crate::AppState;

const RECIPE_COLS: &str = "id, output_inventory_item_id, name, version, is_active, \
    base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
    ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, estimated_prep_minutes, bake_loss_pct";

fn validate_bake_loss(raw: Decimal) -> AppResult<Decimal> {
    if raw < Decimal::ZERO || raw >= Decimal::from(100) {
        return Err(AppError::validation("bake_loss_pct", "Susut panggang harus >= 0 dan < 100"));
    }
    Ok(raw)
}

fn validate_recipe_prep(raw: i32) -> AppResult<i32> {
    if !(0..=10080).contains(&raw) {
        return Err(AppError::validation(
            "estimated_prep_minutes",
            "Estimasi waktu produksi batch harus antara 0 hingga 10080 menit",
        ));
    }
    Ok(raw)
}

struct ParsedOverhead {
    mult: Decimal,
    yield_qty: Decimal,
    l_lo: Decimal,
    l_hi: Decimal,
    o_lo: Decimal,
    o_hi: Decimal,
    risk: Decimal,
    p_lo: Decimal,
    p_hi: Decimal,
}

struct ExistingOverhead {
    l_lo: Decimal,
    l_hi: Decimal,
    o_lo: Decimal,
    o_hi: Decimal,
    risk: Decimal,
    p_lo: Decimal,
    p_hi: Decimal,
}

fn parse_recipe_nums(
    req: &UpsertRecipeRequest,
    defaults: Option<ExistingOverhead>,
) -> AppResult<ParsedOverhead> {
    let d = defaults.unwrap_or(ExistingOverhead {
        l_lo: Decimal::from(20),
        l_hi: Decimal::from(30),
        o_lo: Decimal::from(10),
        o_hi: Decimal::from(20),
        risk: Decimal::from(5),
        p_lo: Decimal::from(30),
        p_hi: Decimal::from(50),
    });
    Ok(ParsedOverhead {
        mult: parse_pos_dec(
            "base_recipe_multiplier",
            req.base_recipe_multiplier.as_deref().unwrap_or("1"),
        )?,
        yield_qty: parse_pos_dec("expected_yield_qty", &req.expected_yield_qty)?,
        l_lo: parse_pct("labor_low_pct", req.labor_low_pct.as_deref(), d.l_lo)?,
        l_hi: parse_pct("labor_high_pct", req.labor_high_pct.as_deref(), d.l_hi)?,
        o_lo: parse_pct("ops_low_pct", req.ops_low_pct.as_deref(), d.o_lo)?,
        o_hi: parse_pct("ops_high_pct", req.ops_high_pct.as_deref(), d.o_hi)?,
        risk: parse_pct("risk_pct", req.risk_pct.as_deref(), d.risk)?,
        p_lo: parse_pct("profit_low_pct", req.profit_low_pct.as_deref(), d.p_lo)?,
        p_hi: parse_pct("profit_high_pct", req.profit_high_pct.as_deref(), d.p_hi)?,
    })
}

pub async fn list_recipes(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<MasterPaginationQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<RecipeDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let (p, pp, off) = normalize_pagination(&q);
    let sql = format!(
        "SELECT {RECIPE_COLS} FROM recipes WHERE tenant_id=$1 AND deleted_at IS NULL \
         ORDER BY created_at DESC LIMIT $2 OFFSET $3"
    );
    let (dtos, tot): (Vec<RecipeDto>, i64) = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let tot: (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM recipes WHERE tenant_id=$1 AND deleted_at IS NULL",
            )
            .bind(ctx.tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let rows: Vec<RecipeRow> = sqlx::query_as(&sql)
                .bind(ctx.tenant_id)
                .bind(i64::from(pp))
                .bind(i64::from(off))
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?;
            let ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
            let mut ing_map = fetch_recipe_ing_dtos_batch(&mut tx, ctx.tenant_id, &ids).await?;
            let out = rows
                .into_iter()
                .map(|r| {
                    let ings = ing_map.remove(&r.0).unwrap_or_default();
                    map_recipe(r, ings)
                })
                .collect();
            Ok(((out, tot.0), tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok_paginated(
        dtos,
        page_meta(p, pp, tot),
        "Daftar resep BOM",
    )))
}

pub async fn create_recipe(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<UpsertRecipeRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<RecipeDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let name = non_empty("name", &req.name)?;
    let n = parse_recipe_nums(&req, None)?;
    let est_prep = validate_recipe_prep(req.estimated_prep_minutes.unwrap_or(0))?;
    let bake_loss = validate_bake_loss(parse_opt_dec("bake_loss_pct", req.bake_loss_pct.as_deref())?.unwrap_or(Decimal::ZERO))?;
    let id = Uuid::now_v7();
    let sql = format!(
        "INSERT INTO recipes (id, tenant_id, output_inventory_item_id, name, version, is_active, \
         base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
         ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, estimated_prep_minutes, bake_loss_pct) \
         VALUES ($1,$2,$3,$4,$5,true,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) RETURNING {RECIPE_COLS}"
    );
    let dto: RecipeDto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let out_type =
                get_output_item_type(&mut tx, ctx.tenant_id, req.output_inventory_item_id).await?;
            validate_recipe_ingredients_depth(
                &mut tx,
                ctx.tenant_id,
                req.output_inventory_item_id,
                &out_type,
                &req.ingredients,
            )
            .await?;
            let ver: (i32,) = sqlx::query_as(
                "SELECT COALESCE(MAX(version), 0) + 1 FROM recipes \
                 WHERE tenant_id=$1 AND output_inventory_item_id=$2",
            )
            .bind(ctx.tenant_id)
            .bind(req.output_inventory_item_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let row: RecipeRow = sqlx::query_as(&sql)
                .bind(id)
                .bind(ctx.tenant_id)
                .bind(req.output_inventory_item_id)
                .bind(&name)
                .bind(ver.0)
                .bind(n.mult)
                .bind(n.yield_qty)
                .bind(n.l_lo)
                .bind(n.l_hi)
                .bind(n.o_lo)
                .bind(n.o_hi)
                .bind(n.risk)
                .bind(n.p_lo)
                .bind(n.p_hi)
                .bind(est_prep)
                .bind(bake_loss)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;
            insert_recipe_ingredients(&mut tx, ctx.tenant_id, id, &req.ingredients).await?;
            let ings = fetch_recipe_ing_dtos(&mut tx, ctx.tenant_id, id).await?;
            Ok((map_recipe(row, ings), tx))
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Resep BOM dibuat")),
    ))
}

pub async fn update_recipe(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Json(req): Json<UpsertRecipeRequest>,
) -> AppResult<Json<ApiEnvelope<RecipeDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let name = non_empty("name", &req.name)?;
    let req_prep = match req.estimated_prep_minutes {
        Some(m) => Some(validate_recipe_prep(m)?),
        None => None,
    };
    let req_loss = match parse_opt_dec("bake_loss_pct", req.bake_loss_pct.as_deref())? {
        Some(v) => Some(validate_bake_loss(v)?),
        None => None,
    };
    let sql = format!(
        "UPDATE recipes SET output_inventory_item_id=$3, name=$4, base_recipe_multiplier=$5, \
         expected_yield_qty=$6, labor_low_pct=$7, labor_high_pct=$8, ops_low_pct=$9, \
         ops_high_pct=$10, risk_pct=$11, profit_low_pct=$12, profit_high_pct=$13, \
         estimated_prep_minutes=COALESCE($14, estimated_prep_minutes), \
         bake_loss_pct=COALESCE($15, bake_loss_pct), updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING {RECIPE_COLS}"
    );
    let dto: Option<RecipeDto> = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let existing: Option<(
                Decimal,
                Decimal,
                Decimal,
                Decimal,
                Decimal,
                Decimal,
                Decimal,
            )> = sqlx::query_as(
                "SELECT labor_low_pct, labor_high_pct, ops_low_pct, ops_high_pct, \
                        risk_pct, profit_low_pct, profit_high_pct \
                 FROM recipes WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
            )
            .bind(recipe_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let Some(ex) = existing else {
                return Ok((None, tx));
            };
            let n = parse_recipe_nums(
                &req,
                Some(ExistingOverhead {
                    l_lo: ex.0,
                    l_hi: ex.1,
                    o_lo: ex.2,
                    o_hi: ex.3,
                    risk: ex.4,
                    p_lo: ex.5,
                    p_hi: ex.6,
                }),
            )?;
            let out_type =
                get_output_item_type(&mut tx, ctx.tenant_id, req.output_inventory_item_id).await?;
            validate_recipe_ingredients_depth(
                &mut tx,
                ctx.tenant_id,
                req.output_inventory_item_id,
                &out_type,
                &req.ingredients,
            )
            .await?;
            let row: Option<RecipeRow> = sqlx::query_as(&sql)
                .bind(recipe_id)
                .bind(ctx.tenant_id)
                .bind(req.output_inventory_item_id)
                .bind(&name)
                .bind(n.mult)
                .bind(n.yield_qty)
                .bind(n.l_lo)
                .bind(n.l_hi)
                .bind(n.o_lo)
                .bind(n.o_hi)
                .bind(n.risk)
                .bind(n.p_lo)
                .bind(n.p_hi)
                .bind(req_prep)
                .bind(req_loss)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
            let Some(r) = row else {
                return Ok((None, tx));
            };
            sync_recipe_ingredients(&mut tx, ctx.tenant_id, recipe_id, &req.ingredients).await?;
            let ings = fetch_recipe_ing_dtos(&mut tx, ctx.tenant_id, recipe_id).await?;
            Ok((Some(map_recipe(r, ings)), tx))
        },
    )
    .await?;
    let Some(res) = dto else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };
    Ok(Json(ApiEnvelope::ok(res, "Resep BOM diperbarui")))
}

pub async fn delete_recipe(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let n = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = sqlx::query(
                "UPDATE recipes SET deleted_at=NOW(), is_active=false, updated_at=NOW() \
                 WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(recipe_id)
            .bind(ctx.tenant_id)
            .execute(&mut *tx)
            .await
            .map_err(map_db_err)?;
            if res.rows_affected() > 0 {
                sqlx::query(
                    "UPDATE recipe_ingredients SET deleted_at=NOW(), updated_at=NOW() \
                     WHERE tenant_id=$1 AND recipe_id=$2 AND deleted_at IS NULL",
                )
                .bind(ctx.tenant_id)
                .bind(recipe_id)
                .execute(&mut *tx)
                .await
                .map_err(map_db_err)?;
            }
            Ok((res.rows_affected(), tx))
        },
    )
    .await?;
    if n == 0 {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok(
        serde_json::json!({ "deleted": true }),
        "Resep dihapus",
    )))
}

pub async fn clone_recipe(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Json(req): Json<CloneRecipeRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<RecipeDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let new_name = non_empty("new_name", &req.new_name)?;
    let new_id = Uuid::now_v7();
    let sel_sql = format!(
        "SELECT {RECIPE_COLS} FROM recipes WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL"
    );
    let ins_sql = format!(
        "INSERT INTO recipes (id, tenant_id, output_inventory_item_id, name, version, is_active, \
         base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
         ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, estimated_prep_minutes, bake_loss_pct) \
         VALUES ($1,$2,$3,$4,$5,true,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16) RETURNING {RECIPE_COLS}"
    );
    let dto: RecipeDto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let src: Option<RecipeRow> = sqlx::query_as(&sel_sql)
                .bind(recipe_id)
                .bind(ctx.tenant_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
            let Some(s) = src else {
                return Err(AppError::NotFound(
                    "Resep sumber tidak ditemukan".to_owned(),
                ));
            };
            let ing_inputs: Vec<RecipeIngredientInput> =
                fetch_recipe_ing_dtos(&mut tx, ctx.tenant_id, recipe_id)
                    .await?
                    .into_iter()
                    .map(|i| RecipeIngredientInput {
                        inventory_item_id: i.inventory_item_id,
                        qty_per_base_recipe: i.qty_per_base_recipe,
                        scales_with_yield: i.scales_with_yield,
                        is_packaging: i.is_packaging,
                        substitution_group: i.substitution_group,
                        substitution_group_id: i.substitution_group_id,
                    })
                    .collect();
            let out_type =
                get_output_item_type(&mut tx, ctx.tenant_id, req.target_output_inventory_item_id)
                    .await?;
            validate_recipe_ingredients_depth(
                &mut tx,
                ctx.tenant_id,
                req.target_output_inventory_item_id,
                &out_type,
                &ing_inputs,
            )
            .await?;
            let ver: (i32,) = sqlx::query_as(
                "SELECT COALESCE(MAX(version), 0) + 1 FROM recipes \
                 WHERE tenant_id=$1 AND output_inventory_item_id=$2",
            )
            .bind(ctx.tenant_id)
            .bind(req.target_output_inventory_item_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
            let row: RecipeRow = sqlx::query_as(&ins_sql)
                .bind(new_id)
                .bind(ctx.tenant_id)
                .bind(req.target_output_inventory_item_id)
                .bind(&new_name)
                .bind(ver.0)
                .bind(s.5)
                .bind(s.6)
                .bind(s.7)
                .bind(s.8)
                .bind(s.9)
                .bind(s.10)
                .bind(s.11)
                .bind(s.12)
                .bind(s.13)
                .bind(s.14)
                .bind(s.15)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;
            insert_recipe_ingredients(&mut tx, ctx.tenant_id, new_id, &ing_inputs).await?;
            let ings = fetch_recipe_ing_dtos(&mut tx, ctx.tenant_id, new_id).await?;
            Ok((map_recipe(row, ings), tx))
        },
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ApiEnvelope::ok(dto, "Resep berhasil dikloning")),
    ))
}

pub async fn simulate_recipe_hpp(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Json(req): Json<HppSimulateInput>,
) -> AppResult<Json<ApiEnvelope<HppSimulationDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let res = simulate_recipe_hpp_in_tx(&mut tx, ctx.tenant_id, recipe_id, &req).await?;
            Ok((res, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Simulasi HPP berhasil")))
}
