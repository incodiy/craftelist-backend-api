//! CRUD service for dynamic tenant-scoped `capex_categories` (`INV-9`, `Enh-28`).

use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::capex_types::{
    CapexCategoryDto, CreateCapexCategoryRequest, UpdateCapexCategoryRequest,
};
use crate::services::recipe_hpp_types::map_db_err;

type CatRow = (Uuid, String, String, Option<i32>, Decimal, bool, i64);

fn map_cat(r: CatRow) -> CapexCategoryDto {
    CapexCategoryDto {
        id: r.0,
        code: r.1,
        name: r.2,
        default_useful_life_months: r.3,
        default_salvage_pct: r.4,
        is_active: r.5,
        active_asset_count: r.6,
    }
}

fn validate_cat_defaults(life: Option<i32>, salvage_pct: Decimal) -> AppResult<()> {
    if let Some(m) = life {
        if !(1..=600).contains(&m) {
            return Err(AppError::validation(
                "default_useful_life_months",
                "Umur ekonomis default wajib 1–600 bulan",
            ));
        }
    }
    if salvage_pct < Decimal::ZERO || salvage_pct > Decimal::from(100) {
        return Err(AppError::validation(
            "default_salvage_pct",
            "Persentase residu default wajib 0–100%",
        ));
    }
    Ok(())
}

pub async fn list_capex_categories_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    include_inactive: bool,
) -> AppResult<Vec<CapexCategoryDto>> {
    let rows: Vec<CatRow> = sqlx::query_as(
        "SELECT cc.id, cc.code, cc.name, cc.default_useful_life_months, cc.default_salvage_pct, cc.is_active, \
                COUNT(ca.id) FILTER (WHERE ca.deleted_at IS NULL) AS active_cnt \
         FROM capex_categories cc \
         LEFT JOIN capex_assets ca ON ca.category_id = cc.id AND ca.tenant_id = cc.tenant_id \
         WHERE cc.tenant_id = $1 AND cc.deleted_at IS NULL AND ($2::bool OR cc.is_active = TRUE) \
         GROUP BY cc.id \
         ORDER BY cc.name ASC",
    )
    .bind(tenant_id)
    .bind(include_inactive)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(rows.into_iter().map(map_cat).collect())
}

pub async fn create_capex_category_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateCapexCategoryRequest,
) -> AppResult<CapexCategoryDto> {
    let code = ammonia::clean(req.code.trim()).to_ascii_uppercase();
    let name = ammonia::clean(req.name.trim());
    if code.is_empty() || code.len() > 40 {
        return Err(AppError::validation("code", "Kode kategori wajib 1–40 karakter"));
    }
    if name.is_empty() || name.len() > 120 {
        return Err(AppError::validation("name", "Nama kategori wajib 1–120 karakter"));
    }
    let salvage_pct = req.default_salvage_pct.unwrap_or(Decimal::ZERO).round_dp(2);
    validate_cat_defaults(req.default_useful_life_months, salvage_pct)?;

    let dup: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM capex_categories WHERE tenant_id=$1 AND UPPER(code)=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tenant_id)
    .bind(&code)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if dup.is_some() {
        return Err(AppError::Conflict(format!("Kode kategori '{code}' sudah digunakan")));
    }

    let id = Uuid::now_v7();
    let is_active = req.is_active.unwrap_or(true);
    sqlx::query(
        "INSERT INTO capex_categories \
            (id, tenant_id, code, name, default_useful_life_months, default_salvage_pct, is_active) \
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&code)
    .bind(&name)
    .bind(req.default_useful_life_months)
    .bind(salvage_pct)
    .bind(is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(CapexCategoryDto {
        id,
        code,
        name,
        default_useful_life_months: req.default_useful_life_months,
        default_salvage_pct: salvage_pct,
        is_active,
        active_asset_count: 0,
    })
}

pub async fn update_capex_category_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    cat_id: Uuid,
    req: &UpdateCapexCategoryRequest,
) -> AppResult<CapexCategoryDto> {
    let cur: Option<(String, String, Option<i32>, Decimal, bool)> = sqlx::query_as(
        "SELECT code, name, default_useful_life_months, default_salvage_pct, is_active \
         FROM capex_categories WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(cat_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let (cur_code, cur_name, cur_life, cur_salvage, cur_active) =
        cur.ok_or_else(|| AppError::NotFound("Kategori CapEx tidak ditemukan".to_owned()))?;

    let next_code = req
        .code
        .as_deref()
        .map(|s| ammonia::clean(s.trim()).to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or(cur_code.clone());
    let next_name = req
        .name
        .as_deref()
        .map(|s| ammonia::clean(s.trim()))
        .filter(|s| !s.is_empty())
        .unwrap_or(cur_name);
    let next_life = if req.clear_useful_life.unwrap_or(false) {
        None
    } else {
        req.default_useful_life_months.or(cur_life)
    };
    let next_salvage = req.default_salvage_pct.unwrap_or(cur_salvage).round_dp(2);
    let next_active = req.is_active.unwrap_or(cur_active);
    validate_cat_defaults(next_life, next_salvage)?;

    if next_code != cur_code {
        let dup: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM capex_categories WHERE tenant_id=$1 AND UPPER(code)=$2 AND id<>$3 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tenant_id)
        .bind(&next_code)
        .bind(cat_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        if dup.is_some() {
            return Err(AppError::Conflict(format!("Kode kategori '{next_code}' sudah digunakan")));
        }
    }

    sqlx::query(
        "UPDATE capex_categories SET code=$3, name=$4, default_useful_life_months=$5, \
                default_salvage_pct=$6, is_active=$7, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(cat_id)
    .bind(tenant_id)
    .bind(&next_code)
    .bind(&next_name)
    .bind(next_life)
    .bind(next_salvage)
    .bind(next_active)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let (cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM capex_assets WHERE tenant_id=$1 AND category_id=$2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(cat_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(CapexCategoryDto {
        id: cat_id,
        code: next_code,
        name: next_name,
        default_useful_life_months: next_life,
        default_salvage_pct: next_salvage,
        is_active: next_active,
        active_asset_count: cnt,
    })
}

pub async fn delete_capex_category_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    cat_id: Uuid,
) -> AppResult<()> {
    let (cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM capex_assets WHERE tenant_id=$1 AND category_id=$2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(cat_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if cnt > 0 {
        return Err(AppError::Conflict(format!(
            "Kategori masih dipakai oleh {cnt} aset aktif. Pindahkan aset atau nonaktifkan kategori."
        )));
    }
    let res = sqlx::query(
        "UPDATE capex_categories SET deleted_at=NOW(), is_active=FALSE, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(cat_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("Kategori CapEx tidak ditemukan".to_owned()));
    }
    Ok(())
}
