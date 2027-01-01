use chrono::{DateTime, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::inventory_common::clean_optional_note;
pub use crate::services::opname_ops_service::{
    cancel_opname_in_tx, post_opname_in_tx, update_opname_in_tx,
    validate_and_insert_opname_lines_in_tx,
};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateOpnameLineInput {
    pub inventory_lot_id: Uuid,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub counted_qty: Decimal,
    pub waste_reason_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateOpnameRequest {
    pub outlet_id: Uuid,
    pub warehouse_id: Uuid,
    #[serde(default)]
    pub notes: Option<String>,
    pub lines: Vec<CreateOpnameLineInput>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateOpnameRequest {
    #[serde(default)]
    pub notes: Option<String>,
    pub lines: Vec<CreateOpnameLineInput>,
}

#[derive(Debug, Clone, Deserialize, Default, ToSchema)]
pub struct PostOpnameRequest {
    #[serde(default)]
    pub accept_drift: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockOpnameLineDto {
    pub id: Uuid,
    pub inventory_lot_id: Uuid,
    pub lot_code: String,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub base_unit_code: String,
    pub base_unit_name: String,
    pub image_url: Option<String>,
    pub storage_location_name: String,
    pub expiry_date: Option<chrono::NaiveDate>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub system_qty: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub counted_qty: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub variance_qty: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub actual_unit_cost: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub value_delta: Option<Decimal>,
    pub waste_reason_id: Option<Uuid>,
    pub waste_reason_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockOpnameDto {
    pub id: Uuid,
    pub opname_code: String,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub warehouse_id: Uuid,
    pub warehouse_name: String,
    pub status: String,
    pub notes: Option<String>,
    pub posted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub total_variance_value: Option<Decimal>,
    pub cost_visible: bool,
    pub shortage_line_count: i64,
    pub lines: Vec<StockOpnameLineDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct StockOpnameSummaryDto {
    pub total_count: i64,
    pub draft_count: i64,
    pub posted_count: i64,
    pub cancelled_count: i64,
}

type OpnameHeaderRow = (
    Uuid,
    String,
    Uuid,
    String,
    Uuid,
    String,
    String,
    Option<String>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);
#[derive(sqlx::FromRow)]
struct OpnameLineRow {
    id: Uuid,
    inventory_lot_id: Uuid,
    lot_code: String,
    sku_code: String,
    item_name: String,
    item_type: String,
    base_unit_code: String,
    base_unit_name: String,
    image_url: Option<String>,
    storage_location_name: String,
    expiry_date: Option<chrono::NaiveDate>,
    system_qty: Decimal,
    counted_qty: Decimal,
    variance_qty: Decimal,
    actual_unit_cost: Decimal,
    waste_reason_id: Option<Uuid>,
    waste_reason_name: Option<String>,
}

async fn load_opname_lines_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
    cost_visible: bool,
) -> AppResult<Vec<StockOpnameLineDto>> {
    let rows: Vec<OpnameLineRow> = sqlx::query_as(
        "SELECT l.id, l.inventory_lot_id, il.lot_code, ii.sku_code, ii.name AS item_name, \
                ii.item_type::text AS item_type, u.code AS base_unit_code, u.name AS base_unit_name, \
                COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                sl.name AS storage_location_name, il.expiry_date, l.system_qty, l.counted_qty, \
                l.variance_qty, il.actual_unit_cost, l.waste_reason_id, wr.name AS waste_reason_name \
         FROM stock_opname_lines l \
         JOIN inventory_lots il ON il.id = l.inventory_lot_id \
         JOIN inventory_items ii ON ii.id = il.inventory_item_id \
         JOIN units u ON u.id = ii.base_unit_id \
         JOIN storage_locations sl ON sl.id = il.storage_location_id \
         LEFT JOIN waste_reasons wr ON wr.id = l.waste_reason_id \
         LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
         LEFT JOIN LATERAL ( \
             SELECT p.image_asset_id FROM product_variants pv \
             JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
             WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
             ORDER BY pv.created_at ASC LIMIT 1 \
         ) lp ON TRUE \
         LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
         WHERE l.tenant_id = $1 AND l.stock_opname_id = $2 AND l.deleted_at IS NULL \
         ORDER BY l.created_at ASC",
    )
    .bind(tenant_id)
    .bind(opname_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            let value_delta = round_scale4(r.variance_qty * r.actual_unit_cost);
            StockOpnameLineDto {
                id: r.id,
                inventory_lot_id: r.inventory_lot_id,
                lot_code: r.lot_code,
                sku_code: r.sku_code,
                item_name: r.item_name,
                item_type: r.item_type,
                base_unit_code: r.base_unit_code,
                base_unit_name: r.base_unit_name,
                image_url: r.image_url,
                storage_location_name: r.storage_location_name,
                expiry_date: r.expiry_date,
                system_qty: r.system_qty,
                counted_qty: r.counted_qty,
                variance_qty: r.variance_qty,
                actual_unit_cost: cost_visible.then_some(r.actual_unit_cost),
                value_delta: cost_visible.then_some(value_delta),
                waste_reason_id: r.waste_reason_id,
                waste_reason_name: r.waste_reason_name,
            }
        })
        .collect())
}

fn build_opname_dto(
    h: OpnameHeaderRow,
    lines: Vec<StockOpnameLineDto>,
    cost_visible: bool,
) -> StockOpnameDto {
    let total_variance_value = cost_visible.then(|| {
        round_scale4(
            lines
                .iter()
                .filter_map(|l| l.value_delta)
                .sum::<Decimal>(),
        )
    });
    let shortage_line_count = lines
        .iter()
        .filter(|l| l.variance_qty < Decimal::ZERO)
        .count() as i64;
    StockOpnameDto {
        id: h.0,
        opname_code: h.1,
        outlet_id: h.2,
        outlet_name: h.3,
        warehouse_id: h.4,
        warehouse_name: h.5,
        status: h.6,
        notes: h.7,
        posted_at: h.8,
        created_at: h.9,
        total_variance_value,
        cost_visible,
        shortage_line_count,
        lines,
    }
}

pub async fn load_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    opname_id: Uuid,
    cost_visible: bool,
) -> AppResult<StockOpnameDto> {
    let hdr: Option<OpnameHeaderRow> = sqlx::query_as(
        "SELECT so.id, so.opname_code, so.outlet_id, o.name, so.warehouse_id, w.name, \
                so.status::text, so.notes, so.posted_at, so.created_at \
         FROM stock_opnames so \
         JOIN outlets o ON o.id = so.outlet_id \
         JOIN warehouses w ON w.id = so.warehouse_id \
         WHERE so.id=$1 AND so.tenant_id=$2 AND so.deleted_at IS NULL",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some(h) = hdr else {
        return Err(AppError::NotFound(
            "Sesi stock opname tidak ditemukan".to_owned(),
        ));
    };
    let lines = load_opname_lines_in_tx(tx, tenant_id, opname_id, cost_visible).await?;
    Ok(build_opname_dto(h, lines, cost_visible))
}

pub async fn get_opname_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    allowed_outlets: &[Uuid],
) -> AppResult<StockOpnameSummaryDto> {
    let r: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT \
           COUNT(*), \
           COUNT(*) FILTER (WHERE status IN ('DRAFT'::stock_opname_status, 'COUNTING'::stock_opname_status)), \
           COUNT(*) FILTER (WHERE status = 'POSTED'::stock_opname_status), \
           COUNT(*) FILTER (WHERE status = 'CANCELLED'::stock_opname_status) \
         FROM stock_opnames \
         WHERE tenant_id=$1 AND deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR outlet_id = ANY($2::uuid[]))",
    )
    .bind(tenant_id)
    .bind(allowed_outlets)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(StockOpnameSummaryDto {
        total_count: r.0,
        draft_count: r.1,
        posted_count: r.2,
        cancelled_count: r.3,
    })
}

pub struct OpnameListFilter<'a> {
    pub allowed_outlets: &'a [Uuid],
    pub warehouse_id: Option<Uuid>,
    pub status: Option<&'a str>,
    pub search_pat: Option<&'a str>,
    pub page: i64,
    pub per_page: i64,
}

pub async fn list_opnames_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    f: OpnameListFilter<'_>,
    cost_visible: bool,
) -> AppResult<(Vec<StockOpnameDto>, i64)> {
    let limit = f.per_page.clamp(1, 100);
    let offset = (f.page.max(1) - 1) * limit;

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM stock_opnames so \
         JOIN warehouses w ON w.id = so.warehouse_id \
         WHERE so.tenant_id=$1 AND so.deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR so.outlet_id = ANY($2::uuid[])) \
           AND ($3::uuid IS NULL OR so.warehouse_id = $3) \
           AND ($4::text IS NULL OR so.status::text = $4) \
           AND ($5::text IS NULL OR so.opname_code ILIKE $5 OR w.name ILIKE $5)",
    )
    .bind(tenant_id)
    .bind(f.allowed_outlets)
    .bind(f.warehouse_id)
    .bind(f.status)
    .bind(f.search_pat)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let headers: Vec<OpnameHeaderRow> = sqlx::query_as(
        "SELECT so.id, so.opname_code, so.outlet_id, o.name, so.warehouse_id, w.name, \
                so.status::text, so.notes, so.posted_at, so.created_at \
         FROM stock_opnames so \
         JOIN outlets o ON o.id = so.outlet_id \
         JOIN warehouses w ON w.id = so.warehouse_id \
         WHERE so.tenant_id=$1 AND so.deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR so.outlet_id = ANY($2::uuid[])) \
           AND ($3::uuid IS NULL OR so.warehouse_id = $3) \
           AND ($4::text IS NULL OR so.status::text = $4) \
           AND ($5::text IS NULL OR so.opname_code ILIKE $5 OR w.name ILIKE $5) \
         ORDER BY so.created_at DESC LIMIT $6 OFFSET $7",
    )
    .bind(tenant_id)
    .bind(f.allowed_outlets)
    .bind(f.warehouse_id)
    .bind(f.status)
    .bind(f.search_pat)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        let lines = load_opname_lines_in_tx(tx, tenant_id, h.0, cost_visible).await?;
        out.push(build_opname_dto(h, lines, cost_visible));
    }
    Ok((out, total))
}

pub async fn create_opname_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreateOpnameRequest,
    cost_visible: bool,
) -> AppResult<StockOpnameDto> {
    let wh_ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM warehouses WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND deleted_at IS NULL",
    )
    .bind(req.warehouse_id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if wh_ok.is_none() {
        return Err(AppError::NotFound(
            "Gudang tidak ditemukan pada outlet terpilih".to_owned(),
        ));
    }

    let opname_id = Uuid::now_v7();
    let short = &opname_id.simple().to_string()[24..];
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let opname_code = format!("OPN-{}-{}", today.format("%Y%m%d"), short.to_uppercase());
    let notes = clean_optional_note(req.notes.as_deref());

    sqlx::query(
        "INSERT INTO stock_opnames \
            (id, tenant_id, outlet_id, warehouse_id, opname_code, status, created_by_user_id, notes) \
         VALUES ($1,$2,$3,$4,$5,'DRAFT'::stock_opname_status,$6,$7)",
    )
    .bind(opname_id)
    .bind(tenant_id)
    .bind(req.outlet_id)
    .bind(req.warehouse_id)
    .bind(&opname_code)
    .bind(actor_user_id)
    .bind(notes)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    validate_and_insert_opname_lines_in_tx(
        tx,
        tenant_id,
        opname_id,
        req.outlet_id,
        req.warehouse_id,
        &req.lines,
    )
    .await?;

    load_opname_in_tx(tx, tenant_id, opname_id, cost_visible).await
}
