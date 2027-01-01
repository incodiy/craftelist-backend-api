use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateTransferItemInput {
    pub source_lot_id: Uuid,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub qty_sent: Decimal,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CreateTransferRequest {
    pub from_outlet_id: Uuid,
    pub to_outlet_id: Uuid,
    #[serde(default)]
    pub notes: Option<String>,
    pub items: Vec<CreateTransferItemInput>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateTransferRequest {
    #[serde(default)]
    pub notes: Option<String>,
    pub items: Vec<CreateTransferItemInput>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ReceiveTransferItemInput {
    pub transfer_item_id: Uuid,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub qty_received: Decimal,
    pub waste_reason_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ReceiveTransferRequest {
    pub dest_storage_location_id: Uuid,
    pub items: Option<Vec<ReceiveTransferItemInput>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockTransferItemDto {
    pub id: Uuid,
    pub source_lot_id: Uuid,
    pub dest_lot_id: Option<Uuid>,
    pub dest_lot_code: Option<String>,
    pub dest_location_name: Option<String>,
    pub lot_code: String,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub base_unit_code: String,
    pub base_unit_name: String,
    pub image_url: Option<String>,
    pub expiry_date: Option<NaiveDate>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub qty_sent: Decimal,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub qty_received: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub actual_unit_cost: Option<Decimal>,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub line_value: Option<Decimal>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockTransferDto {
    pub id: Uuid,
    pub transfer_code: String,
    pub from_outlet_id: Uuid,
    pub from_outlet_name: String,
    pub to_outlet_id: Uuid,
    pub to_outlet_name: String,
    pub status: String,
    pub notes: Option<String>,
    pub shipped_at: Option<DateTime<Utc>>,
    pub received_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    #[serde(with = "rust_decimal::serde::str_option")]
    #[schema(value_type = Option<String>)]
    pub total_transfer_value: Option<Decimal>,
    pub cost_visible: bool,
    pub items: Vec<StockTransferItemDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct StockTransferSummaryDto {
    pub total_count: i64,
    pub draft_count: i64,
    pub in_transit_count: i64,
    pub received_count: i64,
    pub cancelled_count: i64,
    pub total_transfer_value: Option<String>,
    pub cost_visible: bool,
}

type TransferHdrRow = (
    Uuid, String, Uuid, String, Uuid, String, String, Option<String>,
    Option<DateTime<Utc>>, Option<DateTime<Utc>>, DateTime<Utc>,
);
#[derive(sqlx::FromRow)]
struct TransferItemRow {
    id: Uuid,
    source_lot_id: Uuid,
    dest_lot_id: Option<Uuid>,
    dest_lot_code: Option<String>,
    dest_location_name: Option<String>,
    lot_code: String,
    sku_code: String,
    item_name: String,
    item_type: String,
    base_unit_code: String,
    base_unit_name: String,
    image_url: Option<String>,
    expiry_date: Option<NaiveDate>,
    qty_sent: Decimal,
    qty_received: Option<Decimal>,
    actual_unit_cost: Decimal,
    shipped_value: Option<Decimal>,
}

async fn load_transfer_items_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    transfer_id: Uuid,
    cost_visible: bool,
) -> AppResult<Vec<StockTransferItemDto>> {
    let rows: Vec<TransferItemRow> = sqlx::query_as(
        "SELECT ti.id, ti.source_lot_id, ti.dest_lot_id, dl.lot_code AS dest_lot_code, dsl.name AS dest_location_name, \
                il.lot_code, ii.sku_code, ii.name AS item_name, ii.item_type::text AS item_type, \
                u.code AS base_unit_code, u.name AS base_unit_name, COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                il.expiry_date, ti.qty_sent, ti.qty_received, il.actual_unit_cost, ti.shipped_value \
         FROM stock_transfer_items ti \
         JOIN inventory_lots il ON il.id = ti.source_lot_id \
         JOIN inventory_items ii ON ii.id = il.inventory_item_id \
         JOIN units u ON u.id = ii.base_unit_id \
         LEFT JOIN inventory_lots dl ON dl.id = ti.dest_lot_id \
         LEFT JOIN storage_locations dsl ON dsl.id = dl.storage_location_id \
         LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
         LEFT JOIN LATERAL ( \
             SELECT p.image_asset_id FROM product_variants pv \
             JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
             WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
             ORDER BY pv.created_at ASC LIMIT 1 \
         ) lp ON TRUE \
         LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
         WHERE ti.tenant_id=$1 AND ti.stock_transfer_id=$2 AND ti.deleted_at IS NULL \
         ORDER BY ti.created_at ASC",
    )
    .bind(tenant_id).bind(transfer_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            let line_value = r.shipped_value.unwrap_or_else(|| round_scale4(r.qty_sent * r.actual_unit_cost));
            StockTransferItemDto {
                id: r.id, source_lot_id: r.source_lot_id, dest_lot_id: r.dest_lot_id, dest_lot_code: r.dest_lot_code,
                dest_location_name: r.dest_location_name, lot_code: r.lot_code, sku_code: r.sku_code, item_name: r.item_name,
                item_type: r.item_type, base_unit_code: r.base_unit_code, base_unit_name: r.base_unit_name, image_url: r.image_url,
                expiry_date: r.expiry_date, qty_sent: r.qty_sent, qty_received: r.qty_received,
                actual_unit_cost: cost_visible.then_some(r.actual_unit_cost),
                line_value: cost_visible.then_some(line_value),
            }
        })
        .collect())
}

fn build_transfer_dto(
    h: TransferHdrRow,
    items: Vec<StockTransferItemDto>,
    cost_visible: bool,
) -> StockTransferDto {
    let total_transfer_value = cost_visible.then(|| {
        round_scale4(items.iter().filter_map(|i| i.line_value).sum::<Decimal>())
    });
    StockTransferDto {
        id: h.0, transfer_code: h.1, from_outlet_id: h.2, from_outlet_name: h.3,
        to_outlet_id: h.4, to_outlet_name: h.5, status: h.6, notes: h.7,
        shipped_at: h.8, received_at: h.9, created_at: h.10,
        total_transfer_value, cost_visible, items,
    }
}

pub async fn load_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    transfer_id: Uuid,
    cost_visible: bool,
) -> AppResult<StockTransferDto> {
    let hdr: Option<TransferHdrRow> = sqlx::query_as(
        "SELECT st.id, st.transfer_code, st.from_outlet_id, ofr.name, st.to_outlet_id, oto.name, \
                st.status::text, st.notes, st.shipped_at, st.received_at, st.created_at \
         FROM stock_transfers st \
         JOIN outlets ofr ON ofr.id = st.from_outlet_id \
         JOIN outlets oto ON oto.id = st.to_outlet_id \
         WHERE st.id=$1 AND st.tenant_id=$2 AND st.deleted_at IS NULL",
    )
    .bind(transfer_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let Some(h) = hdr else {
        return Err(AppError::NotFound("Mutasi transfer stok tidak ditemukan".to_owned()));
    };
    let items = load_transfer_items_in_tx(tx, tenant_id, transfer_id, cost_visible).await?;
    Ok(build_transfer_dto(h, items, cost_visible))
}

pub async fn get_transfer_summary_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    allowed_outlets: &[Uuid],
    cost_visible: bool,
) -> AppResult<StockTransferSummaryDto> {
    let r: (i64, i64, i64, i64, i64, Decimal) = sqlx::query_as(
        "SELECT \
           COUNT(*), \
           COUNT(*) FILTER (WHERE st.status = 'DRAFT'::stock_transfer_status), \
           COUNT(*) FILTER (WHERE st.status = 'IN_TRANSIT'::stock_transfer_status), \
           COUNT(*) FILTER (WHERE st.status = 'RECEIVED'::stock_transfer_status), \
           COUNT(*) FILTER (WHERE st.status = 'CANCELLED'::stock_transfer_status), \
           COALESCE((SELECT SUM(COALESCE(ti.shipped_value, ti.qty_sent * il.actual_unit_cost)) \
                     FROM stock_transfer_items ti \
                     JOIN stock_transfers s2 ON s2.id = ti.stock_transfer_id \
                     JOIN inventory_lots il ON il.id = ti.source_lot_id \
                     WHERE ti.tenant_id=$1 AND ti.deleted_at IS NULL AND s2.deleted_at IS NULL \
                       AND s2.status <> 'CANCELLED'::stock_transfer_status \
                       AND (cardinality($2::uuid[]) = 0 OR s2.from_outlet_id = ANY($2::uuid[]) OR s2.to_outlet_id = ANY($2::uuid[]))), 0) \
         FROM stock_transfers st \
         WHERE st.tenant_id=$1 AND st.deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR st.from_outlet_id = ANY($2::uuid[]) OR st.to_outlet_id = ANY($2::uuid[]))",
    )
    .bind(tenant_id).bind(allowed_outlets).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    Ok(StockTransferSummaryDto {
        total_count: r.0, draft_count: r.1, in_transit_count: r.2,
        received_count: r.3, cancelled_count: r.4,
        total_transfer_value: cost_visible.then(|| round_scale4(r.5).to_string()),
        cost_visible,
    })
}

pub struct TransferListFilter<'a> {
    pub allowed_outlets: &'a [Uuid],
    pub status: Option<&'a str>,
    pub search_pat: Option<&'a str>,
    pub page: i64,
    pub per_page: i64,
}

pub async fn list_transfers_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    filter: TransferListFilter<'_>,
    cost_visible: bool,
) -> AppResult<(Vec<StockTransferDto>, i64)> {
    let limit = filter.per_page.clamp(1, 100);
    let offset = (filter.page.max(1) - 1) * limit;

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM stock_transfers st \
         JOIN outlets ofr ON ofr.id = st.from_outlet_id \
         JOIN outlets oto ON oto.id = st.to_outlet_id \
         WHERE st.tenant_id=$1 AND st.deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR st.from_outlet_id = ANY($2::uuid[]) OR st.to_outlet_id = ANY($2::uuid[])) \
           AND ($3::text IS NULL OR st.status::text = $3) \
           AND ($4::text IS NULL OR st.transfer_code ILIKE $4 OR ofr.name ILIKE $4 OR oto.name ILIKE $4)",
    )
    .bind(tenant_id).bind(filter.allowed_outlets).bind(filter.status).bind(filter.search_pat)
    .fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let headers: Vec<TransferHdrRow> = sqlx::query_as(
        "SELECT st.id, st.transfer_code, st.from_outlet_id, ofr.name, st.to_outlet_id, oto.name, \
                st.status::text, st.notes, st.shipped_at, st.received_at, st.created_at \
         FROM stock_transfers st \
         JOIN outlets ofr ON ofr.id = st.from_outlet_id \
         JOIN outlets oto ON oto.id = st.to_outlet_id \
         WHERE st.tenant_id=$1 AND st.deleted_at IS NULL \
           AND (cardinality($2::uuid[]) = 0 OR st.from_outlet_id = ANY($2::uuid[]) OR st.to_outlet_id = ANY($2::uuid[])) \
           AND ($3::text IS NULL OR st.status::text = $3) \
           AND ($4::text IS NULL OR st.transfer_code ILIKE $4 OR ofr.name ILIKE $4 OR oto.name ILIKE $4) \
         ORDER BY st.created_at DESC LIMIT $5 OFFSET $6",
    )
    .bind(tenant_id).bind(filter.allowed_outlets).bind(filter.status).bind(filter.search_pat)
    .bind(limit).bind(offset).fetch_all(&mut **tx).await.map_err(map_db_err)?;

    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        let items = load_transfer_items_in_tx(tx, tenant_id, h.0, cost_visible).await?;
        out.push(build_transfer_dto(h, items, cost_visible));
    }
    Ok((out, total))
}

pub async fn validate_and_insert_transfer_items_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    transfer_id: Uuid,
    from_outlet_id: Uuid,
    today: NaiveDate,
    items: &[CreateTransferItemInput],
) -> AppResult<()> {
    if items.is_empty() {
        return Err(AppError::validation("items", "Minimal 1 lot wajib dipilih untuk mutasi transfer"));
    }
    let mut seen_lots = HashSet::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        if !seen_lots.insert(item.source_lot_id) {
            return Err(AppError::validation("items", format!("Baris {}: lot sumber duplikat dalam satu transfer", idx + 1)));
        }
        if item.qty_sent <= Decimal::ZERO {
            return Err(AppError::validation("qty_sent", format!("Baris {}: kuantitas transfer harus lebih besar dari 0", idx + 1)));
        }
        let lot: Option<(Decimal, Option<NaiveDate>)> = sqlx::query_as(
            "SELECT qty_remaining, expiry_date FROM inventory_lots \
             WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND deleted_at IS NULL",
        )
        .bind(item.source_lot_id).bind(tenant_id).bind(from_outlet_id)
        .fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        let Some((qty_rem, expiry)) = lot else {
            return Err(AppError::NotFound(format!("Baris {}: lot sumber tidak ditemukan di outlet asal", idx + 1)));
        };
        if let Some(exp) = expiry {
            if exp < today {
                return Err(AppError::Conflict("Lot kedaluwarsa tidak boleh ditransfer antar-outlet (SP-02); lakukan Write-Off".to_owned()));
            }
        }
        if item.qty_sent > qty_rem {
            return Err(AppError::validation("qty_sent", format!("Baris {}: kuantitas kirim melebihi sisa stok lot sumber", idx + 1)));
        }
        sqlx::query(
            "INSERT INTO stock_transfer_items (id, tenant_id, stock_transfer_id, source_lot_id, qty_sent) \
             VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(transfer_id).bind(item.source_lot_id)
        .bind(round_scale4(item.qty_sent)).execute(&mut **tx).await.map_err(map_db_err)?;
    }
    Ok(())
}

pub use crate::services::transfer_ops_service::{create_transfer_in_tx, update_transfer_in_tx};
