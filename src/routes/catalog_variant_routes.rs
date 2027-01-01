use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::ApiEnvelope;
use crate::routes::master_routes::non_empty;
use crate::services::catalog_service::{
    ensure_inventory_item_owned, guard_delete_variant, insert_catalog_audit,
};
use crate::services::recipe_hpp_service::simulate_recipe_hpp_in_tx;
use crate::services::recipe_hpp_types::{
    map_db_err, norm_opt_str, parse_non_neg_dec, parse_opt_dec, HppSimulateInput,
};
use crate::services::tenant_rbac_service::{can_view_catalog_costs_in_tx, ensure_catalog_manage_in_tx};
use crate::AppState;

const VALID_MODES: &[&str] = &["MADE_TO_STOCK", "MADE_TO_ORDER_PO", "HYBRID"];

pub(crate) type VariantRow = (
    Uuid,
    Uuid,
    String,
    String,
    Option<String>,
    Uuid,
    String,
    i32,
    Decimal,
    Option<Decimal>,
    i32,
    i32,
    bool,
);

#[derive(Debug, Serialize, ToSchema)]
pub struct ProductVariantDto {
    pub id: Uuid,
    pub product_id: Uuid,
    pub sku_code: String,
    pub name: String,
    pub barcode: Option<String>,
    pub linked_inventory_item_id: Uuid,
    pub product_fulfillment_mode: String,
    pub po_quota_weight: i32,
    pub selling_price: String,
    pub weight_gram: Option<String>,
    pub prep_time_minutes: i32,
    pub po_lead_time_hours: i32,
    pub is_active: bool,
    pub live_hpp_murni_low: Option<String>,
    pub is_margin_eroded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_qty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_stock_alert: Option<String>,
    pub has_expiring_soon: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateProductVariantRequest {
    pub sku_code: String,
    pub name: String,
    pub barcode: Option<String>,
    pub linked_inventory_item_id: Uuid,
    pub product_fulfillment_mode: Option<String>,
    pub po_quota_weight: Option<i32>,
    pub selling_price: String,
    pub weight_gram: Option<String>,
    pub prep_time_minutes: Option<i32>,
    pub po_lead_time_hours: Option<i32>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateProductVariantRequest {
    pub sku_code: Option<String>,
    pub name: Option<String>,
    pub barcode: Option<String>,
    pub linked_inventory_item_id: Option<Uuid>,
    pub product_fulfillment_mode: Option<String>,
    pub po_quota_weight: Option<i32>,
    pub selling_price: Option<String>,
    pub weight_gram: Option<String>,
    #[serde(default)]
    pub clear_barcode: Option<bool>,
    #[serde(default)]
    pub clear_weight_gram: Option<bool>,
    pub prep_time_minutes: Option<i32>,
    pub po_lead_time_hours: Option<i32>,
    pub is_active: Option<bool>,
}

fn validate_prep_time(raw: i32) -> AppResult<i32> {
    if !(0..=1440).contains(&raw) {
        return Err(AppError::validation(
            "prep_time_minutes",
            "Estimasi waktu saji harus antara 0 hingga 1440 menit",
        ));
    }
    Ok(raw)
}

fn validate_po_lead_time(raw: i32) -> AppResult<i32> {
    if !(0..=720).contains(&raw) {
        return Err(AppError::validation(
            "po_lead_time_hours",
            "Lead time Pre-Order harus antara 0 hingga 720 jam",
        ));
    }
    Ok(raw)
}

pub(crate) fn validate_fulfillment_mode(raw: Option<&str>) -> AppResult<String> {
    let m = raw.unwrap_or("HYBRID").trim().to_ascii_uppercase();
    if VALID_MODES.contains(&m.as_str()) {
        Ok(m)
    } else {
        Err(AppError::validation(
            "product_fulfillment_mode",
            "Mode pemenuhan harus MADE_TO_STOCK, MADE_TO_ORDER_PO, atau HYBRID",
        ))
    }
}

async fn map_variant_with_recipe(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    r: VariantRow,
    include_cost: bool,
    active_recipe_id: Option<Uuid>,
) -> AppResult<ProductVariantDto> {
    let (live_hpp, eroded) = if include_cost {
        if let Some(rid) = active_recipe_id {
            let sim_in = HppSimulateInput {
                custom_selling_price: Some(r.8.to_string()),
                ..Default::default()
            };
            match simulate_recipe_hpp_in_tx(tx, tenant_id, rid, &sim_in).await {
                Ok(sim) => (
                    Some(sim.hpp_murni_unit_low_rounded),
                    sim.negative_margin_warning,
                ),
                Err(err) => {
                    tracing::warn!(tenant_id = %tenant_id, variant_id = %r.0, recipe_id = %rid, error = %err, "HPP simulation failed during variant enrichment");
                    (None, false)
                }
            }
        } else {
            (None, false)
        }
    } else {
        (None, false)
    };

    Ok(ProductVariantDto {
        id: r.0,
        product_id: r.1,
        sku_code: r.2,
        name: r.3,
        barcode: r.4,
        linked_inventory_item_id: r.5,
        product_fulfillment_mode: r.6,
        po_quota_weight: r.7,
        selling_price: r.8.normalize().to_string(),
        weight_gram: r.9.map(|v| v.normalize().to_string()),
        prep_time_minutes: r.10,
        po_lead_time_hours: r.11,
        is_active: r.12,
        live_hpp_murni_low: live_hpp,
        is_margin_eroded: eroded,
        available_qty: None,
        min_stock_alert: None,
        has_expiring_soon: false,
    })
}

pub(crate) async fn enrich_variant_dto(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    r: VariantRow,
    include_cost: bool,
) -> AppResult<ProductVariantDto> {
    let recipe_id = if include_cost {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM recipes \
             WHERE tenant_id=$1 AND output_inventory_item_id=$2 \
               AND is_active=true AND deleted_at IS NULL \
             ORDER BY version DESC LIMIT 1",
        )
        .bind(tenant_id)
        .bind(r.5)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?
    } else {
        None
    };
    map_variant_with_recipe(tx, tenant_id, r, include_cost, recipe_id).await
}

pub(crate) async fn fetch_variants_for_products_batch(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    product_ids: &[Uuid],
    include_cost: bool,
) -> AppResult<HashMap<Uuid, Vec<ProductVariantDto>>> {
    let mut map: HashMap<Uuid, Vec<ProductVariantDto>> = HashMap::new();
    if product_ids.is_empty() {
        return Ok(map);
    }
    let rows: Vec<VariantRow> = sqlx::query_as(
        "SELECT id, product_id, sku_code, name, barcode, linked_inventory_item_id, \
                product_fulfillment_mode::text, po_quota_weight, selling_price, \
                weight_gram, prep_time_minutes, po_lead_time_hours, is_active \
         FROM product_variants \
         WHERE tenant_id=$1 AND product_id = ANY($2) AND deleted_at IS NULL \
         ORDER BY product_id, created_at ASC",
    )
    .bind(tenant_id)
    .bind(product_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let recipe_map: HashMap<Uuid, Uuid> = if include_cost && !rows.is_empty() {
        let item_ids: Vec<Uuid> = rows.iter().map(|r| r.5).collect();
        let rec_rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT DISTINCT ON (output_inventory_item_id) output_inventory_item_id, id \
             FROM recipes \
             WHERE tenant_id=$1 AND output_inventory_item_id = ANY($2) \
               AND is_active=true AND deleted_at IS NULL \
             ORDER BY output_inventory_item_id, version DESC",
        )
        .bind(tenant_id)
        .bind(&item_ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db_err)?;
        rec_rows.into_iter().collect()
    } else {
        HashMap::new()
    };

    for r in rows {
        let pid = r.1;
        let rid = recipe_map.get(&r.5).copied();
        let dto = map_variant_with_recipe(tx, tenant_id, r, include_cost, rid).await?;
        map.entry(pid).or_default().push(dto);
    }
    Ok(map)
}

pub(crate) async fn fetch_variants_for_product(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    product_id: Uuid,
    include_cost: bool,
) -> AppResult<Vec<ProductVariantDto>> {
    let mut map =
        fetch_variants_for_products_batch(tx, tenant_id, &[product_id], include_cost).await?;
    Ok(map.remove(&product_id).unwrap_or_default())
}

pub async fn list_variants(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<Vec<ProductVariantDto>>>> {
    let out = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let include_cost = can_view_catalog_costs_in_tx(
                &mut tx,
                ctx.tenant_id,
                &ctx.role,
                ctx.user.is_superadmin,
            )
            .await?;
            let v =
                fetch_variants_for_product(&mut tx, ctx.tenant_id, product_id, include_cost)
                    .await?;
            Ok((v, tx))
        },
    )
    .await?;
    Ok(Json(ApiEnvelope::ok(out, "Daftar varian produk")))
}

pub async fn create_variant(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(product_id): Path<Uuid>,
    Json(req): Json<CreateProductVariantRequest>,
) -> AppResult<(StatusCode, Json<ApiEnvelope<ProductVariantDto>>)> {
    let sku = non_empty("sku_code", &req.sku_code)?;
    let name = non_empty("name", &req.name)?;
    let mode = validate_fulfillment_mode(req.product_fulfillment_mode.as_deref())?;
    let weight = req.po_quota_weight.unwrap_or(1);
    if weight < 1 {
        return Err(AppError::validation("po_quota_weight", "Minimal 1"));
    }
    let price = parse_non_neg_dec("selling_price", &req.selling_price)?;
    let w_gram = parse_opt_dec("weight_gram", req.weight_gram.as_deref())?;
    let prep_time = validate_prep_time(req.prep_time_minutes.unwrap_or(0))?;
    let po_lead = validate_po_lead_time(req.po_lead_time_hours.unwrap_or(0))?;
    let barcode = norm_opt_str(req.barcode);
    let is_active = req.is_active.unwrap_or(true);
    let id = Uuid::now_v7();

    let dto = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let include_cost = can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            ensure_inventory_item_owned(&mut tx, ctx.tenant_id, req.linked_inventory_item_id, "linked_inventory_item_id").await?;
            let prod_ok: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM products WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
            )
            .bind(product_id).bind(ctx.tenant_id).fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            if prod_ok.is_none() {
                return Err(AppError::NotFound("Produk tidak ditemukan".to_owned()));
            }
            let r: VariantRow = sqlx::query_as(
                "INSERT INTO product_variants \
                    (id, tenant_id, product_id, sku_code, name, barcode, linked_inventory_item_id, \
                     product_fulfillment_mode, po_quota_weight, selling_price, weight_gram, \
                     prep_time_minutes, po_lead_time_hours, is_active) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8::product_fulfillment_mode,$9,$10,$11,$12,$13,$14) \
                 RETURNING id, product_id, sku_code, name, barcode, linked_inventory_item_id, \
                           product_fulfillment_mode::text, po_quota_weight, selling_price, \
                           weight_gram, prep_time_minutes, po_lead_time_hours, is_active",
            )
            .bind(id).bind(ctx.tenant_id).bind(product_id).bind(&sku).bind(&name).bind(barcode)
            .bind(req.linked_inventory_item_id).bind(&mode).bind(weight).bind(price).bind(w_gram)
            .bind(prep_time).bind(po_lead).bind(is_active)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            insert_catalog_audit(
                &mut tx, ctx.tenant_id, ctx.user.user_id,
                "CATALOG_VARIANT_CREATE", "product_variants", id,
                serde_json::json!({ "product_id": product_id, "sku_code": sku }),
            ).await?;
            let enriched = enrich_variant_dto(&mut tx, ctx.tenant_id, r, include_cost).await?;
            Ok((enriched, tx))
        },
    ).await?;
    Ok((StatusCode::CREATED, Json(ApiEnvelope::ok(dto, "Varian produk dibuat"))))
}

pub async fn update_variant(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path((product_id, variant_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateProductVariantRequest>,
) -> AppResult<Json<ApiEnvelope<ProductVariantDto>>> {
    let next_sku = match req.sku_code.as_deref() { Some(s) => Some(non_empty("sku_code", s)?), None => None };
    let next_name = match req.name.as_deref() { Some(s) => Some(non_empty("name", s)?), None => None };
    let next_mode = match req.product_fulfillment_mode.as_deref() { Some(s) => Some(validate_fulfillment_mode(Some(s))?), None => None };
    if req.po_quota_weight.is_some_and(|w| w < 1) {
        return Err(AppError::validation("po_quota_weight", "Minimal 1"));
    }
    let next_price = match req.selling_price.as_deref() { Some(s) if !s.trim().is_empty() => Some(parse_non_neg_dec("selling_price", s)?), _ => None };
    let next_wgram = match req.weight_gram.as_deref() { Some(s) if !s.trim().is_empty() => parse_opt_dec("weight_gram", Some(s))?, _ => None };
    let next_prep = match req.prep_time_minutes { Some(m) => Some(validate_prep_time(m)?), None => None };
    let next_po_lead = match req.po_lead_time_hours { Some(h) => Some(validate_po_lead_time(h)?), None => None };
    let clear_barcode = req.clear_barcode.unwrap_or(false);
    let clear_wgram = req.clear_weight_gram.unwrap_or(false);

    let dto = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let include_cost = can_view_catalog_costs_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            let ex: Option<VariantRow> = sqlx::query_as(
                "SELECT id, product_id, sku_code, name, barcode, linked_inventory_item_id, \
                        product_fulfillment_mode::text, po_quota_weight, selling_price, \
                        weight_gram, prep_time_minutes, po_lead_time_hours, is_active \
                 FROM product_variants \
                 WHERE id=$1 AND product_id=$2 AND tenant_id=$3 AND deleted_at IS NULL",
            )
            .bind(variant_id).bind(product_id).bind(ctx.tenant_id)
            .fetch_optional(&mut *tx).await.map_err(map_db_err)?;
            let Some(cur) = ex else { return Ok((None, tx)); };

            let inv_id = req.linked_inventory_item_id.unwrap_or(cur.5);
            if req.linked_inventory_item_id.is_some() {
                ensure_inventory_item_owned(&mut tx, ctx.tenant_id, inv_id, "linked_inventory_item_id").await?;
            }
            let sku = next_sku.unwrap_or(cur.2);
            let name = next_name.unwrap_or(cur.3);
            let barcode = if clear_barcode { None } else { match req.barcode { Some(b) => norm_opt_str(Some(b)), None => cur.4 } };
            let mode = next_mode.unwrap_or(cur.6);
            let weight = req.po_quota_weight.unwrap_or(cur.7);
            let price = next_price.unwrap_or(cur.8);
            let w_gram = if clear_wgram { None } else { next_wgram.or(cur.9) };
            let prep_time = next_prep.unwrap_or(cur.10);
            let po_lead = next_po_lead.unwrap_or(cur.11);
            let is_active = req.is_active.unwrap_or(cur.12);

            let row: VariantRow = sqlx::query_as(
                "UPDATE product_variants \
                 SET sku_code=$4, name=$5, barcode=$6, linked_inventory_item_id=$7, \
                     product_fulfillment_mode=$8::product_fulfillment_mode, po_quota_weight=$9, \
                     selling_price=$10, weight_gram=$11, prep_time_minutes=$12, \
                     po_lead_time_hours=$13, is_active=$14, updated_at=NOW() \
                 WHERE id=$1 AND product_id=$2 AND tenant_id=$3 AND deleted_at IS NULL \
                 RETURNING id, product_id, sku_code, name, barcode, linked_inventory_item_id, \
                           product_fulfillment_mode::text, po_quota_weight, selling_price, \
                           weight_gram, prep_time_minutes, po_lead_time_hours, is_active",
            )
            .bind(variant_id).bind(product_id).bind(ctx.tenant_id)
            .bind(&sku).bind(&name).bind(barcode).bind(inv_id).bind(&mode)
            .bind(weight).bind(price).bind(w_gram).bind(prep_time).bind(po_lead).bind(is_active)
            .fetch_one(&mut *tx).await.map_err(map_db_err)?;
            insert_catalog_audit(
                &mut tx, ctx.tenant_id, ctx.user.user_id,
                "CATALOG_VARIANT_UPDATE", "product_variants", variant_id,
                serde_json::json!({ "sku_code": sku, "is_active": is_active }),
            ).await?;
            let enriched = enrich_variant_dto(&mut tx, ctx.tenant_id, row, include_cost).await?;
            Ok((Some(enriched), tx))
        },
    ).await?;
    let Some(res) = dto else {
        return Err(AppError::NotFound("Varian produk tidak ditemukan".to_owned()));
    };
    Ok(Json(ApiEnvelope::ok(res, "Varian produk diperbarui")))
}

pub async fn delete_variant(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path((product_id, variant_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    let n = with_tenant_tx(
        &st.pg, ctx.tenant_id, ctx.user.user_id,
        move |mut tx| async move {
            ensure_catalog_manage_in_tx(&mut tx, ctx.tenant_id, &ctx.role, ctx.user.is_superadmin).await?;
            guard_delete_variant(&mut tx, ctx.tenant_id, variant_id).await?;
            let res = sqlx::query(
                "UPDATE product_variants SET deleted_at=NOW(), is_active=false, updated_at=NOW() \
                 WHERE id=$1 AND product_id=$2 AND tenant_id=$3 AND deleted_at IS NULL",
            )
            .bind(variant_id).bind(product_id).bind(ctx.tenant_id)
            .execute(&mut *tx).await.map_err(map_db_err)?;
            if res.rows_affected() > 0 {
                insert_catalog_audit(
                    &mut tx, ctx.tenant_id, ctx.user.user_id,
                    "CATALOG_VARIANT_DELETE", "product_variants", variant_id,
                    serde_json::json!({ "product_id": product_id }),
                ).await?;
            }
            Ok((res.rows_affected(), tx))
        },
    ).await?;
    if n == 0 {
        return Err(AppError::NotFound("Varian produk tidak ditemukan".to_owned()));
    }
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "deleted": true }), "Varian produk dihapus")))
}
