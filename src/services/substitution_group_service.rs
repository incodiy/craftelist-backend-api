//! Dynamic master CRUD service for `substitution_groups` (`PRD-F-04`, `PRD-F-05`).
//! Maintains dual-column sync with deprecated text `substitution_group` on
//! `inventory_items` and `recipe_ingredients` inside the same database transaction.

use std::collections::HashMap;

use chrono::Utc;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::master_validation::{
    map_master_db_err, normalize_search, validate_opt_text_len, validate_text_len,
};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubstitutionGroupMemberPreviewDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub base_unit_code: String,
    pub reference_unit_cost: String,
    pub best_quote_unit_cost: Option<String>,
    pub best_supplier_name: Option<String>,
    pub quality_tier: String,
    pub substitution_ratio: String,
    pub compatibility_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SubstitutionGroupDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
    pub usage_count: i64,
    pub member_count: i64,
    pub members_preview: Vec<SubstitutionGroupMemberPreviewDto>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSubstitutionGroupRequest {
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateSubstitutionGroupRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub clear_description: Option<bool>,
    pub is_active: Option<bool>,
}

#[derive(Debug, sqlx::FromRow)]
struct SubGroupRow {
    id: Uuid,
    code: String,
    name: String,
    description: Option<String>,
    is_active: bool,
    usage_count: i64,
}

fn map_row(r: SubGroupRow) -> SubstitutionGroupDto {
    SubstitutionGroupDto {
        id: r.id,
        code: r.code,
        name: r.name,
        description: r.description,
        is_active: r.is_active,
        usage_count: r.usage_count,
        member_count: 0,
        members_preview: Vec::new(),
    }
}

async fn attach_member_previews(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    groups: &mut [SubstitutionGroupDto],
) -> AppResult<()> {
    if groups.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = groups.iter().map(|g| g.id).collect();
    let today = Utc::now().date_naive();
    #[derive(sqlx::FromRow)]
    struct PreviewRow {
        substitution_group_id: Uuid,
        inventory_item_id: Uuid,
        sku_code: String,
        name: String,
        base_unit_code: String,
        reference_unit_cost: Decimal,
        best_quote_unit_cost: Option<Decimal>,
        best_supplier_name: Option<String>,
        quality_tier: String,
        substitution_ratio: Decimal,
        compatibility_note: Option<String>,
    }
    let rows: Vec<PreviewRow> = sqlx::query_as(
        "SELECT m.substitution_group_id, ii.id AS inventory_item_id, ii.sku_code, ii.name, \
                bu.code AS base_unit_code, ii.reference_unit_cost, \
                bq.unit_price_base AS best_quote_unit_cost, bq.supplier_name AS best_supplier_name, \
                m.quality_tier::text AS quality_tier, m.substitution_ratio, m.compatibility_note \
         FROM inventory_item_substitution_groups m \
         JOIN inventory_items ii ON ii.id = m.inventory_item_id AND ii.tenant_id = m.tenant_id AND ii.deleted_at IS NULL \
         JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
         LEFT JOIN LATERAL ( \
             SELECT sip.unit_price_base, sup.name AS supplier_name \
             FROM supplier_item_prices sip \
             JOIN suppliers sup ON sup.id = sip.supplier_id AND sup.tenant_id = sip.tenant_id \
             WHERE sip.tenant_id = ii.tenant_id AND sip.inventory_item_id = ii.id \
               AND sip.deleted_at IS NULL AND sip.is_active = TRUE \
               AND (sip.expires_at IS NULL OR sip.expires_at >= $3) \
             ORDER BY sip.unit_price_base ASC LIMIT 1 \
         ) bq ON TRUE \
         WHERE m.tenant_id = $1 AND m.substitution_group_id = ANY($2) AND m.deleted_at IS NULL \
         ORDER BY m.quality_tier ASC, ii.sku_code ASC",
    )
    .bind(tenant_id)
    .bind(&ids)
    .bind(today)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut by_group: HashMap<Uuid, Vec<SubstitutionGroupMemberPreviewDto>> = HashMap::new();
    for r in rows {
        by_group
            .entry(r.substitution_group_id)
            .or_default()
            .push(SubstitutionGroupMemberPreviewDto {
                inventory_item_id: r.inventory_item_id,
                sku_code: r.sku_code,
                name: r.name,
                base_unit_code: r.base_unit_code,
                reference_unit_cost: r.reference_unit_cost.normalize().to_string(),
                best_quote_unit_cost: r.best_quote_unit_cost.map(|v| v.normalize().to_string()),
                best_supplier_name: r.best_supplier_name,
                quality_tier: r.quality_tier,
                substitution_ratio: r.substitution_ratio.normalize().to_string(),
                compatibility_note: r.compatibility_note,
            });
    }
    for g in groups.iter_mut() {
        let members = by_group.remove(&g.id).unwrap_or_default();
        g.member_count = members.len() as i64;
        g.members_preview = members;
    }
    Ok(())
}

pub fn normalize_code(raw: &str) -> AppResult<String> {
    let trimmed = validate_text_len("code", raw, 60)?;
    let upper = trimmed.to_ascii_uppercase().replace(' ', "_");
    if !upper
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(AppError::validation(
            "code",
            "Kode grup substitusi hanya boleh berisi huruf kapital, angka, '_' atau '-'",
        ));
    }
    Ok(upper)
}

const SEL_SUB_GROUP: &str = "SELECT sg.id, sg.code, sg.name, sg.description, sg.is_active, \
    (SELECT COUNT(DISTINCT x.item_id) FROM ( \
        SELECT ii.id AS item_id FROM inventory_items ii WHERE ii.tenant_id = sg.tenant_id AND ii.substitution_group_id = sg.id AND ii.deleted_at IS NULL \
        UNION \
        SELECT m.inventory_item_id AS item_id FROM inventory_item_substitution_groups m \
          JOIN inventory_items ii2 ON ii2.id = m.inventory_item_id AND ii2.tenant_id = m.tenant_id AND ii2.deleted_at IS NULL \
          WHERE m.tenant_id = sg.tenant_id AND m.substitution_group_id = sg.id AND m.deleted_at IS NULL \
    ) x) + \
    (SELECT COUNT(*) FROM recipe_ingredients ri WHERE ri.tenant_id = sg.tenant_id AND ri.substitution_group_id = sg.id AND ri.deleted_at IS NULL) + \
    (SELECT COUNT(*) FROM product_plan_lines ppl WHERE ppl.tenant_id = sg.tenant_id AND ppl.substitution_group_id = sg.id AND ppl.deleted_at IS NULL) AS usage_count \
    FROM substitution_groups sg";

pub async fn list_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    search: Option<&str>,
    page: u32,
    per_page: u32,
) -> AppResult<(Vec<SubstitutionGroupDto>, i64)> {
    let srch = normalize_search(search);
    let off = i64::from((page - 1) * per_page);
    let tot: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM substitution_groups sg \
         WHERE sg.tenant_id = $1 AND sg.deleted_at IS NULL \
           AND ($2::text IS NULL OR sg.code ILIKE $2 ESCAPE '\\' OR sg.name ILIKE $2 ESCAPE '\\')",
    )
    .bind(tenant_id)
    .bind(&srch)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_master_db_err)?;

    let sql = format!(
        "{SEL_SUB_GROUP} WHERE sg.tenant_id = $1 AND sg.deleted_at IS NULL \
         AND ($2::text IS NULL OR sg.code ILIKE $2 ESCAPE '\\' OR sg.name ILIKE $2 ESCAPE '\\') \
         ORDER BY sg.code ASC LIMIT $3 OFFSET $4"
    );
    let rows: Vec<SubGroupRow> = sqlx::query_as(&sql)
        .bind(tenant_id)
        .bind(&srch)
        .bind(i64::from(per_page))
        .bind(off)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_master_db_err)?;
    let mut out: Vec<SubstitutionGroupDto> = rows.into_iter().map(map_row).collect();
    attach_member_previews(tx, tenant_id, &mut out).await?;
    Ok((out, tot.0))
}

pub async fn get_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<Option<SubstitutionGroupDto>> {
    let sql = format!("{SEL_SUB_GROUP} WHERE sg.id = $1 AND sg.tenant_id = $2 AND sg.deleted_at IS NULL");
    let row: Option<SubGroupRow> = sqlx::query_as(&sql)
        .bind(id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_master_db_err)?;
    let Some(r) = row else {
        return Ok(None);
    };
    let mut dto = map_row(r);
    attach_member_previews(tx, tenant_id, std::slice::from_mut(&mut dto)).await?;
    Ok(Some(dto))
}

pub async fn create_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: CreateSubstitutionGroupRequest,
) -> AppResult<SubstitutionGroupDto> {
    let code = normalize_code(&req.code)?;
    let name = validate_text_len("name", &req.name, 120)?;
    let desc = validate_opt_text_len("description", req.description, 500)?;
    let active = req.is_active.unwrap_or(true);
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO substitution_groups (id, tenant_id, code, name, description, is_active) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&code)
    .bind(&name)
    .bind(&desc)
    .bind(active)
    .execute(&mut **tx)
    .await
    .map_err(map_master_db_err)?;
    get_in_tx(tx, tenant_id, id)
        .await?
        .ok_or_else(|| AppError::Internal("Gagal memuat grup substitusi baru".to_owned()))
}

pub async fn update_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
    req: UpdateSubstitutionGroupRequest,
) -> AppResult<Option<SubstitutionGroupDto>> {
    let existing: Option<(String,)> = sqlx::query_as(
        "SELECT code FROM substitution_groups WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_master_db_err)?;
    let Some((old_code,)) = existing else {
        return Ok(None);
    };

    let next_code = match req.code.as_deref() {
        Some(raw) => Some(normalize_code(raw)?),
        None => None,
    };
    let next_name = match req.name.as_deref() {
        Some(raw) => Some(validate_text_len("name", raw, 120)?),
        None => None,
    };
    let next_desc = validate_opt_text_len("description", req.description, 500)?;
    let clear_desc = req.clear_description.unwrap_or(false);

    sqlx::query(
        "UPDATE substitution_groups SET \
           code = COALESCE($3, code), \
           name = COALESCE($4, name), \
           description = CASE WHEN $5::boolean THEN NULL ELSE COALESCE($6, description) END, \
           is_active = COALESCE($7, is_active), \
           updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(&next_code)
    .bind(&next_name)
    .bind(clear_desc)
    .bind(&next_desc)
    .bind(req.is_active)
    .execute(&mut **tx)
    .await
    .map_err(map_master_db_err)?;

    if let Some(ref code) = next_code {
        if code != &old_code {
            sqlx::query(
                "UPDATE inventory_items SET substitution_group = $3, updated_at = NOW() \
                 WHERE tenant_id = $1 AND substitution_group_id = $2 AND deleted_at IS NULL",
            )
            .bind(tenant_id)
            .bind(id)
            .bind(code)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
            sqlx::query(
                "UPDATE recipe_ingredients SET substitution_group = $3, updated_at = NOW() \
                 WHERE tenant_id = $1 AND substitution_group_id = $2 AND deleted_at IS NULL",
            )
            .bind(tenant_id)
            .bind(id)
            .bind(code)
            .execute(&mut **tx)
            .await
            .map_err(map_db_err)?;
        }
    }
    get_in_tx(tx, tenant_id, id).await
}

pub async fn delete_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<bool> {
    let usage: (i64,) = sqlx::query_as(
        "SELECT (SELECT COUNT(DISTINCT x.item_id) FROM ( \
                    SELECT id AS item_id FROM inventory_items WHERE tenant_id = $1 AND substitution_group_id = $2 AND deleted_at IS NULL \
                    UNION \
                    SELECT m.inventory_item_id AS item_id FROM inventory_item_substitution_groups m \
                      JOIN inventory_items ii2 ON ii2.id = m.inventory_item_id AND ii2.tenant_id = m.tenant_id AND ii2.deleted_at IS NULL \
                      WHERE m.tenant_id = $1 AND m.substitution_group_id = $2 AND m.deleted_at IS NULL \
                ) x) + \
                (SELECT COUNT(*) FROM recipe_ingredients WHERE tenant_id = $1 AND substitution_group_id = $2 AND deleted_at IS NULL) + \
                (SELECT COUNT(*) FROM product_plan_lines WHERE tenant_id = $1 AND substitution_group_id = $2 AND deleted_at IS NULL)",
    )
    .bind(tenant_id)
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if usage.0 > 0 {
        return Err(AppError::Conflict(format!(
            "Grup substitusi masih dipakai oleh {} bahan, resep, atau rencana produk aktif",
            usage.0
        )));
    }
    let res = sqlx::query(
        "UPDATE substitution_groups SET deleted_at = NOW(), is_active = FALSE, updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(res.rows_affected() > 0)
}

/// Resolves an optional `substitution_group_id` OR deprecated text code to `(Option<Uuid>, Option<String>)`.
pub async fn resolve_dual_sub_group(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id_opt: Option<Uuid>,
    text_opt: Option<&str>,
) -> AppResult<(Option<Uuid>, Option<String>)> {
    if let Some(sg_id) = id_opt {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT code FROM substitution_groups WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(sg_id)
        .bind(tenant_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((code,)) = row else {
            return Err(AppError::validation(
                "substitution_group_id",
                "Grup substitusi tidak ditemukan pada tenant ini",
            ));
        };
        return Ok((Some(sg_id), Some(code)));
    }
    let Some(raw) = text_opt.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, None));
    };
    let code = normalize_code(raw)?;
    let existing: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, code FROM substitution_groups \
         WHERE tenant_id = $1 AND UPPER(code) = UPPER($2) AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(&code)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((eid, ecode)) = existing {
        return Ok((Some(eid), Some(ecode)));
    }
    Ok((None, Some(code)))
}

/// Used by CSV import to auto-upsert `substitution_groups` safely with partial unique index.
pub async fn ensure_sub_group_for_csv(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    raw_code: &str,
) -> AppResult<(Uuid, String)> {
    let code = normalize_code(raw_code)?;
    let display = code
        .replace('_', " ")
        .split_whitespace()
        .map(|w| {
            let mut cs = w.chars();
            match cs.next() {
                None => String::new(),
                Some(f) => f.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    sqlx::query(
        "INSERT INTO substitution_groups (id, tenant_id, code, name, is_active) \
         VALUES ($1, $2, $3, $4, TRUE) \
         ON CONFLICT (tenant_id, UPPER(code)) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(&code)
    .bind(&display)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let row: (Uuid, String) = sqlx::query_as(
        "SELECT id, code FROM substitution_groups \
         WHERE tenant_id = $1 AND UPPER(code) = UPPER($2) AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(&code)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(row)
}
