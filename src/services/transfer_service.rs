use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::order_service::tenant_local_now_in_tx;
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
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub actual_unit_cost: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub line_value: Decimal,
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
    pub shipped_at: Option<DateTime<Utc>>,
    pub received_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_transfer_value: Decimal,
    pub items: Vec<StockTransferItemDto>,
}

type TransferHdrRow = (
    Uuid,
    String,
    Uuid,
    String,
    Uuid,
    String,
    String,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);
type TransferItemRow = (
    Uuid,
    Uuid,
    Option<Uuid>,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<NaiveDate>,
    Decimal,
    Option<Decimal>,
    Decimal,
);

async fn load_transfer_items_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    transfer_id: Uuid,
) -> AppResult<Vec<StockTransferItemDto>> {
    let rows: Vec<TransferItemRow> = sqlx::query_as(
        "SELECT ti.id, ti.source_lot_id, ti.dest_lot_id, dl.lot_code, dsl.name, \
                il.lot_code, ii.sku_code, ii.name, ii.item_type::text, \
                u.code, u.name, COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                il.expiry_date, ti.qty_sent, ti.qty_received, il.actual_unit_cost \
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
    .bind(tenant_id)
    .bind(transfer_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(rows
        .into_iter()
        .map(|r| {
            let line_value = round_scale4(r.13 * r.15);
            StockTransferItemDto {
                id: r.0,
                source_lot_id: r.1,
                dest_lot_id: r.2,
                dest_lot_code: r.3,
                dest_location_name: r.4,
                lot_code: r.5,
                sku_code: r.6,
                item_name: r.7,
                item_type: r.8,
                base_unit_code: r.9,
                base_unit_name: r.10,
                image_url: r.11,
                expiry_date: r.12,
                qty_sent: r.13,
                qty_received: r.14,
                actual_unit_cost: r.15,
                line_value,
            }
        })
        .collect())
}

fn build_transfer_dto(h: TransferHdrRow, items: Vec<StockTransferItemDto>) -> StockTransferDto {
    let total_transfer_value = round_scale4(items.iter().map(|i| i.line_value).sum::<Decimal>());
    StockTransferDto {
        id: h.0,
        transfer_code: h.1,
        from_outlet_id: h.2,
        from_outlet_name: h.3,
        to_outlet_id: h.4,
        to_outlet_name: h.5,
        status: h.6,
        shipped_at: h.7,
        received_at: h.8,
        created_at: h.9,
        total_transfer_value,
        items,
    }
}

pub async fn load_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    transfer_id: Uuid,
) -> AppResult<StockTransferDto> {
    let hdr: Option<TransferHdrRow> = sqlx::query_as(
        "SELECT st.id, st.transfer_code, st.from_outlet_id, ofr.name, st.to_outlet_id, oto.name, \
                st.status::text, st.shipped_at, st.received_at, st.created_at \
         FROM stock_transfers st \
         JOIN outlets ofr ON ofr.id = st.from_outlet_id \
         JOIN outlets oto ON oto.id = st.to_outlet_id \
         WHERE st.id=$1 AND st.tenant_id=$2 AND st.deleted_at IS NULL",
    )
    .bind(transfer_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some(h) = hdr else {
        return Err(AppError::NotFound(
            "Mutasi transfer stok tidak ditemukan".to_owned(),
        ));
    };
    let items = load_transfer_items_in_tx(tx, tenant_id, transfer_id).await?;
    Ok(build_transfer_dto(h, items))
}

pub async fn list_transfers_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Option<Uuid>,
    page: i64,
    per_page: i64,
) -> AppResult<(Vec<StockTransferDto>, i64)> {
    let limit = per_page.clamp(1, 100);
    let offset = (page.max(1) - 1) * limit;

    let (total,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM stock_transfers \
         WHERE tenant_id=$1 AND deleted_at IS NULL \
           AND ($2::uuid IS NULL OR from_outlet_id=$2 OR to_outlet_id=$2)",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let headers: Vec<TransferHdrRow> = sqlx::query_as(
        "SELECT st.id, st.transfer_code, st.from_outlet_id, ofr.name, st.to_outlet_id, oto.name, \
                st.status::text, st.shipped_at, st.received_at, st.created_at \
         FROM stock_transfers st \
         JOIN outlets ofr ON ofr.id = st.from_outlet_id \
         JOIN outlets oto ON oto.id = st.to_outlet_id \
         WHERE st.tenant_id=$1 AND st.deleted_at IS NULL \
           AND ($2::uuid IS NULL OR st.from_outlet_id=$2 OR st.to_outlet_id=$2) \
         ORDER BY st.created_at DESC LIMIT $3 OFFSET $4",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut out = Vec::with_capacity(headers.len());
    for h in headers {
        let items = load_transfer_items_in_tx(tx, tenant_id, h.0).await?;
        out.push(build_transfer_dto(h, items));
    }
    Ok((out, total))
}

pub async fn create_transfer_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    req: &CreateTransferRequest,
) -> AppResult<StockTransferDto> {
    if req.from_outlet_id == req.to_outlet_id {
        return Err(AppError::validation(
            "to_outlet_id",
            "Outlet tujuan harus berbeda dengan outlet asal",
        ));
    }
    if req.items.is_empty() {
        return Err(AppError::validation(
            "items",
            "Minimal 1 lot wajib dipilih untuk mutasi transfer",
        ));
    }

    let (outlet_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM outlets \
         WHERE tenant_id=$1 AND id IN ($2,$3) AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(req.from_outlet_id)
    .bind(req.to_outlet_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if outlet_cnt != 2 {
        return Err(AppError::NotFound(
            "Outlet asal atau tujuan tidak ditemukan".to_owned(),
        ));
    }

    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let transfer_id = Uuid::now_v7();
    let short = &transfer_id.simple().to_string()[24..];
    let code = format!("TRF-{}-{}", today.format("%Y%m%d"), short.to_uppercase());

    sqlx::query(
        "INSERT INTO stock_transfers \
            (id, tenant_id, transfer_code, from_outlet_id, to_outlet_id, status) \
         VALUES ($1,$2,$3,$4,$5,'DRAFT'::stock_transfer_status)",
    )
    .bind(transfer_id)
    .bind(tenant_id)
    .bind(&code)
    .bind(req.from_outlet_id)
    .bind(req.to_outlet_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for item in &req.items {
        if item.qty_sent <= Decimal::ZERO {
            return Err(AppError::validation(
                "qty_sent",
                "Kuantitas transfer harus lebih besar dari 0",
            ));
        }
        let lot: Option<(Decimal, Option<NaiveDate>)> = sqlx::query_as(
            "SELECT qty_remaining, expiry_date FROM inventory_lots \
             WHERE id=$1 AND tenant_id=$2 AND outlet_id=$3 AND deleted_at IS NULL",
        )
        .bind(item.source_lot_id)
        .bind(tenant_id)
        .bind(req.from_outlet_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(map_db_err)?;
        let Some((qty_rem, expiry)) = lot else {
            return Err(AppError::NotFound(
                "Lot sumber tidak ditemukan di outlet asal".to_owned(),
            ));
        };
        if let Some(exp) = expiry {
            if exp < today {
                return Err(AppError::Conflict(
                    "Lot kedaluwarsa tidak boleh ditransfer antar-outlet (SP-02); lakukan Write-Off"
                        .to_owned(),
                ));
            }
        }
        if item.qty_sent > qty_rem {
            return Err(AppError::validation(
                "qty_sent",
                "Kuantitas kirim melebihi sisa stok lot sumber",
            ));
        }

        sqlx::query(
            "INSERT INTO stock_transfer_items \
                (id, tenant_id, stock_transfer_id, source_lot_id, qty_sent) \
             VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(transfer_id)
        .bind(item.source_lot_id)
        .bind(round_scale4(item.qty_sent))
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    load_transfer_in_tx(tx, tenant_id, transfer_id).await
}
