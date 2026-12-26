use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::routes::catalog_routes::ProductDto;
use crate::routes::catalog_variant_routes::fetch_variants_for_product;
use crate::routes::inventory_lot_routes::InventoryLotDto;
use crate::routes::master_payment_routes::PaymentMethodDto;
use crate::services::pos_sync_types::{PosSyncPullData, PosSyncPullQuery};
use crate::services::promotion_service::list_public_promotions_in_tx;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

type ProductRow = (
    Uuid,
    Uuid,
    String,
    String,
    Option<String>,
    bool,
    bool,
    bool,
    Option<Uuid>,
    Option<String>,
    DateTime<Utc>,
);
type PaymentMethodRow = (
    Uuid,
    String,
    String,
    String,
    bool,
    bool,
    Option<String>,
    Option<String>,
    Option<Uuid>,
    Option<String>,
    bool,
    DateTime<Utc>,
);
type LotPullRow = (
    Uuid,
    Uuid,
    Uuid,
    Uuid,
    String,
    String,
    String,
    String,
    Option<NaiveDate>,
    Decimal,
    Decimal,
    Decimal,
    bool,
    DateTime<Utc>,
);

fn parse_cursor(raw: Option<&str>) -> AppResult<Option<DateTime<Utc>>> {
    let Some(s) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(s)
        .map(|dt| Some(dt.with_timezone(&Utc)))
        .map_err(|_| {
            AppError::validation("cursor", "Format cursor wajib timestamp RFC3339 yang valid")
        })
}

/// Delta cursor pull of products, active payment methods, outlet lots, tax rates, and active promotions.
pub async fn pull_pos_catalog(
    st: &AppState,
    t: &TenantContext,
    q: &PosSyncPullQuery,
) -> AppResult<PosSyncPullData> {
    let cursor_ts = parse_cursor(q.cursor.as_deref())?;
    let limit = i64::from(q.limit.unwrap_or(200).clamp(1, 500));
    let outlet_id = q.outlet_id;
    let tenant_id = t.tenant_id;
    let user_id = t.user.user_id;

    with_tenant_tx(&st.pg, tenant_id, user_id, move |mut tx| async move {
        let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(outlet_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if outlet_ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }

        let (tax_enabled, tax_rate_pct, service_charge_pct): (bool, Decimal, Decimal) =
            sqlx::query_as(
                "SELECT tax_enabled, tax_rate_pct, service_charge_pct FROM tenants WHERE id=$1",
            )
            .bind(tenant_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_db_err)?;

        let prod_rows: Vec<ProductRow> = sqlx::query_as(
            "SELECT p.id, p.category_id, p.name, p.slug, p.description, \
                    p.is_preorder_enabled, p.is_ready_stock_enabled, p.is_published_storefront, \
                    p.image_asset_id, m.public_url, p.updated_at \
             FROM products p \
             LEFT JOIN public_media_assets m ON m.id = p.image_asset_id AND m.tenant_id = p.tenant_id \
             WHERE p.tenant_id=$1 AND p.deleted_at IS NULL \
               AND ($2::timestamptz IS NULL OR p.updated_at > $2) \
             ORDER BY p.updated_at ASC, p.id ASC \
             LIMIT $3",
        )
        .bind(tenant_id)
        .bind(cursor_ts)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let mut max_ts = cursor_ts.unwrap_or_else(Utc::now);
        let mut products = Vec::with_capacity(prod_rows.len());
        for r in prod_rows {
            if r.10 > max_ts {
                max_ts = r.10;
            }
            let variants = fetch_variants_for_product(&mut tx, tenant_id, r.0, false).await?;
            products.push(ProductDto {
                id: r.0,
                category_id: r.1,
                name: r.2,
                slug: r.3,
                description: r.4,
                is_preorder_enabled: r.5,
                is_ready_stock_enabled: r.6,
                is_published_storefront: r.7,
                image_asset_id: r.8,
                image_public_url: r.9,
                variants,
            });
        }

        let pm_rows: Vec<PaymentMethodRow> = sqlx::query_as(
            "SELECT pm.id, pm.code, pm.name, pm.channel_type::text, pm.is_offline_allowed, \
                    pm.requires_manual_verification, pm.account_number, pm.account_holder, \
                    pm.static_qris_asset_id, m.public_url, pm.is_active, pm.updated_at \
             FROM payment_methods pm \
             LEFT JOIN public_media_assets m ON m.id = pm.static_qris_asset_id AND m.tenant_id = pm.tenant_id \
             WHERE pm.tenant_id=$1 AND pm.deleted_at IS NULL \
               AND ($2::timestamptz IS NULL OR pm.updated_at > $2) \
             ORDER BY pm.updated_at ASC, pm.id ASC \
             LIMIT $3",
        )
        .bind(tenant_id)
        .bind(cursor_ts)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let payment_methods = pm_rows
            .into_iter()
            .map(|r| {
                if r.11 > max_ts {
                    max_ts = r.11;
                }
                PaymentMethodDto {
                    id: r.0,
                    code: r.1,
                    name: r.2,
                    channel_type: r.3,
                    is_offline_allowed: r.4,
                    requires_manual_verification: r.5,
                    account_number: r.6,
                    account_holder: r.7,
                    static_qris_asset_id: r.8,
                    static_qris_public_url: r.9,
                    is_active: r.10,
                }
            })
            .collect();

        let lot_rows: Vec<LotPullRow> = sqlx::query_as(
            "SELECT l.id, l.outlet_id, l.storage_location_id, l.inventory_item_id, \
                    ii.sku_code, ii.name, l.lot_code, l.source_type::text, l.expiry_date, \
                    l.qty_remaining, l.remaining_value, l.actual_unit_cost, \
                    l.has_negative_conflict, l.updated_at \
             FROM inventory_lots l \
             JOIN inventory_items ii ON ii.id = l.inventory_item_id AND ii.tenant_id = l.tenant_id \
             WHERE l.tenant_id=$1 AND l.outlet_id=$2 AND l.deleted_at IS NULL \
               AND ($3::timestamptz IS NULL OR l.updated_at > $3) \
             ORDER BY l.updated_at ASC, l.id ASC \
             LIMIT $4",
        )
        .bind(tenant_id)
        .bind(outlet_id)
        .bind(cursor_ts)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db_err)?;

        let lots = lot_rows
            .into_iter()
            .map(|r| {
                if r.13 > max_ts {
                    max_ts = r.13;
                }
                InventoryLotDto {
                    id: r.0,
                    outlet_id: r.1,
                    outlet_name: String::new(),
                    storage_location_id: r.2,
                    storage_location_name: String::new(),
                    warehouse_name: String::new(),
                    temperature_zone: None,
                    inventory_item_id: r.3,
                    item_sku: r.4,
                    item_name: r.5,
                    item_type: String::new(),
                    base_unit_code: String::new(),
                    base_unit_name: String::new(),
                    image_url: None,
                    lot_code: r.6,
                    source_type: r.7,
                    source_ref_id: None,
                    source_ref_code: None,
                    supplier_name: None,
                    produced_at: None,
                    expiry_date: r.8,
                    received_date: None,
                    qty_initial: String::new(),
                    qty_remaining: round_scale4(r.9).to_string(),
                    initial_total_value: String::new(),
                    remaining_value: round_scale4(r.10).to_string(),
                    actual_unit_cost: round_scale4(r.11).to_string(),
                    has_negative_conflict: r.12,
                }
            })
            .collect();

        let promotions = list_public_promotions_in_tx(&mut tx, tenant_id).await?;

        Ok((
            PosSyncPullData {
                next_cursor: max_ts.to_rfc3339(),
                products,
                payment_methods,
                lots,
                tax_enabled,
                tax_rate_pct: round_scale4(tax_rate_pct).to_string(),
                service_charge_pct: round_scale4(service_charge_pct).to_string(),
                promotions,
            },
            tx,
        ))
    })
    .await
}
