use std::collections::HashMap;

use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::{AppError, AppResult};

use crate::f1_f2::SeedTenantContext;

#[derive(Debug, Clone)]
pub struct SeedF3Context {
    pub items: HashMap<String, Uuid>,
    pub item_costs: HashMap<String, Decimal>,
    pub recipes: HashMap<String, Uuid>,
}

struct ItemSeed<'a> {
    sku: &'a str,
    name: &'a str,
    item_type: &'a str,
    cat_key: &'a str,
    unit_key: &'a str,
    cost: &'a str,
    min_alert: &'a str,
    sub_group: Option<&'a str>,
    use_chiller: bool,
}

struct RecipeIngSeed<'a> {
    sku: &'a str,
    qty: &'a str,
    scales: bool,
    is_packaging: bool,
    sub_group: Option<&'a str>,
}

fn dec(val: &str) -> Decimal {
    val.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

async fn ensure_item(
    tx: &mut Transaction<'_, Postgres>,
    ctx: &SeedTenantContext,
    spec: ItemSeed<'_>,
) -> AppResult<(Uuid, Decimal)> {
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM inventory_items WHERE tenant_id = $1 AND sku_code = $2 AND deleted_at IS NULL",
    )
    .bind(ctx.oven_tenant_id)
    .bind(spec.sku)
    .fetch_optional(&mut **tx)
    .await?;
    let cost = dec(spec.cost);
    if let Some((id,)) = existing {
        return Ok((id, cost));
    }
    let cat_id = *ctx
        .categories
        .get(spec.cat_key)
        .ok_or_else(|| AppError::Internal("category missing".to_owned()))?;
    let unit_id = *ctx
        .units
        .get(spec.unit_key)
        .ok_or_else(|| AppError::Internal("unit missing".to_owned()))?;
    let loc_id = if spec.use_chiller {
        ctx.chiller_id
    } else {
        ctx.rak_kering_id
    };
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO inventory_items \
         (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, \
          pack_size_base_qty, reference_unit_cost, min_stock_alert, \
          default_storage_location_id, substitution_group) \
         VALUES ($1, $2, $3, $4, $5::inventory_item_type, $6, $7, 1, $8, $9, $10, $11)",
    )
    .bind(id)
    .bind(ctx.oven_tenant_id)
    .bind(spec.sku)
    .bind(spec.name)
    .bind(spec.item_type)
    .bind(cat_id)
    .bind(unit_id)
    .bind(cost)
    .bind(dec(spec.min_alert))
    .bind(loc_id)
    .bind(spec.sub_group)
    .execute(&mut **tx)
    .await?;
    Ok((id, cost))
}

struct ProductSeed<'a> {
    cat_key: &'a str,
    slug: &'a str,
    name: &'a str,
    description: &'a str,
    published: bool,
    variants: &'a [(&'a str, &'a str, Uuid, &'a str)],
}

struct RecipeSeed<'a> {
    output_sku: &'a str,
    name: &'a str,
    base_mult: &'a str,
    expected_yield: &'a str,
    prep_minutes: i32,
    bake_loss_pct: &'a str,
    ings: &'a [RecipeIngSeed<'a>],
}

async fn ensure_product_with_variants(
    tx: &mut Transaction<'_, Postgres>,
    ctx: &SeedTenantContext,
    spec: ProductSeed<'_>,
) -> AppResult<Uuid> {
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM products WHERE tenant_id = $1 AND slug = $2 AND deleted_at IS NULL",
    )
    .bind(ctx.oven_tenant_id)
    .bind(spec.slug)
    .fetch_optional(&mut **tx)
    .await?;
    let product_id = if let Some((id,)) = existing {
        id
    } else {
        let cat_id = *ctx
            .categories
            .get(spec.cat_key)
            .ok_or_else(|| AppError::Internal("category missing".to_owned()))?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO products \
             (id, tenant_id, category_id, name, slug, description, \
              is_preorder_enabled, is_ready_stock_enabled, is_published_storefront) \
             VALUES ($1, $2, $3, $4, $5, $6, TRUE, TRUE, $7)",
        )
        .bind(id)
        .bind(ctx.oven_tenant_id)
        .bind(cat_id)
        .bind(spec.name)
        .bind(spec.slug)
        .bind(spec.description)
        .bind(spec.published)
        .execute(&mut **tx)
        .await?;
        id
    };

    for (sku, v_name, fg_id, price) in spec.variants {
        let v_exists: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM product_variants WHERE tenant_id = $1 AND sku_code = $2 AND deleted_at IS NULL",
        )
        .bind(ctx.oven_tenant_id)
        .bind(*sku)
        .fetch_optional(&mut **tx)
        .await?;
        if v_exists.is_none() {
            sqlx::query(
                "INSERT INTO product_variants \
                 (id, tenant_id, product_id, sku_code, name, linked_inventory_item_id, \
                  product_fulfillment_mode, po_quota_weight, selling_price, is_active) \
                 VALUES ($1, $2, $3, $4, $5, $6, 'HYBRID'::product_fulfillment_mode, 1, $7, TRUE)",
            )
            .bind(Uuid::now_v7())
            .bind(ctx.oven_tenant_id)
            .bind(product_id)
            .bind(*sku)
            .bind(*v_name)
            .bind(*fg_id)
            .bind(dec(price))
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(product_id)
}

async fn ensure_recipe(
    tx: &mut Transaction<'_, Postgres>,
    ctx: &SeedTenantContext,
    items: &HashMap<String, Uuid>,
    spec: RecipeSeed<'_>,
) -> AppResult<Uuid> {
    let out_id = *items
        .get(spec.output_sku)
        .ok_or_else(|| AppError::Internal("output item missing".to_owned()))?;
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM recipes \
         WHERE tenant_id = $1 AND output_inventory_item_id = $2 AND version = 1 AND deleted_at IS NULL",
    )
    .bind(ctx.oven_tenant_id)
    .bind(out_id)
    .fetch_optional(&mut **tx)
    .await?;
    let rid = if let Some((id,)) = existing {
        id
    } else {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO recipes \
             (id, tenant_id, output_inventory_item_id, name, version, is_active, \
              base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
              ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
              estimated_prep_minutes, bake_loss_pct) \
             VALUES ($1, $2, $3, $4, 1, TRUE, $5, $6, 20, 30, 10, 20, 5, 30, 50, $7, $8)",
        )
        .bind(id)
        .bind(ctx.oven_tenant_id)
        .bind(out_id)
        .bind(spec.name)
        .bind(dec(spec.base_mult))
        .bind(dec(spec.expected_yield))
        .bind(spec.prep_minutes)
        .bind(dec(spec.bake_loss_pct))
        .execute(&mut **tx)
        .await?;
        id
    };
    for ing in spec.ings {
        let ing_id = *items
            .get(ing.sku)
            .ok_or_else(|| AppError::Internal("recipe ing missing".to_owned()))?;
        sqlx::query(
            "INSERT INTO recipe_ingredients \
             (id, tenant_id, recipe_id, inventory_item_id, qty_per_base_recipe, \
              scales_with_yield, is_packaging, substitution_group) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             ON CONFLICT (tenant_id, recipe_id, inventory_item_id) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(ctx.oven_tenant_id)
        .bind(rid)
        .bind(ing_id)
        .bind(dec(ing.qty))
        .bind(ing.scales)
        .bind(ing.is_packaging)
        .bind(ing.sub_group)
        .execute(&mut **tx)
        .await?;
    }
    Ok(rid)
}

pub async fn run_f3(pool: &PgPool, ctx: &SeedTenantContext) -> AppResult<SeedF3Context> {
    let ctx_clone = ctx.clone();
    let res = with_tenant_tx(pool, ctx.oven_tenant_id, ctx.owner_id, move |mut tx| async move {
        let mut items = HashMap::new();
        let mut item_costs = HashMap::new();

        let defs = [
            ("BHN-01", "DCC (Colatta)", "RAW_MATERIAL", "INV_UTAMA", "gr", "80.0000", "500", None, false),
            ("BHN-02", "MINYAK GORENG", "RAW_MATERIAL", "INV_UTAMA", "ml", "22.5000", "200", None, false),
            ("BHN-03", "BUTTER (Anchor)", "RAW_MATERIAL", "INV_DAIRY", "gr", "248.8889", "250", None, true),
            ("BHN-04", "MARGARIN", "RAW_MATERIAL", "INV_UTAMA", "gr", "45.0000", "300", None, false),
            ("BHN-05", "TELUR", "RAW_MATERIAL", "INV_DAIRY", "butir", "1875.0000", "12", None, true),
            ("BHN-06", "GULA PASIR", "RAW_MATERIAL", "INV_UTAMA", "gr", "20.0000", "500", None, false),
            ("BHN-07", "GARAM", "RAW_MATERIAL", "INV_UTAMA", "gr", "15.0000", "100", None, false),
            ("BHN-08", "TEPUNG PRODANG", "RAW_MATERIAL", "INV_UTAMA", "gr", "13.0000", "1000", None, false),
            ("BHN-09", "ESPRESSO", "RAW_MATERIAL", "INV_UTAMA", "gr", "1100.0000", "0", None, false),
            ("BHN-10", "COKELAT BUBUK (Van Houten)", "RAW_MATERIAL", "INV_UTAMA", "gr", "272.7273", "100", Some("COKELAT_BUBUK"), false),
            ("BHN-11", "COKELAT BUBUK (Bensdorp)", "RAW_MATERIAL", "INV_UTAMA", "gr", "110.0000", "100", Some("COKELAT_BUBUK"), false),
            ("BHN-12", "ALMOND SLICE", "RAW_MATERIAL", "INV_UTAMA", "gr", "220.0000", "100", None, false),
            ("BHN-13", "KEJU CHEDDAR", "RAW_MATERIAL", "INV_DAIRY", "gr", "60.0000", "200", None, true),
            ("BHN-15", "KACANG TANAH", "RAW_MATERIAL", "INV_UTAMA", "gr", "70.0000", "0", None, false),
            ("BHN-16", "CHOCOCHIP", "RAW_MATERIAL", "INV_UTAMA", "gr", "110.0000", "100", None, false),
            ("KMS-02", "BOX 20X10", "PACKAGING", "INV_KEMASAN", "pcs", "2000.0000", "20", None, false),
            ("KMS-04", "STIKER", "PACKAGING", "INV_KEMASAN", "pcs", "70.0000", "50", None, false),
            ("BHN-20", "SUSU UHT FULL CREAM", "RAW_MATERIAL", "INV_DAIRY", "ml", "18.0000", "1000", None, true),
            ("BHN-21", "RAGI INSTAN", "RAW_MATERIAL", "INV_UTAMA", "gr", "160.0000", "250", None, false),
            ("BHN-22", "PASTA PANDAN", "RAW_MATERIAL", "INV_UTAMA", "ml", "120.0000", "100", None, false),
            ("SUB-GANACHE", "Ganache Cokelat Premium", "SUB_RECIPE", "INV_UTAMA", "gr", "55.2000", "0", None, true),
            ("BCG-REG", "Brownies Citra Reguler 20x10", "FINISHED_GOOD", "PROD_CAKE", "pcs", "35027.0000", "2", None, false),
            ("RSK-06", "Roti Sobek Keju Isi 6", "FINISHED_GOOD", "PROD_ROTI", "pcs", "14500.0000", "2", None, false),
            ("RSK-12", "Roti Sobek Keju Isi 12", "FINISHED_GOOD", "PROD_ROTI", "pcs", "28000.0000", "2", None, false),
            ("CRB-01", "Croissant Butter Artisanal", "FINISHED_GOOD", "PROD_ROTI", "pcs", "11000.0000", "4", None, false),
            ("CFP-01", "Chiffon Cake Pandan", "FINISHED_GOOD", "PROD_CAKE", "pcs", "24000.0000", "2", None, false),
        ];
        for (sku, name, item_type, cat_key, unit_key, cost, min_alert, sub_group, chiller) in defs {
            let (id, c) = ensure_item(&mut tx, &ctx_clone, ItemSeed {
                sku, name, item_type, cat_key, unit_key, cost, min_alert, sub_group, use_chiller: chiller,
            }).await?;
            items.insert(sku.to_owned(), id);
            item_costs.insert(sku.to_owned(), c);
        }

        let mut recipes = HashMap::new();
        recipes.insert("SUB-GANACHE".to_owned(), ensure_recipe(
            &mut tx, &ctx_clone, &items, RecipeSeed {
                output_sku: "SUB-GANACHE", name: "Resep Ganache Cokelat Premium",
                base_mult: "1", expected_yield: "500", prep_minutes: 25, bake_loss_pct: "0",
                ings: &[
                    RecipeIngSeed { sku: "BHN-01", qty: "300", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-20", qty: "200", scales: true, is_packaging: false, sub_group: None },
                ],
            },
        ).await?);

        recipes.insert("BCG-REG".to_owned(), ensure_recipe(
            &mut tx, &ctx_clone, &items, RecipeSeed {
                output_sku: "BCG-REG", name: "Resep BCG-REG",
                base_mult: "4", expected_yield: "5", prep_minutes: 90, bake_loss_pct: "0",
                ings: &[
                    RecipeIngSeed { sku: "BHN-01", qty: "150", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-02", qty: "30", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-03", qty: "0", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-04", qty: "60", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-05", qty: "2", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-06", qty: "100", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-07", qty: "1", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-08", qty: "100", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-09", qty: "0", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-10", qty: "20", scales: true, is_packaging: false, sub_group: Some("COKELAT_BUBUK") },
                    RecipeIngSeed { sku: "BHN-12", qty: "5", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-13", qty: "5", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-15", qty: "0", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-16", qty: "5", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "KMS-02", qty: "5", scales: false, is_packaging: true, sub_group: None },
                    RecipeIngSeed { sku: "KMS-04", qty: "5", scales: false, is_packaging: true, sub_group: None },
                ],
            },
        ).await?);

        recipes.insert("RSK-06".to_owned(), ensure_recipe(
            &mut tx, &ctx_clone, &items, RecipeSeed {
                output_sku: "RSK-06", name: "Resep Roti Sobek Keju",
                base_mult: "1", expected_yield: "6", prep_minutes: 150, bake_loss_pct: "8",
                ings: &[
                    RecipeIngSeed { sku: "BHN-08", qty: "500", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-04", qty: "60", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-06", qty: "80", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-05", qty: "2", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-13", qty: "120", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-20", qty: "200", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-21", qty: "10", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "KMS-02", qty: "6", scales: false, is_packaging: true, sub_group: None },
                ],
            },
        ).await?);

        recipes.insert("CRB-01".to_owned(), ensure_recipe(
            &mut tx, &ctx_clone, &items, RecipeSeed {
                output_sku: "CRB-01", name: "Resep Croissant Butter",
                base_mult: "1", expected_yield: "4", prep_minutes: 180, bake_loss_pct: "12",
                ings: &[
                    RecipeIngSeed { sku: "BHN-08", qty: "300", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-03", qty: "120", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "SUB-GANACHE", qty: "80", scales: true, is_packaging: false, sub_group: None },
                ],
            },
        ).await?);

        recipes.insert("CFP-01".to_owned(), ensure_recipe(
            &mut tx, &ctx_clone, &items, RecipeSeed {
                output_sku: "CFP-01", name: "Resep Chiffon Pandan",
                base_mult: "1", expected_yield: "4", prep_minutes: 95, bake_loss_pct: "10",
                ings: &[
                    RecipeIngSeed { sku: "BHN-08", qty: "250", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-05", qty: "8", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-03", qty: "80", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-22", qty: "20", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "BHN-06", qty: "160", scales: true, is_packaging: false, sub_group: None },
                    RecipeIngSeed { sku: "KMS-02", qty: "4", scales: false, is_packaging: true, sub_group: None },
                ],
            },
        ).await?);

        ensure_product_with_variants(&mut tx, &ctx_clone, ProductSeed {
            cat_key: "PROD_CAKE", slug: "bcg-reg", name: "Brownies Citra Reguler 20x10",
            description: "Brownies cokelat panggang dengan tekstur fudgy dan aroma cokelat pekat.", published: true,
            variants: &[("BCG-REG", "Reguler 20x10", items["BCG-REG"], "55000")],
        }).await?;
        ensure_product_with_variants(&mut tx, &ctx_clone, ProductSeed {
            cat_key: "PROD_ROTI", slug: "roti-sobek-keju", name: "Roti Sobek Keju Lumer",
            description: "Roti lembut dengan isian keju cheddar melimpah.", published: true,
            variants: &[("RSK-06", "Isi 6", items["RSK-06"], "38000"), ("RSK-12", "Isi 12", items["RSK-12"], "70000")],
        }).await?;
        let crb_pid = ensure_product_with_variants(&mut tx, &ctx_clone, ProductSeed {
            cat_key: "PROD_ROTI", slug: "croissant-butter", name: "Croissant Butter Artisanal",
            description: "Croissant berlapis mentega dengan isian ganache cokelat.", published: true,
            variants: &[("CRB-01", "Original Butter", items["CRB-01"], "28000")],
        }).await?;
        // Selling price intentionally low relative to HPP to surface MARGIN_EROSION alert
        ensure_product_with_variants(&mut tx, &ctx_clone, ProductSeed {
            cat_key: "PROD_CAKE", slug: "chiffon-pandan", name: "Chiffon Cake Pandan",
            description: "Chiffon pandan lembut beraroma daun pandan pilihan.", published: false,
            variants: &[("CFP-01", "Loyang Mini", items["CFP-01"], "18000")],
        }).await?;

        let grp_existing: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM modifier_groups WHERE tenant_id = $1 AND name = 'Topping & Glaze Tambahan' AND deleted_at IS NULL LIMIT 1",
        ).bind(ctx_clone.oven_tenant_id).fetch_optional(&mut *tx).await?;
        let grp_id = if let Some((id,)) = grp_existing { id } else {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO modifier_groups (id, tenant_id, name, selection_mode, min_select, max_select, is_required) \
                 VALUES ($1, $2, 'Topping & Glaze Tambahan', 'MULTI'::modifier_selection_mode, 0, 3, FALSE)",
            ).bind(id).bind(ctx_clone.oven_tenant_id).execute(&mut *tx).await?;
            id
        };
        for (name, delta, sku, qty, trigger) in [
            ("Extra Glaze Cokelat", "6000", "SUB-GANACHE", "25", "ON_SALE_FULFILLMENT"),
            ("Extra Keju Parut", "5000", "BHN-13", "20", "ON_PRODUCTION"),
        ] {
            let m_exists: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM product_modifiers WHERE tenant_id = $1 AND modifier_group_id = $2 AND name = $3 AND deleted_at IS NULL LIMIT 1",
            ).bind(ctx_clone.oven_tenant_id).bind(grp_id).bind(name).fetch_optional(&mut *tx).await?;
            if m_exists.is_none() {
                sqlx::query(
                    "INSERT INTO product_modifiers \
                     (id, tenant_id, modifier_group_id, name, price_delta, \
                      linked_inventory_item_id, linked_qty_base, deduction_trigger) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8::modifier_deduction_trigger)",
                ).bind(Uuid::now_v7()).bind(ctx_clone.oven_tenant_id).bind(grp_id)
                .bind(name).bind(dec(delta)).bind(items[sku]).bind(dec(qty)).bind(trigger)
                .execute(&mut *tx).await?;
            }
        }
        sqlx::query(
            "INSERT INTO product_modifier_group_links (id, tenant_id, product_id, modifier_group_id, sort_order) \
             VALUES ($1, $2, $3, $4, 1) \
             ON CONFLICT (tenant_id, product_id, modifier_group_id) DO NOTHING",
        ).bind(Uuid::now_v7()).bind(ctx_clone.oven_tenant_id).bind(crb_pid).bind(grp_id)
        .execute(&mut *tx).await?;

        Ok((SeedF3Context { items, item_costs, recipes }, tx))
    }).await?;
    seed_roti_nusantara_catalog(pool, ctx.owner_id).await?;
    Ok(res)
}

async fn seed_roti_nusantara_catalog(pool: &PgPool, actor_id: Uuid) -> AppResult<()> {
    let row: Option<(Uuid, Uuid)> = craftelist_api::db::rls_tx::with_superadmin_tx(pool, actor_id, |mut tx| async move {
        let t: Option<(Uuid, Uuid)> = sqlx::query_as("SELECT id, owner_user_id FROM tenants WHERE slug='roti-nusantara' AND deleted_at IS NULL LIMIT 1").fetch_optional(&mut *tx).await?;
        Ok((t, tx))
    }).await?;
    let Some((tid, owner_id)) = row else { return Ok(()); };
    with_tenant_tx(pool, tid, owner_id, move |mut tx| async move {
        let cat: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM categories WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at ASC LIMIT 1").bind(tid).fetch_optional(&mut *tx).await?;
        let unit: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM units WHERE tenant_id=$1 AND deleted_at IS NULL ORDER BY created_at ASC LIMIT 1").bind(tid).fetch_optional(&mut *tx).await?;
        let (Some((cat_id,)), Some((unit_id,))) = (cat, unit) else { return Ok(((), tx)); };
        let mut fg_id = Uuid::now_v7();
        for (sku, name, itype, cost) in [("RN-BHN-01", "Tepung Protein Tinggi", "RAW_MATERIAL", "14000"), ("RN-FG-01", "Roti Tawar Gandum", "FINISHED_GOOD", "0")] {
            let ex: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM inventory_items WHERE tenant_id=$1 AND sku_code=$2 AND deleted_at IS NULL").bind(tid).bind(sku).fetch_optional(&mut *tx).await?;
            let id = if let Some((eid,)) = ex { eid } else {
                let nid = Uuid::now_v7();
                sqlx::query("INSERT INTO inventory_items (id,tenant_id,sku_code,name,item_type,category_id,base_unit_id,pack_size_base_qty,reference_unit_cost,min_stock_alert) VALUES ($1,$2,$3,$4,$5::inventory_item_type,$6,$7,1,$8,0)")
                    .bind(nid).bind(tid).bind(sku).bind(name).bind(itype).bind(cat_id).bind(unit_id).bind(dec(cost)).execute(&mut *tx).await?;
                nid
            };
            if sku == "RN-FG-01" { fg_id = id; }
        }
        let pex: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM products WHERE tenant_id=$1 AND slug='roti-tawar-gandum' AND deleted_at IS NULL").bind(tid).fetch_optional(&mut *tx).await?;
        let prod_id = if let Some((eid,)) = pex { eid } else {
            let pid = Uuid::now_v7();
            sqlx::query("INSERT INTO products (id,tenant_id,category_id,name,slug,description,is_preorder_enabled,is_ready_stock_enabled,is_published_storefront) VALUES ($1,$2,$3,'Roti Tawar Gandum','roti-tawar-gandum','Roti tawar gandum panggang segar harian.',true,true,true)")
                .bind(pid).bind(tid).bind(cat_id).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO product_variants (id,tenant_id,product_id,sku_code,name,linked_inventory_item_id,product_fulfillment_mode,po_quota_weight,selling_price,is_active) VALUES ($1,$2,$3,'RN-RTG-01','Loaf 400g',$4,'HYBRID'::product_fulfillment_mode,1,26000,true)")
                .bind(Uuid::now_v7()).bind(tid).bind(pid).bind(fg_id).execute(&mut *tx).await?;
            pid
        };
        sqlx::query("UPDATE inventory_items SET reference_unit_cost=11000, updated_at=NOW() WHERE tenant_id=$1 AND id=$2 AND reference_unit_cost=0")
            .bind(tid).bind(fg_id).execute(&mut *tx).await?;
        let rn_bhn: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM inventory_items WHERE tenant_id=$1 AND UPPER(sku_code)='RN-BHN-01' AND deleted_at IS NULL LIMIT 1").bind(tid).fetch_optional(&mut *tx).await?;
        let rn_rec: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM recipes WHERE tenant_id=$1 AND output_inventory_item_id=$2 AND is_active=TRUE AND deleted_at IS NULL LIMIT 1").bind(tid).bind(fg_id).fetch_optional(&mut *tx).await?;
        if let (Some((bhn_id,)), None) = (rn_bhn, rn_rec) {
            let rid = Uuid::now_v7();
            sqlx::query("INSERT INTO recipes (id,tenant_id,output_inventory_item_id,name,version,is_active,base_recipe_multiplier,expected_yield_qty,labor_low_pct,labor_high_pct,ops_low_pct,ops_high_pct,risk_pct,profit_low_pct,profit_high_pct) VALUES ($1,$2,$3,'Resep Roti Tawar Gandum',1,TRUE,1,2,20,30,10,20,5,30,50)")
                .bind(rid).bind(tid).bind(fg_id).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO recipe_ingredients (id,tenant_id,recipe_id,inventory_item_id,qty_per_base_recipe,scales_with_yield,is_packaging) VALUES ($1,$2,$3,$4,1,TRUE,FALSE)")
                .bind(Uuid::now_v7()).bind(tid).bind(rid).bind(bhn_id).execute(&mut *tx).await?;
        }
        let rn_grp: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM modifier_groups WHERE tenant_id=$1 AND name='Potongan & Olesan' AND deleted_at IS NULL LIMIT 1").bind(tid).fetch_optional(&mut *tx).await?;
        let grp_id = if let Some((gid,)) = rn_grp { gid } else {
            let gid = Uuid::now_v7();
            sqlx::query("INSERT INTO modifier_groups (id,tenant_id,name,selection_mode,min_select,max_select,is_required) VALUES ($1,$2,'Potongan & Olesan','SINGLE'::modifier_selection_mode,0,1,FALSE)")
                .bind(gid).bind(tid).execute(&mut *tx).await?;
            gid
        };
        let rn_mod: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM product_modifiers WHERE tenant_id=$1 AND modifier_group_id=$2 AND name='Iris Tebal' AND deleted_at IS NULL LIMIT 1").bind(tid).bind(grp_id).fetch_optional(&mut *tx).await?;
        if rn_mod.is_none() {
            sqlx::query("INSERT INTO product_modifiers (id,tenant_id,modifier_group_id,name,price_delta) VALUES ($1,$2,$3,'Iris Tebal',2000)")
                .bind(Uuid::now_v7()).bind(tid).bind(grp_id).execute(&mut *tx).await?;
        }
        sqlx::query("INSERT INTO product_modifier_group_links (id,tenant_id,product_id,modifier_group_id,sort_order) VALUES ($1,$2,$3,$4,1) ON CONFLICT (tenant_id,product_id,modifier_group_id) DO NOTHING")
            .bind(Uuid::now_v7()).bind(tid).bind(prod_id).bind(grp_id).execute(&mut *tx).await?;
        Ok(((), tx))
    }).await
}
