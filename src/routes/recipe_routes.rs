use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use rust_decimal::Decimal;
use serde_json::json;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::routes::master_routes::{non_empty, page_meta};
use crate::routes::recipe_dto::{
    fetch_recipe_ing_dtos_scoped, get_output_item_type, insert_recipe_ingredients,
    sync_recipe_ingredients, CloneRecipeRequest, RecipeDto, RecipeListQuery, RecipeRow,
    UpsertRecipeRequest, RECIPE_COLS,
};
use crate::services::catalog_service::insert_catalog_audit;
use crate::services::master_service::{normalize_pagination, MasterPaginationQuery};
use crate::services::master_validation::validate_opt_text_len;
use crate::services::recipe_hpp_service::simulate_recipe_hpp_in_tx;
use crate::services::recipe_hpp_types::{
    map_db_err, parse_opt_dec, validate_recipe_ingredients_depth, HppSimulateInput,
    HppSimulationDto, RecipeIngredientInput,
};
use crate::services::recipe_query_service::list_recipes_filtered_in_tx;
use crate::services::recipe_service::{
    archive_active_recipes_for_item_in_tx, create_recipe_revision_in_tx,
    guard_delete_recipe_in_tx, hydrate_recipe_one, parse_recipe_nums,
    validate_bake_loss, validate_recipe_prep, ExistingNums,
};
use crate::services::tenant_rbac_service::{
    can_view_catalog_costs_in_tx, ensure_catalog_manage_in_tx,
};
use crate::AppState;

pub async fn list_recipes(
    State(st): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<RecipeListQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<RecipeDto>>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let (p, pp, _) = normalize_pagination(&MasterPaginationQuery { page: q.page, per_page: q.per_page });
    let (dtos, tot): (Vec<RecipeDto>, i64) =
        with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
            let include_cost =
                can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                    .await?;
            let res = list_recipes_filtered_in_tx(&mut tx, ctx.tenant_id, &q, p, pp, include_cost).await?;
            Ok((res, tx))
        })
        .await?;
    Ok(Json(ApiEnvelope::ok_paginated(dtos, page_meta(p, pp, tot), "Daftar resep BOM")))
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
    let bake_loss = validate_bake_loss(
        parse_opt_dec("bake_loss_pct", req.bake_loss_pct.as_deref())?.unwrap_or(Decimal::ZERO),
    )?;
    let change_note = validate_opt_text_len("change_note", req.change_note.clone(), 500)?;
    let id = Uuid::now_v7();
    let sql = format!(
        "INSERT INTO recipes (id, tenant_id, output_inventory_item_id, name, version, is_active, \
         base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
         ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
         estimated_prep_minutes, bake_loss_pct, change_note, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,TRUE,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18) \
         RETURNING {RECIPE_COLS}"
    );
    let dto: RecipeDto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
        let include_cost =
            can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
        let out_type = get_output_item_type(&mut tx, ctx.tenant_id, req.output_inventory_item_id).await?;
        validate_recipe_ingredients_depth(
            &mut tx, ctx.tenant_id, req.output_inventory_item_id, &out_type, &req.ingredients,
        )
        .await?;
        let archived = archive_active_recipes_for_item_in_tx(&mut tx, ctx.tenant_id, req.output_inventory_item_id, None).await?;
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
            .bind(id).bind(ctx.tenant_id).bind(req.output_inventory_item_id).bind(&name).bind(ver.0)
            .bind(n.mult).bind(n.yield_qty).bind(n.l_lo).bind(n.l_hi).bind(n.o_lo).bind(n.o_hi)
            .bind(n.risk).bind(n.p_lo).bind(n.p_hi).bind(est_prep).bind(bake_loss)
            .bind(&change_note).bind(ctx.user.user_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;
        insert_recipe_ingredients(&mut tx, ctx.tenant_id, id, &req.ingredients).await?;
        insert_catalog_audit(
            &mut tx, ctx.tenant_id, ctx.user.user_id, "RECIPE_CREATE", "recipes", id,
            json!({ "name": name, "version": ver.0, "archived_ids": archived.iter().map(|a| a.0).collect::<Vec<_>>(), "ingredient_count": req.ingredients.len() }),
        )
        .await?;
        Ok((hydrate_recipe_one(&mut tx, ctx.tenant_id, row, include_cost).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Resep BOM dibuat"))))
}

type ExistingRecipeLock = (
    Uuid,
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
    let change_note = validate_opt_text_len("change_note", req.change_note.clone(), 500)?;
    let sql = format!(
        "UPDATE recipes SET output_inventory_item_id=$3, name=$4, base_recipe_multiplier=$5, \
         expected_yield_qty=$6, labor_low_pct=$7, labor_high_pct=$8, ops_low_pct=$9, \
         ops_high_pct=$10, risk_pct=$11, profit_low_pct=$12, profit_high_pct=$13, \
         estimated_prep_minutes=COALESCE($14, estimated_prep_minutes), \
         bake_loss_pct=COALESCE($15, bake_loss_pct), \
         change_note=COALESCE($16, change_note), updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL RETURNING {RECIPE_COLS}"
    );
    let dto: Option<RecipeDto> = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
        let include_cost =
            can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
        let existing: Option<ExistingRecipeLock> =
            sqlx::query_as(
                "SELECT output_inventory_item_id, base_recipe_multiplier, labor_low_pct, labor_high_pct, \
                        ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
                        estimated_prep_minutes, bake_loss_pct \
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

        // Preserve historical production batch integrity: auto-create immutable revision if referenced.
        let batch_cnt: (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM production_batches WHERE tenant_id=$1 AND recipe_id=$2 AND deleted_at IS NULL",
        )
        .bind(ctx.tenant_id)
        .bind(recipe_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if batch_cnt.0 > 0 {
            let rev = create_recipe_revision_in_tx(&mut tx, ctx.tenant_id, ctx.user.user_id, recipe_id, &req, include_cost).await?;
            return Ok((Some(rev), tx));
        }

        let n = parse_recipe_nums(
            &req,
            Some(ExistingNums {
                mult: ex.1, l_lo: ex.2, l_hi: ex.3, o_lo: ex.4, o_hi: ex.5, risk: ex.6, p_lo: ex.7, p_hi: ex.8,
            }),
        )?;
        let out_type = get_output_item_type(&mut tx, ctx.tenant_id, req.output_inventory_item_id).await?;
        validate_recipe_ingredients_depth(
            &mut tx, ctx.tenant_id, req.output_inventory_item_id, &out_type, &req.ingredients,
        )
        .await?;
        if req.output_inventory_item_id != ex.0 {
            archive_active_recipes_for_item_in_tx(&mut tx, ctx.tenant_id, req.output_inventory_item_id, Some(recipe_id)).await?;
        }
        let row: Option<RecipeRow> = sqlx::query_as(&sql)
            .bind(recipe_id).bind(ctx.tenant_id).bind(req.output_inventory_item_id).bind(&name)
            .bind(n.mult).bind(n.yield_qty).bind(n.l_lo).bind(n.l_hi).bind(n.o_lo).bind(n.o_hi)
            .bind(n.risk).bind(n.p_lo).bind(n.p_hi).bind(req_prep).bind(req_loss).bind(&change_note)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;
        let Some(r) = row else {
            return Ok((None, tx));
        };
        sync_recipe_ingredients(&mut tx, ctx.tenant_id, recipe_id, &req.ingredients).await?;
        insert_catalog_audit(
            &mut tx, ctx.tenant_id, ctx.user.user_id, "RECIPE_UPDATE", "recipes", recipe_id,
            json!({
                "name": name,
                "old_mult": ex.1.normalize().to_string(),
                "new_mult": n.mult.normalize().to_string(),
                "old_bake_loss": ex.10.normalize().to_string(),
                "new_bake_loss": r.bake_loss_pct.normalize().to_string(),
                "change_note": change_note,
                "ingredient_count": req.ingredients.len(),
            }),
        )
        .await?;
        Ok((Some(hydrate_recipe_one(&mut tx, ctx.tenant_id, r, include_cost).await?), tx))
    })
    .await?;
    let Some(res) = dto else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };
    let msg = if res.id != recipe_id {
        "Resep memiliki histori produksi — versi baru otomatis disimpan & versi lama diarsipkan"
    } else {
        "Resep BOM diperbarui"
    };
    Ok(Json(ApiEnvelope::ok(res, msg)))
}

pub async fn delete_recipe(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let deleted = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
        let cur: Option<(Uuid, String, i32)> = sqlx::query_as(
            "SELECT output_inventory_item_id, name, version FROM recipes \
             WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
        )
        .bind(recipe_id)
        .bind(ctx.tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        let Some((out_id, rname, rver)) = cur else {
            return Ok((false, tx));
        };
        guard_delete_recipe_in_tx(&mut tx, ctx.tenant_id, recipe_id, out_id).await?;
        sqlx::query(
            "UPDATE recipes SET deleted_at=NOW(), is_active=FALSE, updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(recipe_id)
        .bind(ctx.tenant_id)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        sqlx::query(
            "UPDATE recipe_ingredients SET deleted_at=NOW(), updated_at=NOW() \
             WHERE tenant_id=$1 AND recipe_id=$2 AND deleted_at IS NULL",
        )
        .bind(ctx.tenant_id)
        .bind(recipe_id)
        .execute(&mut *tx)
        .await
        .map_err(map_db_err)?;
        insert_catalog_audit(
            &mut tx, ctx.tenant_id, ctx.user.user_id, "RECIPE_DELETE", "recipes", recipe_id,
            json!({ "name": rname, "version": rver }),
        )
        .await?;
        Ok((true, tx))
    })
    .await?;
    if !deleted {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok(json!({ "deleted": true }), "Resep dihapus")))
}

pub async fn clone_recipe(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Json(req): Json<CloneRecipeRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<RecipeDto>>)> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let new_name = non_empty("new_name", &req.new_name)?;
    let change_note = validate_opt_text_len("change_note", req.change_note.clone(), 500)?;
    let new_id = Uuid::now_v7();
    let sel_sql = format!("SELECT {RECIPE_COLS} FROM recipes WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL");
    let ins_sql = format!(
        "INSERT INTO recipes (id, tenant_id, output_inventory_item_id, name, version, is_active, \
         base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
         ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
         estimated_prep_minutes, bake_loss_pct, previous_recipe_id, change_note, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,TRUE,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19) \
         RETURNING {RECIPE_COLS}"
    );
    let dto: RecipeDto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
        let include_cost =
            can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin)
                .await?;
        let src: Option<RecipeRow> = sqlx::query_as(&sel_sql).bind(recipe_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
        let Some(s) = src else {
            return Err(AppError::NotFound("Resep sumber tidak ditemukan".to_owned()));
        };
        let ing_inputs: Vec<RecipeIngredientInput> = fetch_recipe_ing_dtos_scoped(&mut tx, ctx.tenant_id, recipe_id, false)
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
        let out_type = get_output_item_type(&mut tx, ctx.tenant_id, req.target_output_inventory_item_id).await?;
        validate_recipe_ingredients_depth(&mut tx, ctx.tenant_id, req.target_output_inventory_item_id, &out_type, &ing_inputs).await?;
        let archived = archive_active_recipes_for_item_in_tx(&mut tx, ctx.tenant_id, req.target_output_inventory_item_id, None).await?;
        let ver: (i32,) = sqlx::query_as(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM recipes WHERE tenant_id=$1 AND output_inventory_item_id=$2",
        )
        .bind(ctx.tenant_id).bind(req.target_output_inventory_item_id).fetch_one(&mut *tx).await.map_err(map_db_err)?;
        let row: RecipeRow = sqlx::query_as(&ins_sql)
            .bind(new_id).bind(ctx.tenant_id).bind(req.target_output_inventory_item_id).bind(&new_name).bind(ver.0)
            .bind(s.base_recipe_multiplier).bind(s.expected_yield_qty).bind(s.labor_low_pct).bind(s.labor_high_pct)
            .bind(s.ops_low_pct).bind(s.ops_high_pct).bind(s.risk_pct).bind(s.profit_low_pct).bind(s.profit_high_pct)
            .bind(s.estimated_prep_minutes).bind(s.bake_loss_pct)
            .bind(recipe_id).bind(&change_note).bind(ctx.user.user_id)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
        insert_recipe_ingredients(&mut tx, ctx.tenant_id, new_id, &ing_inputs).await?;
        insert_catalog_audit(
            &mut tx, ctx.tenant_id, ctx.user.user_id, "RECIPE_CLONE", "recipes", new_id,
            json!({ "source_recipe_id": recipe_id, "new_name": new_name, "version": ver.0, "archived_ids": archived.iter().map(|a| a.0).collect::<Vec<_>>() }),
        ).await?;
        Ok((hydrate_recipe_one(&mut tx, ctx.tenant_id, row, include_cost).await?, tx))
    })
    .await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Resep berhasil dikloning"))))
}

pub async fn simulate_recipe_hpp(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(recipe_id): Path<Uuid>,
    Json(req): Json<HppSimulateInput>,
) -> AppResult<Json<ApiEnvelope<HppSimulationDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN])?;
    let dto = with_tenant_tx(&st.pg, ctx.tenant_id, ctx.user.user_id, move |mut tx| async move {
        if !can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await? {
            return Err(AppError::Forbidden(
                "Simulasi HPP memerlukan izin 'catalog.view_costs'. OWNER dapat mengaturnya di Pengaturan Staf & RBAC.".to_owned(),
            ));
        }
        let res = simulate_recipe_hpp_in_tx(&mut tx, ctx.tenant_id, recipe_id, &req).await?;
        Ok((res, tx))
    })
    .await?;
    Ok(Json(ApiEnvelope::ok(dto, "Simulasi HPP berhasil")))
}
