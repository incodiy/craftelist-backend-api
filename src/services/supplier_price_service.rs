//! Multi-supplier quote CRUD service (`supplier_item_prices`) and unit-cost conversion helper.

use std::collections::HashMap;

use chrono::NaiveDate;
use craftelist_core::{compute_unit_cost_from_pack, round_scale4};
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::catalog_service::{ensure_inventory_item_owned, ensure_unit_owned, insert_catalog_audit};
use crate::services::master_validation::validate_opt_text_len;
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec, parse_pos_dec};
use crate::services::supplier_price_types::{
    CreateSupplierItemPriceRequest, SupplierItemPriceDto, UpdateSupplierItemPriceRequest,
};

#[derive(Debug, sqlx::FromRow)]
struct PriceRow {
    id: Uuid,
    supplier_id: Uuid,
    supplier_code: String,
    supplier_name: String,
    inventory_item_id: Uuid,
    item_sku_code: String,
    item_name: String,
    base_unit_code: String,
    purchase_unit_id: Option<Uuid>,
    purchase_unit_code: Option<String>,
    pack_size_base_qty: Decimal,
    pack_price: Decimal,
    unit_price_base: Decimal,
    lead_time_days: Option<i32>,
    moq_pack_qty: Option<Decimal>,
    is_active: bool,
    quoted_at: NaiveDate,
    expires_at: Option<NaiveDate>,
    notes: Option<String>,
}

const SEL_PRICE: &str = "SELECT sip.id, sip.supplier_id, s.code AS supplier_code, s.name AS supplier_name, \
    sip.inventory_item_id, ii.sku_code AS item_sku_code, ii.name AS item_name, bu.code AS base_unit_code, \
    sip.purchase_unit_id, pu.code AS purchase_unit_code, sip.pack_size_base_qty, sip.pack_price, \
    sip.unit_price_base, sip.lead_time_days, sip.moq_pack_qty, sip.is_active, sip.quoted_at, \
    sip.expires_at, sip.notes \
    FROM supplier_item_prices sip \
    JOIN suppliers s ON s.id = sip.supplier_id AND s.tenant_id = sip.tenant_id \
    JOIN inventory_items ii ON ii.id = sip.inventory_item_id AND ii.tenant_id = sip.tenant_id \
    JOIN units bu ON bu.id = ii.base_unit_id AND bu.tenant_id = ii.tenant_id \
    LEFT JOIN units pu ON pu.id = sip.purchase_unit_id AND pu.tenant_id = sip.tenant_id";

fn map_price(r: PriceRow, today: NaiveDate) -> SupplierItemPriceDto {
    SupplierItemPriceDto {
        id: r.id,
        supplier_id: r.supplier_id,
        supplier_code: r.supplier_code,
        supplier_name: r.supplier_name,
        inventory_item_id: r.inventory_item_id,
        item_sku_code: r.item_sku_code,
        item_name: r.item_name,
        base_unit_code: r.base_unit_code,
        purchase_unit_id: r.purchase_unit_id,
        purchase_unit_code: r.purchase_unit_code,
        pack_size_base_qty: r.pack_size_base_qty.normalize().to_string(),
        pack_price: r.pack_price.normalize().to_string(),
        unit_price_base: r.unit_price_base.normalize().to_string(),
        lead_time_days: r.lead_time_days,
        moq_pack_qty: r.moq_pack_qty.map(|v| v.normalize().to_string()),
        is_active: r.is_active,
        is_expired: r.expires_at.is_some_and(|exp| exp < today),
        quoted_at: r.quoted_at,
        expires_at: r.expires_at,
        notes: r.notes,
    }
}

pub async fn ensure_supplier_owned(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    supplier_id: Uuid,
    field: &'static str,
) -> AppResult<()> {
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM suppliers WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(supplier_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if ok.is_none() {
        return Err(AppError::validation(field, "Supplier tidak ditemukan pada tenant ini"));
    }
    Ok(())
}

pub fn compute_unit_price_base(pack_price: Decimal, pack_size: Decimal) -> AppResult<Decimal> {
    compute_unit_cost_from_pack(pack_price, pack_size)
        .map_err(|e| AppError::validation("pack_size_base_qty", e.to_string()))
}

/// Upserts an active supplier quote for the item's preferred supplier inside the caller tx.
pub async fn upsert_preferred_quote_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    supplier_id: Uuid,
    inventory_item_id: Uuid,
    purchase_unit_id: Option<Uuid>,
    pack_size: Decimal,
    pack_price: Decimal,
) -> AppResult<Decimal> {
    let unit_price = compute_unit_price_base(pack_price, pack_size)?;
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM supplier_item_prices \
         WHERE tenant_id = $1 AND supplier_id = $2 AND inventory_item_id = $3 \
           AND deleted_at IS NULL AND is_active = TRUE \
         ORDER BY quoted_at DESC, created_at DESC LIMIT 1 FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(supplier_id)
    .bind(inventory_item_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;

    if let Some((qid,)) = existing {
        sqlx::query(
            "UPDATE supplier_item_prices \
             SET purchase_unit_id = COALESCE($2, purchase_unit_id), \
                 pack_size_base_qty = $3, pack_price = $4, unit_price_base = $5, \
                 quoted_at = $6, updated_at = NOW() \
             WHERE id = $1 AND tenant_id = $7",
        )
        .bind(qid)
        .bind(purchase_unit_id)
        .bind(pack_size)
        .bind(pack_price)
        .bind(unit_price)
        .bind(today)
        .bind(tenant_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    } else {
        sqlx::query(
            "INSERT INTO supplier_item_prices \
             (id, tenant_id, supplier_id, inventory_item_id, purchase_unit_id, \
              pack_size_base_qty, pack_price, unit_price_base, is_active, quoted_at, notes) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,TRUE,$9,'Disinkronkan dari Form Katalog Item')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(supplier_id)
        .bind(inventory_item_id)
        .bind(purchase_unit_id)
        .bind(pack_size)
        .bind(pack_price)
        .bind(unit_price)
        .bind(today)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }
    Ok(unit_price)
}

pub async fn load_unit_conversions_map(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<HashMap<(Uuid, Uuid), Decimal>> {
    let rows: Vec<(Uuid, Uuid, Decimal)> = sqlx::query_as(
        "SELECT from_unit_id, to_unit_id, factor FROM unit_conversions \
         WHERE tenant_id = $1 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let mut map = HashMap::with_capacity(rows.len() * 2);
    for (from_u, to_u, factor) in rows {
        if factor > Decimal::ZERO {
            map.insert((from_u, to_u), factor);
            map.entry((to_u, from_u)).or_insert(Decimal::ONE / factor);
        }
    }
    Ok(map)
}

/// Converts a per-source-unit cost into per-target-unit cost (`1 source = factor target`).
pub fn convert_unit_cost(
    cost_per_src: Decimal,
    src_unit_id: Uuid,
    target_unit_id: Uuid,
    conv_map: &HashMap<(Uuid, Uuid), Decimal>,
) -> Option<(Decimal, Decimal)> {
    if src_unit_id == target_unit_id {
        return Some((Decimal::ONE, cost_per_src));
    }
    let factor = conv_map.get(&(src_unit_id, target_unit_id)).copied()?;
    if factor <= Decimal::ZERO {
        return None;
    }
    Some((factor, round_scale4(cost_per_src / factor)))
}

pub async fn list_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    supplier_id: Option<Uuid>,
    inventory_item_id: Option<Uuid>,
    active_only: bool,
    page: u32,
    per_page: u32,
) -> AppResult<(Vec<SupplierItemPriceDto>, i64)> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let off = i64::from((page - 1) * per_page);
    let tot: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM supplier_item_prices sip \
         WHERE sip.tenant_id = $1 AND sip.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR sip.supplier_id = $2) \
           AND ($3::uuid IS NULL OR sip.inventory_item_id = $3) \
           AND (NOT $4::boolean OR (sip.is_active = TRUE AND (sip.expires_at IS NULL OR sip.expires_at >= $5)))",
    )
    .bind(tenant_id).bind(supplier_id).bind(inventory_item_id).bind(active_only).bind(today)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let sql = format!(
        "{SEL_PRICE} WHERE sip.tenant_id = $1 AND sip.deleted_at IS NULL \
         AND ($2::uuid IS NULL OR sip.supplier_id = $2) \
         AND ($3::uuid IS NULL OR sip.inventory_item_id = $3) \
         AND (NOT $4::boolean OR (sip.is_active = TRUE AND (sip.expires_at IS NULL OR sip.expires_at >= $5))) \
         ORDER BY sip.unit_price_base ASC, sip.quoted_at DESC LIMIT $6 OFFSET $7"
    );
    let rows: Vec<PriceRow> = sqlx::query_as(&sql)
        .bind(tenant_id).bind(supplier_id).bind(inventory_item_id).bind(active_only).bind(today)
        .bind(i64::from(per_page)).bind(off)
        .fetch_all(&mut **tx).await.map_err(map_db_err)?;
    Ok((rows.into_iter().map(|r| map_price(r, today)).collect(), tot.0))
}

pub async fn get_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    id: Uuid,
) -> AppResult<Option<SupplierItemPriceDto>> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let sql = format!("{SEL_PRICE} WHERE sip.id = $1 AND sip.tenant_id = $2 AND sip.deleted_at IS NULL");
    let row: Option<PriceRow> = sqlx::query_as(&sql)
        .bind(id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    Ok(row.map(|r| map_price(r, today)))
}

pub async fn create_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: CreateSupplierItemPriceRequest,
) -> AppResult<SupplierItemPriceDto> {
    ensure_supplier_owned(tx, tenant_id, req.supplier_id, "supplier_id").await?;
    ensure_inventory_item_owned(tx, tenant_id, req.inventory_item_id, "inventory_item_id").await?;
    if let Some(pu) = req.purchase_unit_id {
        ensure_unit_owned(tx, tenant_id, pu, "purchase_unit_id").await?;
    }
    let pack_size = match req.pack_size_base_qty.as_deref() {
        Some(s) if !s.trim().is_empty() => parse_pos_dec("pack_size_base_qty", s)?,
        _ => Decimal::ONE,
    };
    let pack_price = parse_non_neg_dec("pack_price", &req.pack_price)?;
    let unit_price_base = compute_unit_price_base(pack_price, pack_size)?;
    let moq = match req.moq_pack_qty.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_pos_dec("moq_pack_qty", s)?),
        _ => None,
    };
    if req.lead_time_days.is_some_and(|d| d < 0) {
        return Err(AppError::validation("lead_time_days", "Lead time tidak boleh negatif"));
    }
    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let quoted_at = req.quoted_at.unwrap_or(local_today);
    if req.expires_at.is_some_and(|e| e < quoted_at) {
        return Err(AppError::validation("expires_at", "Tanggal kedaluwarsa tidak boleh sebelum tanggal penawaran"));
    }
    let notes = validate_opt_text_len("notes", req.notes, 500)?;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO supplier_item_prices \
         (id, tenant_id, supplier_id, inventory_item_id, purchase_unit_id, pack_size_base_qty, \
          pack_price, unit_price_base, lead_time_days, moq_pack_qty, is_active, quoted_at, expires_at, notes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
    )
    .bind(id).bind(tenant_id).bind(req.supplier_id).bind(req.inventory_item_id)
    .bind(req.purchase_unit_id).bind(pack_size).bind(pack_price).bind(unit_price_base)
    .bind(req.lead_time_days).bind(moq).bind(req.is_active.unwrap_or(true))
    .bind(quoted_at).bind(req.expires_at).bind(&notes)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    insert_catalog_audit(
        tx, tenant_id, actor_user_id, "SUPPLIER_PRICE_CREATE", "supplier_item_prices", id,
        serde_json::json!({ "supplier_id": req.supplier_id, "inventory_item_id": req.inventory_item_id, "pack_price": pack_price.to_string(), "unit_price_base": unit_price_base.to_string() }),
    ).await?;
    get_in_tx(tx, tenant_id, id).await?.ok_or_else(|| AppError::Internal("Gagal memuat penawaran baru".to_owned()))
}

pub async fn update_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    id: Uuid,
    req: UpdateSupplierItemPriceRequest,
) -> AppResult<Option<SupplierItemPriceDto>> {
    let existing: Option<(Uuid, Decimal, Decimal, NaiveDate, Option<NaiveDate>)> = sqlx::query_as(
        "SELECT supplier_id, pack_size_base_qty, pack_price, quoted_at, expires_at \
         FROM supplier_item_prices WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some((_, ex_size, ex_price, ex_quoted, ex_exp)) = existing else {
        return Ok(None);
    };
    if let Some(sid) = req.supplier_id { ensure_supplier_owned(tx, tenant_id, sid, "supplier_id").await?; }
    if let Some(pu) = req.purchase_unit_id { ensure_unit_owned(tx, tenant_id, pu, "purchase_unit_id").await?; }
    let next_size = match req.pack_size_base_qty.as_deref() {
        Some(s) if !s.trim().is_empty() => parse_pos_dec("pack_size_base_qty", s)?,
        _ => ex_size,
    };
    let next_price = match req.pack_price.as_deref() {
        Some(s) if !s.trim().is_empty() => parse_non_neg_dec("pack_price", s)?,
        _ => ex_price,
    };
    let next_unit_price = compute_unit_price_base(next_price, next_size)?;
    let next_moq = match req.moq_pack_qty.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(parse_pos_dec("moq_pack_qty", s)?),
        _ => None,
    };
    if req.lead_time_days.is_some_and(|d| d < 0) {
        return Err(AppError::validation("lead_time_days", "Lead time tidak boleh negatif"));
    }
    let next_quoted = req.quoted_at.unwrap_or(ex_quoted);
    let next_exp = if req.clear_expires_at.unwrap_or(false) { None } else { req.expires_at.or(ex_exp) };
    if next_exp.is_some_and(|e| e < next_quoted) {
        return Err(AppError::validation("expires_at", "Tanggal kedaluwarsa tidak boleh sebelum tanggal penawaran"));
    }
    let notes = validate_opt_text_len("notes", req.notes, 500)?;
    sqlx::query(
        "UPDATE supplier_item_prices SET \
           supplier_id = COALESCE($3, supplier_id), \
           purchase_unit_id = CASE WHEN $4 THEN NULL ELSE COALESCE($5, purchase_unit_id) END, \
           pack_size_base_qty = $6, pack_price = $7, unit_price_base = $8, \
           lead_time_days = CASE WHEN $9 THEN NULL ELSE COALESCE($10, lead_time_days) END, \
           moq_pack_qty = CASE WHEN $11 THEN NULL ELSE COALESCE($12, moq_pack_qty) END, \
           is_active = COALESCE($13, is_active), \
           quoted_at = $14, expires_at = $15, \
           notes = CASE WHEN $16 THEN NULL ELSE COALESCE($17, notes) END, \
           updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id).bind(tenant_id).bind(req.supplier_id)
    .bind(req.clear_purchase_unit.unwrap_or(false)).bind(req.purchase_unit_id)
    .bind(next_size).bind(next_price).bind(next_unit_price)
    .bind(req.clear_lead_time.unwrap_or(false)).bind(req.lead_time_days)
    .bind(req.clear_moq.unwrap_or(false)).bind(next_moq)
    .bind(req.is_active).bind(next_quoted).bind(next_exp)
    .bind(req.clear_notes.unwrap_or(false)).bind(&notes)
    .execute(&mut **tx).await.map_err(map_db_err)?;
    insert_catalog_audit(
        tx, tenant_id, actor_user_id, "SUPPLIER_PRICE_UPDATE", "supplier_item_prices", id,
        serde_json::json!({ "old_pack_price": ex_price.to_string(), "new_pack_price": next_price.to_string(), "new_unit_price_base": next_unit_price.to_string() }),
    ).await?;
    get_in_tx(tx, tenant_id, id).await
}

pub async fn delete_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    id: Uuid,
) -> AppResult<bool> {
    let used: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM product_plan_lines WHERE tenant_id = $1 AND selected_supplier_price_id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id).bind(id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    if used.0 > 0 {
        return Err(AppError::Conflict("Penawaran masih dipilih pada baris rencana produk aktif; lepas atau nonaktifkan saja".to_owned()));
    }
    let res = sqlx::query(
        "UPDATE supplier_item_prices SET deleted_at = NOW(), is_active = FALSE, updated_at = NOW() \
         WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
    )
    .bind(id).bind(tenant_id).execute(&mut **tx).await.map_err(map_db_err)?;
    if res.rows_affected() > 0 {
        insert_catalog_audit(
            tx, tenant_id, actor_user_id, "SUPPLIER_PRICE_DELETE", "supplier_item_prices", id,
            serde_json::json!({}),
        ).await?;
    }
    Ok(res.rows_affected() > 0)
}
