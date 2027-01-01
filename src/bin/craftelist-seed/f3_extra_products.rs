use chrono::{Duration, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::PgPool;
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::AppResult;

use crate::f1_f2::SeedTenantContext;

struct ExtraProductSpec<'a> {
    sku: &'a str,
    slug: &'a str,
    name: &'a str,
    variant_name: &'a str,
    description: &'a str,
    cat_key: &'a str,
    cogs: &'a str,
    price: &'a str,
    opening_qty: &'a str,
}

fn dec(v: &str) -> Decimal {
    v.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

/// Ensures Oven Ibu has >= 9 distinct published bakery products (10 SKUs) with realistic
/// HPP margins and ready-stock FEFO lots for Promo Studio margin simulation, POS & Storefront.
pub async fn run_f3_extra_products(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let uid = tctx.owner_id;
    let out_id = tctx.out_pusat_id;
    let etalase_id = tctx.etalase_id;

    let specs = [
        ExtraProductSpec {
            sku: "BLB-01",
            slug: "bolu-banana-walnut",
            name: "Bolu Banana Walnut Loaf",
            variant_name: "Loaf 22cm",
            description: "Bolu pisang ambon lembut dengan taburan kacang kenari panggang.",
            cat_key: "PROD_CAKE",
            cogs: "18000",
            price: "42000",
            opening_qty: "12",
        },
        ExtraProductSpec {
            sku: "RGT-01",
            slug: "roti-tawar-brioche",
            name: "Roti Tawar Brioche Susu",
            variant_name: "Loaf 450g",
            description: "Brioche empuk bermentega Prancis, cocok untuk sarapan keluarga.",
            cat_key: "PROD_ROTI",
            cogs: "14000",
            price: "32000",
            opening_qty: "15",
        },
        ExtraProductSpec {
            sku: "CBP-01",
            slug: "cinnamon-roll-cream",
            name: "Cinnamon Roll Cream Cheese",
            variant_name: "Satuan Regular",
            description: "Gulungan kayu manis harum dengan frosting cream cheese gurih.",
            cat_key: "PROD_ROTI",
            cogs: "9500",
            price: "26000",
            opening_qty: "20",
        },
        ExtraProductSpec {
            sku: "FCT-01",
            slug: "fudge-cookies-almond",
            name: "Fudge Cookies Almond Choco",
            variant_name: "Toples Isi 8",
            description: "Soft-baked cookies cokelat pekat dengan potongan almond renyah.",
            cat_key: "PROD_CAKE",
            cogs: "16500",
            price: "45000",
            opening_qty: "14",
        },
        ExtraProductSpec {
            sku: "HMP-01",
            slug: "hampers-artisan-box",
            name: "Hampers Artisan Bakery Box",
            variant_name: "Box Eksklusif Isi 6",
            description: "Paket hadiah berisi kurasi roti dan pastry favorit dengan pita linen.",
            cat_key: "PROD_CAKE",
            cogs: "58000",
            price: "135000",
            opening_qty: "8",
        },
    ];

    with_tenant_tx(pool, tid, uid, move |mut tx| async move {
        let unit_id: (Uuid,) = sqlx::query_as(
            "SELECT id FROM units WHERE tenant_id=$1 AND LOWER(code) IN ('pcs','bh','unit') AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid)
        .fetch_one(&mut *tx)
        .await?;

        for s in specs {
            let cat_name = if s.cat_key == "PROD_CAKE" { "Cake & Kue" } else { "Roti & Pastry" };
            let cat_row: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM categories WHERE tenant_id=$1 AND category_scope='PRODUCT'::category_scope AND name=$2 AND deleted_at IS NULL LIMIT 1",
            )
            .bind(tid)
            .bind(cat_name)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((cat_id,)) = cat_row else { continue; };

            let cogs = round_scale4(dec(s.cogs));
            let price = round_scale4(dec(s.price));
            let qty = round_scale4(dec(s.opening_qty));

            let item_ex: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM inventory_items WHERE tenant_id=$1 AND sku_code=$2 AND deleted_at IS NULL LIMIT 1",
            )
            .bind(tid)
            .bind(s.sku)
            .fetch_optional(&mut *tx)
            .await?;
            let item_id = if let Some((id,)) = item_ex {
                id
            } else {
                let id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO inventory_items \
                        (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, \
                         pack_size_base_qty, reference_unit_cost, min_stock_alert) \
                     VALUES ($1,$2,$3,$4,'FINISHED_GOOD'::inventory_item_type,$5,$6,1,$7,3)",
                )
                .bind(id).bind(tid).bind(s.sku).bind(s.name).bind(cat_id).bind(unit_id.0).bind(cogs)
                .execute(&mut *tx).await?;
                id
            };

            let prod_ex: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM products WHERE tenant_id=$1 AND slug=$2 AND deleted_at IS NULL LIMIT 1",
            )
            .bind(tid)
            .bind(s.slug)
            .fetch_optional(&mut *tx)
            .await?;
            let prod_id = if let Some((id,)) = prod_ex {
                id
            } else {
                let id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO products \
                        (id, tenant_id, category_id, name, slug, description, \
                         is_preorder_enabled, is_ready_stock_enabled, is_published_storefront) \
                     VALUES ($1,$2,$3,$4,$5,$6,TRUE,TRUE,TRUE)",
                )
                .bind(id).bind(tid).bind(cat_id).bind(s.name).bind(s.slug).bind(s.description)
                .execute(&mut *tx).await?;
                id
            };

            let var_ex: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM product_variants WHERE tenant_id=$1 AND sku_code=$2 AND deleted_at IS NULL LIMIT 1",
            )
            .bind(tid)
            .bind(s.sku)
            .fetch_optional(&mut *tx)
            .await?;
            if var_ex.is_none() {
                sqlx::query(
                    "INSERT INTO product_variants \
                        (id, tenant_id, product_id, sku_code, name, linked_inventory_item_id, \
                         product_fulfillment_mode, po_quota_weight, selling_price, is_active) \
                     VALUES ($1,$2,$3,$4,$5,$6,'HYBRID'::product_fulfillment_mode,1,$7,TRUE)",
                )
                .bind(Uuid::now_v7()).bind(tid).bind(prod_id).bind(s.sku).bind(s.variant_name).bind(item_id).bind(price)
                .execute(&mut *tx).await?;
            }

            let lot_code = format!("LOT-SEED-{}", s.sku);
            let lot_ex: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM inventory_lots WHERE tenant_id=$1 AND outlet_id=$2 AND lot_code=$3 AND deleted_at IS NULL LIMIT 1",
            )
            .bind(tid).bind(out_id).bind(&lot_code).fetch_optional(&mut *tx).await?;
            if lot_ex.is_none() {
                let total_val = round_scale4(cogs * qty);
                let exp = Utc::now().date_naive() + Duration::days(30);
                let lot_id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO inventory_lots \
                        (id, tenant_id, outlet_id, storage_location_id, inventory_item_id, lot_code, \
                         source_type, expiry_date, qty_initial, qty_remaining, \
                         initial_total_value, remaining_value, actual_unit_cost) \
                     VALUES ($1,$2,$3,$4,$5,$6,'ADJUSTMENT'::inventory_lot_source_type,$7,$8,$8,$9,$9,$10)",
                )
                .bind(lot_id).bind(tid).bind(out_id).bind(etalase_id).bind(item_id)
                .bind(&lot_code).bind(exp).bind(qty).bind(total_val).bind(cogs)
                .execute(&mut *tx).await?;
                sqlx::query(
                    "INSERT INTO stock_movements \
                        (id, tenant_id, outlet_id, inventory_lot_id, inventory_item_id, movement_type, \
                         qty_delta, value_delta, ref_table, ref_id, idempotency_key) \
                     VALUES ($1,$2,$3,$4,$5,'OPNAME_ADJ'::stock_movement_type,$6,$7,'inventory_lots',$4,$8) \
                     ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
                )
                .bind(Uuid::now_v7()).bind(tid).bind(out_id).bind(lot_id).bind(item_id)
                .bind(qty).bind(total_val).bind(format!("seed-extra-lot-{lot_code}"))
                .execute(&mut *tx).await?;
            }

            // Ensure active recipe exists so live_hpp_murni_low & SP-06 margin detection work
            let rec_ex: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM recipes WHERE tenant_id=$1 AND output_inventory_item_id=$2 AND is_active=TRUE AND deleted_at IS NULL LIMIT 1",
            )
            .bind(tid).bind(item_id).fetch_optional(&mut *tx).await?;
            if rec_ex.is_none() {
                let ing_row: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM inventory_items WHERE tenant_id=$1 AND item_type='RAW_MATERIAL'::inventory_item_type AND deleted_at IS NULL ORDER BY sku_code ASC LIMIT 1",
                )
                .bind(tid).fetch_optional(&mut *tx).await?;
                if let Some((ing_id,)) = ing_row {
                    let rid = Uuid::now_v7();
                    sqlx::query(
                        "INSERT INTO recipes \
                            (id, tenant_id, output_inventory_item_id, name, version, is_active, \
                             base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
                             ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
                             estimated_prep_minutes, bake_loss_pct) \
                         VALUES ($1,$2,$3,$4,1,TRUE,1,4,20,30,10,20,5,30,50,60,6)",
                    )
                    .bind(rid).bind(tid).bind(item_id).bind(format!("Resep {}", s.name))
                    .execute(&mut *tx).await?;
                    sqlx::query(
                        "INSERT INTO recipe_ingredients \
                            (id, tenant_id, recipe_id, inventory_item_id, qty_per_base_recipe, scales_with_yield, is_packaging) \
                         VALUES ($1,$2,$3,$4,250,TRUE,FALSE)",
                    )
                    .bind(Uuid::now_v7()).bind(tid).bind(rid).bind(ing_id)
                    .execute(&mut *tx).await?;
                }
            }
        }

        // Also ensure RSK-12 (Roti Sobek Isi 12) has an active recipe
        let rsk12_item: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM inventory_items WHERE tenant_id=$1 AND UPPER(sku_code)='RSK-12' AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).fetch_optional(&mut *tx).await?;
        if let Some((rsk12_id,)) = rsk12_item {
            let rec_ex: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM recipes WHERE tenant_id=$1 AND output_inventory_item_id=$2 AND is_active=TRUE AND deleted_at IS NULL LIMIT 1",
            )
            .bind(tid).bind(rsk12_id).fetch_optional(&mut *tx).await?;
            if rec_ex.is_none() {
                let ing_row: Option<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM inventory_items WHERE tenant_id=$1 AND UPPER(sku_code)='BHN-08' AND deleted_at IS NULL LIMIT 1",
                )
                .bind(tid).fetch_optional(&mut *tx).await?;
                if let Some((ing_id,)) = ing_row {
                    let rid = Uuid::now_v7();
                    sqlx::query(
                        "INSERT INTO recipes \
                            (id, tenant_id, output_inventory_item_id, name, version, is_active, \
                             base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
                             ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
                             estimated_prep_minutes, bake_loss_pct) \
                         VALUES ($1,$2,$3,'Resep Roti Sobek Keju Isi 12',1,TRUE,1,2,20,30,10,20,5,30,50,150,8)",
                    )
                    .bind(rid).bind(tid).bind(rsk12_id).execute(&mut *tx).await?;
                    sqlx::query(
                        "INSERT INTO recipe_ingredients \
                            (id, tenant_id, recipe_id, inventory_item_id, qty_per_base_recipe, scales_with_yield, is_packaging) \
                         VALUES ($1,$2,$3,$4,500,TRUE,FALSE)",
                    )
                    .bind(Uuid::now_v7()).bind(tid).bind(rid).bind(ing_id)
                    .execute(&mut *tx).await?;
                }
            }
        }

        // Backfill product_images primary rows for any oven-ibu product with image_asset_id
        sqlx::query(
            "INSERT INTO product_images (id, tenant_id, product_id, media_asset_id, sort_order, is_primary) \
             SELECT gen_random_uuid(), p.tenant_id, p.id, p.image_asset_id, 0, TRUE \
             FROM products p \
             JOIN public_media_assets m ON m.id=p.image_asset_id AND m.tenant_id=p.tenant_id AND m.deleted_at IS NULL \
             WHERE p.tenant_id=$1 AND p.deleted_at IS NULL AND p.image_asset_id IS NOT NULL \
               AND NOT EXISTS (SELECT 1 FROM product_images pi WHERE pi.tenant_id=p.tenant_id AND pi.product_id=p.id AND pi.is_primary=TRUE) \
             ON CONFLICT (tenant_id, product_id, media_asset_id) DO NOTHING",
        )
        .bind(tid).execute(&mut *tx).await?;
        Ok(((), tx))
    })
    .await
}
