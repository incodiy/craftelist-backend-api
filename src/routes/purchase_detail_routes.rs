use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{ROLE_ADMIN, ROLE_FINANCE_ADMIN, ROLE_KITCHEN, ROLE_OWNER};
use crate::response::ApiEnvelope;
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_service::{
    can_view_inventory_costs_in_tx, ensure_outlet_access_in_tx,
};
use crate::AppState;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PurchaseItemPreviewDto {
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub base_unit_code: String,
    pub qty_base_received: String,
    pub image_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PurchaseOrderDetailItemDto {
    pub id: Uuid,
    pub inventory_item_id: Uuid,
    pub sku_code: String,
    pub item_name: String,
    pub item_type: String,
    pub base_unit_code: String,
    pub base_unit_name: String,
    pub purchase_unit_code: Option<String>,
    pub image_url: Option<String>,
    pub qty_purchased: String,
    pub qty_base_received: String,
    pub pack_price: Option<String>,
    pub actual_total_cost: Option<String>,
    pub actual_unit_cost: Option<String>,
    pub lot_code: String,
    pub expiry_date: Option<NaiveDate>,
    pub storage_location_id: Uuid,
    pub storage_location_name: String,
    pub warehouse_name: String,
    pub update_reference_cost: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PurchaseSupplierInfoDto {
    pub id: Uuid,
    pub code: String,
    pub name: String,
    pub contact_name: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub default_payment_terms_days: i32,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PurchasePaymentHistoryDto {
    pub id: Uuid,
    pub payment_method_id: Uuid,
    pub payment_method_name: String,
    pub amount: String,
    pub paid_at: DateTime<Utc>,
    pub proof_asset_id: Option<Uuid>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PurchaseOrderDetailDto {
    pub id: Uuid,
    pub po_number: String,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub outlet_code: String,
    pub purchase_date: NaiveDate,
    pub due_date: Option<NaiveDate>,
    pub total_amount: Option<String>,
    pub paid_amount: Option<String>,
    pub balance_due: Option<String>,
    pub cost_visible: bool,
    pub payment_status: String,
    pub status: String,
    pub notes: Option<String>,
    pub created_at: DateTime<Utc>,
    pub supplier: PurchaseSupplierInfoDto,
    pub items: Vec<PurchaseOrderDetailItemDto>,
    pub payments: Vec<PurchasePaymentHistoryDto>,
}

type PreviewRow = (Uuid, Uuid, String, String, String, String, Decimal, Option<String>);
#[derive(sqlx::FromRow)]
struct HeaderRow {
    id: Uuid, po_number: String, outlet_id: Uuid, outlet_name: String, outlet_code: String,
    purchase_date: NaiveDate, due_date: Option<NaiveDate>,
    total_amount: Decimal, paid_amount: Decimal,
    payment_status: String, status: String, notes: Option<String>, created_at: DateTime<Utc>,
    supplier_id: Uuid, supplier_code: String, supplier_name: String,
    supplier_contact_name: Option<String>, supplier_phone: Option<String>,
    supplier_address: Option<String>, default_payment_terms_days: i32,
}
#[derive(sqlx::FromRow)]
struct ItemRow {
    id: Uuid, inventory_item_id: Uuid, sku_code: String, item_name: String,
    item_type: String, base_unit_code: String, base_unit_name: String,
    purchase_unit_code: Option<String>, image_url: Option<String>,
    qty_purchased: Decimal, qty_base_received: Decimal, pack_price: Decimal,
    actual_total_cost: Decimal, lot_code: String, expiry_date: Option<NaiveDate>,
    storage_location_id: Uuid, storage_location_name: String,
    warehouse_name: String, update_reference_cost: bool,
}
type PayRow = (Uuid, Uuid, String, Decimal, DateTime<Utc>, Option<Uuid>, Option<String>);

/// Fetches up to 50 item previews and total item counts per purchase order in one query.
pub async fn fetch_po_previews_batch(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    po_ids: &[Uuid],
) -> AppResult<(HashMap<Uuid, i64>, HashMap<Uuid, Vec<PurchaseItemPreviewDto>>)> {
    let mut counts = HashMap::new();
    let mut previews: HashMap<Uuid, Vec<PurchaseItemPreviewDto>> = HashMap::new();
    if po_ids.is_empty() {
        return Ok((counts, previews));
    }

    let rows: Vec<PreviewRow> = sqlx::query_as(
        "SELECT poi.purchase_order_id, ii.id, ii.sku_code, ii.name, ii.item_type::text, \
                u.code, poi.qty_base_received, \
                COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url \
         FROM purchase_order_items poi \
         JOIN inventory_items ii ON ii.id = poi.inventory_item_id \
         JOIN units u ON u.id = ii.base_unit_id \
         LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
         LEFT JOIN LATERAL ( \
             SELECT p.image_asset_id FROM product_variants pv \
             JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
             WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
             ORDER BY pv.created_at ASC LIMIT 1 \
         ) lp ON TRUE \
         LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
         WHERE poi.tenant_id = $1 AND poi.purchase_order_id = ANY($2) AND poi.deleted_at IS NULL \
         ORDER BY poi.created_at ASC",
    )
    .bind(tenant_id)
    .bind(po_ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    for r in rows {
        *counts.entry(r.0).or_insert(0) += 1;
        let list = previews.entry(r.0).or_default();
        if list.len() < 50 {
            list.push(PurchaseItemPreviewDto {
                inventory_item_id: r.1,
                sku_code: r.2,
                item_name: r.3,
                item_type: r.4,
                base_unit_code: r.5,
                qty_base_received: r.6.to_string(),
                image_url: r.7,
            });
        }
    }
    Ok((counts, previews))
}

pub async fn get_purchase_detail(
    State(st): State<AppState>,
    ctx: TenantContext,
    Path(purchase_id): Path<Uuid>,
) -> AppResult<Json<ApiEnvelope<PurchaseOrderDetailDto>>> {
    ctx.require_roles(&[ROLE_OWNER, ROLE_ADMIN, ROLE_KITCHEN, ROLE_FINANCE_ADMIN])?;
    let dto: PurchaseOrderDetailDto = with_tenant_tx(
        &st.pg,
        ctx.tenant_id,
        ctx.user.user_id,
        move |mut tx| async move {
            let cost_visible = can_view_inventory_costs_in_tx(
                &mut tx,
                ctx.tenant_id,
                &ctx.role,
                ctx.user.is_superadmin,
            )
            .await?;

            let hdr: Option<HeaderRow> = sqlx::query_as(
                "SELECT po.id, po.po_number, po.outlet_id, o.name AS outlet_name, o.code AS outlet_code, \
                        po.purchase_date, po.due_date, po.total_amount, po.paid_amount, \
                        po.payment_status::text AS payment_status, po.status::text AS status, po.notes, po.created_at, \
                        s.id AS supplier_id, s.code AS supplier_code, s.name AS supplier_name, \
                        s.contact_name AS supplier_contact_name, s.phone AS supplier_phone, \
                        s.address AS supplier_address, s.default_payment_terms_days \
                 FROM purchase_orders po \
                 JOIN outlets o ON o.id = po.outlet_id \
                 JOIN suppliers s ON s.id = po.supplier_id \
                 WHERE po.id = $1 AND po.tenant_id = $2 AND po.deleted_at IS NULL",
            )
            .bind(purchase_id)
            .bind(ctx.tenant_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let Some(h) = hdr else {
                return Err(AppError::NotFound("Pembelian tidak ditemukan".to_owned()));
            };
            ensure_outlet_access_in_tx(
                &mut tx,
                ctx.tenant_id,
                ctx.user.user_id,
                &ctx.role,
                ctx.user.is_superadmin,
                h.outlet_id,
            )
            .await?;

            let item_rows: Vec<ItemRow> = sqlx::query_as(
                "SELECT poi.id, ii.id AS inventory_item_id, ii.sku_code, ii.name AS item_name, \
                        ii.item_type::text AS item_type, ub.code AS base_unit_code, ub.name AS base_unit_name, \
                        up.code AS purchase_unit_code, \
                        COALESCE(pma_item.public_url, pma_prod.public_url) AS image_url, \
                        poi.qty_purchased, poi.qty_base_received, poi.pack_price, poi.actual_total_cost, \
                        poi.lot_code, poi.expiry_date, poi.storage_location_id, \
                        sl.name AS storage_location_name, w.name AS warehouse_name, \
                        poi.update_reference_cost \
                 FROM purchase_order_items poi \
                 JOIN inventory_items ii ON ii.id = poi.inventory_item_id \
                 JOIN units ub ON ub.id = ii.base_unit_id \
                 LEFT JOIN units up ON up.id = ii.purchase_unit_id \
                 JOIN storage_locations sl ON sl.id = poi.storage_location_id \
                 JOIN warehouses w ON w.id = sl.warehouse_id \
                 LEFT JOIN public_media_assets pma_item ON pma_item.id = ii.image_asset_id \
                 LEFT JOIN LATERAL ( \
                     SELECT p.image_asset_id FROM product_variants pv \
                     JOIN products p ON p.id = pv.product_id AND p.deleted_at IS NULL \
                     WHERE pv.linked_inventory_item_id = ii.id AND pv.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
                     ORDER BY pv.created_at ASC LIMIT 1 \
                 ) lp ON TRUE \
                 LEFT JOIN public_media_assets pma_prod ON pma_prod.id = lp.image_asset_id \
                 WHERE poi.tenant_id = $1 AND poi.purchase_order_id = $2 AND poi.deleted_at IS NULL \
                 ORDER BY poi.created_at ASC",
            )
            .bind(ctx.tenant_id)
            .bind(purchase_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?;

            let pay_rows: Vec<PayRow> = if cost_visible {
                sqlx::query_as(
                    "SELECT sp.id, sp.payment_method_id, pm.name, sp.amount, sp.paid_at, sp.proof_asset_id, sp.notes \
                     FROM supplier_payments sp \
                     JOIN payment_methods pm ON pm.id = sp.payment_method_id \
                     WHERE sp.tenant_id = $1 AND sp.purchase_order_id = $2 \
                     ORDER BY sp.paid_at DESC, sp.created_at DESC",
                )
                .bind(ctx.tenant_id)
                .bind(purchase_id)
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?
            } else {
                Vec::new()
            };

            let items = item_rows
                .into_iter()
                .map(|r| {
                    let unit_cost = if r.qty_base_received > Decimal::ZERO {
                        round_scale4(r.actual_total_cost / r.qty_base_received)
                    } else {
                        Decimal::ZERO
                    };
                    PurchaseOrderDetailItemDto {
                        id: r.id,
                        inventory_item_id: r.inventory_item_id,
                        sku_code: r.sku_code,
                        item_name: r.item_name,
                        item_type: r.item_type,
                        base_unit_code: r.base_unit_code,
                        base_unit_name: r.base_unit_name,
                        purchase_unit_code: r.purchase_unit_code,
                        image_url: r.image_url,
                        qty_purchased: r.qty_purchased.to_string(),
                        qty_base_received: r.qty_base_received.to_string(),
                        pack_price: cost_visible.then(|| r.pack_price.to_string()),
                        actual_total_cost: cost_visible.then(|| r.actual_total_cost.to_string()),
                        actual_unit_cost: cost_visible.then(|| unit_cost.to_string()),
                        lot_code: r.lot_code,
                        expiry_date: r.expiry_date,
                        storage_location_id: r.storage_location_id,
                        storage_location_name: r.storage_location_name,
                        warehouse_name: r.warehouse_name,
                        update_reference_cost: r.update_reference_cost,
                    }
                })
                .collect();

            let payments = pay_rows
                .into_iter()
                .map(|p| PurchasePaymentHistoryDto {
                    id: p.0,
                    payment_method_id: p.1,
                    payment_method_name: p.2,
                    amount: p.3.to_string(),
                    paid_at: p.4,
                    proof_asset_id: p.5,
                    notes: p.6,
                })
                .collect();

            let balance_due = round_scale4((h.total_amount - h.paid_amount).max(Decimal::ZERO));
            Ok((
                PurchaseOrderDetailDto {
                    id: h.id,
                    po_number: h.po_number,
                    outlet_id: h.outlet_id,
                    outlet_name: h.outlet_name,
                    outlet_code: h.outlet_code,
                    purchase_date: h.purchase_date,
                    due_date: h.due_date,
                    total_amount: cost_visible.then(|| h.total_amount.to_string()),
                    paid_amount: cost_visible.then(|| h.paid_amount.to_string()),
                    balance_due: cost_visible.then(|| balance_due.to_string()),
                    cost_visible,
                    payment_status: h.payment_status,
                    status: h.status,
                    notes: h.notes,
                    created_at: h.created_at,
                    supplier: PurchaseSupplierInfoDto {
                        id: h.supplier_id,
                        code: h.supplier_code,
                        name: h.supplier_name,
                        contact_name: h.supplier_contact_name,
                        phone: h.supplier_phone,
                        address: h.supplier_address,
                        default_payment_terms_days: h.default_payment_terms_days,
                    },
                    items,
                    payments,
                },
                tx,
            ))
        },
    )
    .await?;

    Ok(Json(ApiEnvelope::ok(dto, "Detail pembelian bahan")))
}
