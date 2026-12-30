use std::collections::HashMap;

use axum::extract::State;
use axum::Json;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::response::ApiEnvelope;
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

#[derive(Debug, Deserialize, ToSchema)]
pub struct CheckAvailabilityRequest {
    pub outlet_id: Uuid,
    pub order_type: String,
    pub variant_ids: Vec<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VariantAvailabilityDto {
    pub variant_id: Uuid,
    pub product_id: Uuid,
    pub linked_inventory_item_id: Uuid,
    pub product_name: String,
    pub variant_name: String,
    pub sku_code: String,
    pub product_fulfillment_mode: String,
    pub is_ready_stock_enabled: bool,
    pub is_preorder_enabled: bool,
    pub is_active: bool,
    pub product_available: bool,
    pub mode_compatible: bool,
    pub selling_price: String,
    pub available_qty: String,
    pub has_expiring_soon: bool,
    pub min_stock_alert: Option<String>,
    pub source_plan_id: Option<Uuid>,
}

fn is_mode_compatible(
    order_type: &str,
    fulfillment_mode: &str,
    ready_enabled: bool,
    po_enabled: bool,
) -> bool {
    match order_type {
        "WALK_IN" => ready_enabled && matches!(fulfillment_mode, "MADE_TO_STOCK" | "HYBRID"),
        "PRE_ORDER" => po_enabled && matches!(fulfillment_mode, "MADE_TO_ORDER_PO" | "HYBRID"),
        _ => false,
    }
}

/// Shared DRY revalidation endpoint used by POS tab switch (`Pre-Order <-> Walk-In`),
/// `HeldCart` recall, and outlet switches (`P0-8`, `P0-11`, `P1-11`).
pub async fn check_variants_availability(
    State(st): State<AppState>,
    ctx: TenantContext,
    Json(req): Json<CheckAvailabilityRequest>,
) -> AppResult<Json<ApiEnvelope<Vec<VariantAvailabilityDto>>>> {
    let order_type = req.order_type.trim().to_ascii_uppercase();
    if order_type != "WALK_IN" && order_type != "PRE_ORDER" {
        return Err(AppError::validation(
            "order_type",
            "order_type wajib WALK_IN atau PRE_ORDER",
        ));
    }
    if req.variant_ids.is_empty() {
        return Ok(Json(ApiEnvelope::ok(Vec::new(), "Status ketersediaan varian")));
    }
    if req.variant_ids.len() > 200 {
        return Err(AppError::validation(
            "variant_ids",
            "Maksimal 200 varian per permintaan",
        ));
    }

    let tid = ctx.tenant_id;
    let outlet_id = req.outlet_id;
    let variant_ids = req.variant_ids;
    let ot_owned = order_type.clone();

    let out = with_tenant_tx(&st.pg, tid, ctx.user.user_id, move |mut tx| async move {
        let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(outlet_id)
        .bind(tid)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if outlet_ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }

        let (today, _) = tenant_local_now_in_tx(&mut tx, tid).await?;

        type Row = (
            Uuid,
            Uuid,
            Uuid,
            String,
            String,
            String,
            String,
            bool,
            bool,
            bool,
            bool,
            Decimal,
            Option<Decimal>,
            Option<Uuid>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT pv.id, pv.product_id, pv.linked_inventory_item_id, p.name, pv.name, \
                    pv.sku_code, pv.product_fulfillment_mode::text, p.is_ready_stock_enabled, \
                    p.is_preorder_enabled, pv.is_active, \
                    (pv.deleted_at IS NULL AND p.deleted_at IS NULL) AS product_available, \
                    pv.selling_price, ii.min_stock_alert, \
                    (SELECT pp.id FROM product_plans pp \
                     WHERE pp.tenant_id=pv.tenant_id AND pp.launched_product_id=pv.product_id \
                       AND pp.deleted_at IS NULL LIMIT 1) AS source_plan_id \
             FROM product_variants pv \
             JOIN products p ON p.id=pv.product_id AND p.tenant_id=pv.tenant_id \
             LEFT JOIN inventory_items ii ON ii.id=pv.linked_inventory_item_id AND ii.tenant_id=pv.tenant_id \
             WHERE pv.tenant_id=$1 AND pv.id = ANY($2)",
        )
        .bind(tid)
        .bind(&variant_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let item_ids: Vec<Uuid> = rows.iter().map(|r| r.2).collect();
        let stock_rows: Vec<(Uuid, Decimal, bool)> = if item_ids.is_empty() {
            Vec::new()
        } else {
            sqlx::query_as(
                "SELECT inventory_item_id, COALESCE(SUM(qty_remaining), 0), \
                        COALESCE(BOOL_OR(expiry_date IS NOT NULL AND expiry_date <= ($3::date + 7)), false) \
                 FROM inventory_lots \
                 WHERE tenant_id=$1 AND outlet_id=$2 AND inventory_item_id = ANY($4) \
                   AND deleted_at IS NULL AND has_negative_conflict=FALSE AND qty_remaining > 0 \
                   AND (expiry_date IS NULL OR expiry_date >= $3::date) \
                 GROUP BY inventory_item_id",
            )
            .bind(tid)
            .bind(outlet_id)
            .bind(today)
            .bind(&item_ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_db_err)?
        };
        let stock_map: HashMap<Uuid, (Decimal, bool)> =
            stock_rows.into_iter().map(|(id, q, e)| (id, (q, e))).collect();

        let dtos = rows
            .into_iter()
            .map(|r| {
                let (qty, exp) = stock_map
                    .get(&r.2)
                    .copied()
                    .unwrap_or((Decimal::ZERO, false));
                let mode_ok = r.9 && r.10 && is_mode_compatible(&ot_owned, &r.6, r.7, r.8);
                VariantAvailabilityDto {
                    variant_id: r.0,
                    product_id: r.1,
                    linked_inventory_item_id: r.2,
                    product_name: r.3,
                    variant_name: r.4,
                    sku_code: r.5,
                    product_fulfillment_mode: r.6,
                    is_ready_stock_enabled: r.7,
                    is_preorder_enabled: r.8,
                    is_active: r.9,
                    product_available: r.10,
                    mode_compatible: mode_ok,
                    selling_price: round_scale4(r.11).to_string(),
                    available_qty: round_scale4(qty).to_string(),
                    has_expiring_soon: exp,
                    min_stock_alert: r.12.map(|v| round_scale4(v).to_string()),
                    source_plan_id: r.13,
                }
            })
            .collect();
        Ok((dtos, tx))
    })
    .await?;

    Ok(Json(ApiEnvelope::ok(out, "Status ketersediaan varian")))
}
