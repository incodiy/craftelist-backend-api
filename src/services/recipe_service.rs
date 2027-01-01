use rust_decimal::Decimal;
use serde_json::json;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::routes::master_routes::non_empty;
use crate::routes::recipe_dto::{
    fetch_recipe_ing_dtos_batch, fetch_recipe_meta_batch, get_output_item_type,
    insert_recipe_ingredients, map_recipe_full, RecipeDto, RecipeRow, UpsertRecipeRequest,
    RECIPE_COLS,
};
use crate::services::catalog_service::insert_catalog_audit;
use crate::services::master_validation::validate_opt_text_len;
use crate::services::recipe_hpp_types::{
    map_db_err, parse_opt_dec, parse_pct, parse_pos_dec, validate_overhead_bounds,
    validate_recipe_ingredients_depth,
};

#[derive(Clone, Copy)]
pub struct ExistingNums {
    pub mult: Decimal,
    pub l_lo: Decimal,
    pub l_hi: Decimal,
    pub o_lo: Decimal,
    pub o_hi: Decimal,
    pub risk: Decimal,
    pub p_lo: Decimal,
    pub p_hi: Decimal,
}

pub struct RecipeNums {
    pub mult: Decimal,
    pub yield_qty: Decimal,
    pub l_lo: Decimal,
    pub l_hi: Decimal,
    pub o_lo: Decimal,
    pub o_hi: Decimal,
    pub risk: Decimal,
    pub p_lo: Decimal,
    pub p_hi: Decimal,
}

pub fn parse_recipe_nums(
    req: &UpsertRecipeRequest,
    existing: Option<ExistingNums>,
) -> AppResult<RecipeNums> {
    let mult = match parse_opt_dec(
        "base_recipe_multiplier",
        req.base_recipe_multiplier.as_deref(),
    )? {
        Some(v) => v,
        None => existing.map(|e| e.mult).unwrap_or(Decimal::ONE),
    };
    if mult <= Decimal::ZERO {
        return Err(AppError::validation(
            "base_recipe_multiplier",
            "Skala resep harus lebih dari 0",
        ));
    }
    let yield_qty = parse_pos_dec("expected_yield_qty", &req.expected_yield_qty)?;
    let d_l_lo = existing.map(|e| e.l_lo).unwrap_or(Decimal::from(20));
    let d_l_hi = existing.map(|e| e.l_hi).unwrap_or(Decimal::from(30));
    let d_o_lo = existing.map(|e| e.o_lo).unwrap_or(Decimal::from(10));
    let d_o_hi = existing.map(|e| e.o_hi).unwrap_or(Decimal::from(20));
    let d_risk = existing.map(|e| e.risk).unwrap_or(Decimal::from(5));
    let d_p_lo = existing.map(|e| e.p_lo).unwrap_or(Decimal::from(30));
    let d_p_hi = existing.map(|e| e.p_hi).unwrap_or(Decimal::from(50));

    let l_lo = parse_pct("labor_low_pct", req.labor_low_pct.as_deref(), d_l_lo)?;
    let l_hi = parse_pct("labor_high_pct", req.labor_high_pct.as_deref(), d_l_hi)?;
    let o_lo = parse_pct("ops_low_pct", req.ops_low_pct.as_deref(), d_o_lo)?;
    let o_hi = parse_pct("ops_high_pct", req.ops_high_pct.as_deref(), d_o_hi)?;
    let risk = parse_pct("risk_pct", req.risk_pct.as_deref(), d_risk)?;
    let p_lo = parse_pct("profit_low_pct", req.profit_low_pct.as_deref(), d_p_lo)?;
    let p_hi = parse_pct("profit_high_pct", req.profit_high_pct.as_deref(), d_p_hi)?;
    validate_overhead_bounds(l_lo, l_hi, o_lo, o_hi, risk, p_lo, p_hi)?;
    Ok(RecipeNums {
        mult,
        yield_qty,
        l_lo,
        l_hi,
        o_lo,
        o_hi,
        risk,
        p_lo,
        p_hi,
    })
}

pub fn validate_recipe_prep(minutes: i32) -> AppResult<i32> {
    if !(0..=10080).contains(&minutes) {
        return Err(AppError::validation(
            "estimated_prep_minutes",
            "Estimasi produksi harus di antara 0 hingga 10080 menit",
        ));
    }
    Ok(minutes)
}

pub fn validate_bake_loss(pct: Decimal) -> AppResult<Decimal> {
    if pct < Decimal::ZERO || pct >= Decimal::from(100) {
        return Err(AppError::validation(
            "bake_loss_pct",
            "Susut panggang (%) harus >= 0 dan kurang dari 100",
        ));
    }
    Ok(pct)
}

pub(crate) async fn hydrate_recipe_one(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    row: RecipeRow,
    include_cost: bool,
) -> AppResult<RecipeDto> {
    let rid = row.id;
    let mut metas = fetch_recipe_meta_batch(tx, tenant_id, &[rid]).await?;
    let mut ings = fetch_recipe_ing_dtos_batch(tx, tenant_id, &[rid], include_cost).await?;
    let meta = metas
        .remove(&rid)
        .ok_or_else(|| AppError::NotFound("Item keluaran resep tidak ditemukan".to_owned()))?;
    Ok(map_recipe_full(
        row,
        meta,
        ings.remove(&rid).unwrap_or_default(),
        include_cost,
    ))
}

pub async fn archive_active_recipes_for_item_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    output_item_id: Uuid,
    exclude_recipe_id: Option<Uuid>,
) -> AppResult<Vec<(Uuid, i32)>> {
    let rows: Vec<(Uuid, i32)> = sqlx::query_as(
        "UPDATE recipes SET is_active = FALSE, updated_at = NOW() \
         WHERE tenant_id = $1 AND output_inventory_item_id = $2 \
           AND is_active = TRUE AND deleted_at IS NULL \
           AND ($3::uuid IS NULL OR id <> $3) \
         RETURNING id, version",
    )
    .bind(tenant_id)
    .bind(output_item_id)
    .bind(exclude_recipe_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(rows)
}

async fn count_active_parent_recipes(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    output_item_id: Uuid,
) -> AppResult<i64> {
    let cnt: (i64,) = sqlx::query_as(
        "SELECT COUNT(DISTINCT r.id) FROM recipe_ingredients ri \
         JOIN recipes r ON r.id = ri.recipe_id AND r.tenant_id = ri.tenant_id \
         WHERE ri.tenant_id = $1 AND ri.inventory_item_id = $2 \
           AND ri.deleted_at IS NULL AND r.deleted_at IS NULL AND r.is_active = TRUE",
    )
    .bind(tenant_id)
    .bind(output_item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(cnt.0)
}

pub async fn guard_delete_recipe_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    output_item_id: Uuid,
) -> AppResult<()> {
    let batch_cnt: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM production_batches \
         WHERE tenant_id = $1 AND recipe_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if batch_cnt.0 > 0 {
        return Err(AppError::Conflict(format!(
            "Resep tidak dapat dihapus karena dipakai oleh {} batch produksi historis. Arsipkan atau buat versi baru.",
            batch_cnt.0
        )));
    }
    let plan_cnt: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_plans \
         WHERE tenant_id = $1 AND launched_recipe_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(recipe_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if plan_cnt.0 > 0 {
        return Err(AppError::Conflict(
            "Resep terhubung sebagai hasil peluncuran Product Studio dan tidak dapat dihapus."
                .to_owned(),
        ));
    }
    let is_active: Option<(bool,)> = sqlx::query_as(
        "SELECT is_active FROM recipes WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if is_active.is_some_and(|(a,)| a) {
        let parent_cnt = count_active_parent_recipes(tx, tenant_id, output_item_id).await?;
        if parent_cnt > 0 {
            return Err(AppError::Conflict(format!(
                "Sub-resep aktif ini sedang dipakai oleh {} resep induk. Aktifkan versi lain atau lepaskan dari resep induk terlebih dahulu.",
                parent_cnt
            )));
        }
    }
    Ok(())
}

pub async fn get_recipe_detail_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    recipe_id: Uuid,
    include_cost: bool,
) -> AppResult<RecipeDto> {
    let sql = format!(
        "SELECT {RECIPE_COLS} FROM recipes WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL"
    );
    let row: Option<RecipeRow> = sqlx::query_as(&sql)
        .bind(recipe_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
    let Some(r) = row else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };
    hydrate_recipe_one(tx, tenant_id, r, include_cost).await
}

pub async fn create_recipe_revision_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    source_recipe_id: Uuid,
    req: &UpsertRecipeRequest,
    include_cost: bool,
) -> AppResult<RecipeDto> {
    let name = non_empty("name", &req.name)?;
    let change_note = validate_opt_text_len("change_note", req.change_note.clone(), 500)?;
    let src: Option<RecipeRow> = sqlx::query_as(&format!(
        "SELECT {RECIPE_COLS} FROM recipes WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE"
    ))
    .bind(source_recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some(s) = src else {
        return Err(AppError::NotFound("Resep sumber tidak ditemukan".to_owned()));
    };
    let n = parse_recipe_nums(
        req,
        Some(ExistingNums {
            mult: s.base_recipe_multiplier,
            l_lo: s.labor_low_pct,
            l_hi: s.labor_high_pct,
            o_lo: s.ops_low_pct,
            o_hi: s.ops_high_pct,
            risk: s.risk_pct,
            p_lo: s.profit_low_pct,
            p_hi: s.profit_high_pct,
        }),
    )?;
    let est_prep = match req.estimated_prep_minutes {
        Some(m) => validate_recipe_prep(m)?,
        None => s.estimated_prep_minutes,
    };
    let bake_loss = match parse_opt_dec("bake_loss_pct", req.bake_loss_pct.as_deref())? {
        Some(v) => validate_bake_loss(v)?,
        None => s.bake_loss_pct,
    };
    let out_type = get_output_item_type(tx, tenant_id, req.output_inventory_item_id).await?;
    validate_recipe_ingredients_depth(tx, tenant_id, req.output_inventory_item_id, &out_type, &req.ingredients).await?;
    let archived = archive_active_recipes_for_item_in_tx(tx, tenant_id, req.output_inventory_item_id, None).await?;
    let ver: (i32,) = sqlx::query_as(
        "SELECT COALESCE(MAX(version), 0) + 1 FROM recipes WHERE tenant_id = $1 AND output_inventory_item_id = $2",
    )
    .bind(tenant_id)
    .bind(req.output_inventory_item_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let new_id = Uuid::now_v7();
    let sql = format!(
        "INSERT INTO recipes (id, tenant_id, output_inventory_item_id, name, version, is_active, \
         base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
         ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
         estimated_prep_minutes, bake_loss_pct, previous_recipe_id, change_note, created_by_user_id) \
         VALUES ($1,$2,$3,$4,$5,TRUE,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19) \
         RETURNING {RECIPE_COLS}"
    );
    let row: RecipeRow = sqlx::query_as(&sql)
        .bind(new_id).bind(tenant_id).bind(req.output_inventory_item_id).bind(&name).bind(ver.0)
        .bind(n.mult).bind(n.yield_qty).bind(n.l_lo).bind(n.l_hi).bind(n.o_lo).bind(n.o_hi)
        .bind(n.risk).bind(n.p_lo).bind(n.p_hi).bind(est_prep).bind(bake_loss)
        .bind(source_recipe_id).bind(&change_note).bind(user_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db_err)?;
    insert_recipe_ingredients(tx, tenant_id, new_id, &req.ingredients).await?;
    insert_catalog_audit(
        tx, tenant_id, user_id, "RECIPE_REVISION_CREATE", "recipes", new_id,
        json!({
            "source_recipe_id": source_recipe_id,
            "source_version": s.version,
            "new_version": ver.0,
            "archived_ids": archived.iter().map(|a| a.0).collect::<Vec<_>>(),
            "change_note": change_note,
            "ingredient_count": req.ingredients.len(),
        }),
    )
    .await?;
    hydrate_recipe_one(tx, tenant_id, row, include_cost).await
}

pub async fn activate_recipe_version_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    recipe_id: Uuid,
    reason: Option<String>,
    include_cost: bool,
) -> AppResult<RecipeDto> {
    let reason = validate_opt_text_len("reason", reason, 500)?;
    let target: Option<(Uuid, i32, String)> = sqlx::query_as(
        "SELECT output_inventory_item_id, version, name FROM recipes \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((out_id, ver, rname)) = target else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };
    let archived = archive_active_recipes_for_item_in_tx(tx, tenant_id, out_id, Some(recipe_id)).await?;
    let row: RecipeRow = sqlx::query_as(&format!(
        "UPDATE recipes SET is_active = TRUE, updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL RETURNING {RECIPE_COLS}"
    ))
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    insert_catalog_audit(
        tx, tenant_id, user_id, "RECIPE_ACTIVATE", "recipes", recipe_id,
        json!({
            "name": rname,
            "activated_version": ver,
            "archived_ids": archived.iter().map(|a| a.0).collect::<Vec<_>>(),
            "archived_versions": archived.iter().map(|a| a.1).collect::<Vec<_>>(),
            "reason": reason,
        }),
    )
    .await?;
    hydrate_recipe_one(tx, tenant_id, row, include_cost).await
}

pub async fn toggle_recipe_active_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    recipe_id: Uuid,
    is_active: bool,
    reason: Option<String>,
    include_cost: bool,
) -> AppResult<RecipeDto> {
    let reason = validate_opt_text_len("reason", reason, 500)?;
    let target: Option<(Uuid, i32, bool, String)> = sqlx::query_as(
        "SELECT output_inventory_item_id, version, is_active, name FROM recipes \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((out_id, ver, was_active, rname)) = target else {
        return Err(AppError::NotFound("Resep tidak ditemukan".to_owned()));
    };
    if is_active {
        return activate_recipe_version_in_tx(tx, tenant_id, user_id, recipe_id, reason, include_cost).await;
    }
    if was_active {
        let parent_cnt = count_active_parent_recipes(tx, tenant_id, out_id).await?;
        if parent_cnt > 0 {
            return Err(AppError::Conflict(format!(
                "Sub-resep aktif ini sedang dipakai oleh {} resep induk dan tidak dapat dinonaktifkan sebelum diganti.",
                parent_cnt
            )));
        }
    }
    let row: RecipeRow = sqlx::query_as(&format!(
        "UPDATE recipes SET is_active = FALSE, updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL RETURNING {RECIPE_COLS}"
    ))
    .bind(recipe_id)
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    insert_catalog_audit(
        tx, tenant_id, user_id, "RECIPE_TOGGLE_ACTIVE", "recipes", recipe_id,
        json!({ "name": rname, "version": ver, "is_active": false, "reason": reason }),
    )
    .await?;
    hydrate_recipe_one(tx, tenant_id, row, include_cost).await
}
