//! Idempotent BROCIT_SYSTEM_v2.1.xlsx SSOT parity seeder for `oven-ibu` (Enh-21):
//! 20 `MASTER_BAHAN` rows (exact unit/pack_size/unit_cost), `BHN-01` pivot cleanup
//! (`DARK_CHOCOLATE`), and all 6 `DATA_RESEP` scenarios (`BCG-REG`, `BCG-LRG`,
//! `BCG-MIK`, `BCG-EKO`, `BCV-NIS`, `BCV-PLS`).

use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::{AppError, AppResult};

use crate::f1_f2::SeedTenantContext;

fn dec(v: &str) -> Decimal {
    v.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

struct MasterBahanSpec<'a> {
    sku: &'a str,
    name: &'a str,
    item_type: &'a str,
    cat_key: &'a str,
    unit_key: &'a str,
    pack_size: &'a str,
    unit_cost: &'a str,
    min_alert: &'a str,
    use_chiller: bool,
}

struct BrocitIng<'a> {
    sku: &'a str,
    qty: &'a str,
    is_packaging: bool,
    sub_group_code: Option<&'a str>,
}

struct BrocitScenario<'a> {
    sku: &'a str,
    slug: &'a str,
    name: &'a str,
    variant_name: &'a str,
    description: &'a str,
    published: bool,
    mult: &'a str,
    yield_qty: &'a str,
    l_lo: &'a str,
    l_hi: &'a str,
    o_lo: &'a str,
    o_hi: &'a str,
    risk: &'a str,
    p_lo: &'a str,
    p_hi: &'a str,
    sell_price: &'a str,
    unit_hpp_ref: &'a str,
    ings: &'a [BrocitIng<'a>],
}

async fn ensure_sub_group(
    tx: &mut Transaction<'_, Postgres>,
    tid: Uuid,
    code: &str,
    name: &str,
    desc: &str,
) -> AppResult<Uuid> {
    sqlx::query(
        "INSERT INTO substitution_groups (id, tenant_id, code, name, description, is_active) \
         VALUES ($1,$2,$3,$4,$5,TRUE) \
         ON CONFLICT (tenant_id, UPPER(code)) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(Uuid::now_v7()).bind(tid).bind(code).bind(name).bind(desc)
    .execute(&mut **tx).await?;
    let (id,): (Uuid,) = sqlx::query_as(
        "SELECT id FROM substitution_groups WHERE tenant_id=$1 AND UPPER(code)=UPPER($2) AND deleted_at IS NULL",
    )
    .bind(tid).bind(code).fetch_one(&mut **tx).await?;
    Ok(id)
}

async fn upsert_master_bahan(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    s: &MasterBahanSpec<'_>,
) -> AppResult<Uuid> {
    let tid = tctx.oven_tenant_id;
    let unit_id = *tctx.units.get(s.unit_key).ok_or_else(|| AppError::Internal(format!("unit missing: {}", s.unit_key)))?;
    let cat_id = *tctx.categories.get(s.cat_key).ok_or_else(|| AppError::Internal(format!("category missing: {}", s.cat_key)))?;
    let loc_id = if s.use_chiller { tctx.chiller_id } else { tctx.rak_kering_id };

    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM inventory_items WHERE tenant_id=$1 AND UPPER(sku_code)=UPPER($2) AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).bind(s.sku).fetch_optional(&mut **tx).await?;
    if let Some((id,)) = existing {
        sqlx::query(
            "UPDATE inventory_items \
             SET base_unit_id=$3, pack_size_base_qty=$4, reference_unit_cost=$5, \
                 min_stock_alert=GREATEST(min_stock_alert, $6), updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(id).bind(tid).bind(unit_id).bind(dec(s.pack_size)).bind(dec(s.unit_cost)).bind(dec(s.min_alert))
        .execute(&mut **tx).await?;
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO inventory_items \
         (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, \
          pack_size_base_qty, reference_unit_cost, min_stock_alert, default_storage_location_id) \
         VALUES ($1,$2,$3,$4,$5::inventory_item_type,$6,$7,$8,$9,$10,$11)",
    )
    .bind(id).bind(tid).bind(s.sku).bind(s.name).bind(s.item_type)
    .bind(cat_id).bind(unit_id).bind(dec(s.pack_size)).bind(dec(s.unit_cost)).bind(dec(s.min_alert)).bind(loc_id)
    .execute(&mut **tx).await?;
    Ok(id)
}

async fn fix_bhn01_substitution_pivot(
    tx: &mut Transaction<'_, Postgres>,
    tid: Uuid,
    sg_dcc: Uuid,
    sg_cocoa: Uuid,
) -> AppResult<()> {
    let bhn01: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM inventory_items WHERE tenant_id=$1 AND UPPER(sku_code)='BHN-01' AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).fetch_optional(&mut **tx).await?;
    let Some((bhn01_id,)) = bhn01 else { return Ok(()); };

    sqlx::query(
        "DELETE FROM inventory_item_substitution_groups \
         WHERE tenant_id=$1 AND inventory_item_id=$2 AND substitution_group_id=$3",
    )
    .bind(tid).bind(bhn01_id).bind(sg_cocoa)
    .execute(&mut **tx).await?;

    sqlx::query(
        "INSERT INTO inventory_item_substitution_groups \
         (id, tenant_id, inventory_item_id, substitution_group_id, substitution_ratio, quality_tier, is_default, compatibility_note) \
         VALUES ($1,$2,$3,$4,1,'PREMIUM'::substitution_tier,TRUE,'DCC utama brownies/ganache (MASTER_BAHAN)') \
         ON CONFLICT (tenant_id, inventory_item_id, substitution_group_id) WHERE deleted_at IS NULL \
         DO UPDATE SET is_default=TRUE, quality_tier='PREMIUM'::substitution_tier, updated_at=NOW()",
    )
    .bind(Uuid::now_v7()).bind(tid).bind(bhn01_id).bind(sg_dcc)
    .execute(&mut **tx).await?;

    sqlx::query(
        "UPDATE inventory_items SET substitution_group_id=$3, substitution_group='DARK_CHOCOLATE', updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(bhn01_id).bind(tid).bind(sg_dcc)
    .execute(&mut **tx).await?;
    Ok(())
}

async fn ensure_brocit_scenario(
    tx: &mut Transaction<'_, Postgres>,
    tctx: &SeedTenantContext,
    sg_cocoa: Uuid,
    s: &BrocitScenario<'_>,
) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let cat_cake = *tctx.categories.get("PROD_CAKE").ok_or_else(|| AppError::Internal("PROD_CAKE missing".to_owned()))?;
    let unit_pcs = *tctx.units.get("pcs").ok_or_else(|| AppError::Internal("pcs missing".to_owned()))?;

    let fg_ex: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM inventory_items WHERE tenant_id=$1 AND UPPER(sku_code)=UPPER($2) AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).bind(s.sku).fetch_optional(&mut **tx).await?;
    let fg_id = if let Some((id,)) = fg_ex {
        sqlx::query(
            "UPDATE inventory_items SET reference_unit_cost=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
        )
        .bind(id).bind(tid).bind(dec(s.unit_hpp_ref)).execute(&mut **tx).await?;
        id
    } else {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO inventory_items \
             (id, tenant_id, sku_code, name, item_type, category_id, base_unit_id, \
              pack_size_base_qty, reference_unit_cost, min_stock_alert) \
             VALUES ($1,$2,$3,$4,'FINISHED_GOOD'::inventory_item_type,$5,$6,1,$7,2)",
        )
        .bind(id).bind(tid).bind(s.sku).bind(s.name).bind(cat_cake).bind(unit_pcs).bind(dec(s.unit_hpp_ref))
        .execute(&mut **tx).await?;
        id
    };

    let prod_ex: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM products WHERE tenant_id=$1 AND slug=$2 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).bind(s.slug).fetch_optional(&mut **tx).await?;
    let prod_id = if let Some((id,)) = prod_ex {
        sqlx::query(
            "UPDATE products SET is_published_storefront=$3, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
        )
        .bind(id).bind(tid).bind(s.published).execute(&mut **tx).await?;
        id
    } else {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO products \
             (id, tenant_id, category_id, name, slug, description, \
              is_preorder_enabled, is_ready_stock_enabled, is_published_storefront) \
             VALUES ($1,$2,$3,$4,$5,$6,TRUE,TRUE,$7)",
        )
        .bind(id).bind(tid).bind(cat_cake).bind(s.name).bind(s.slug).bind(s.description).bind(s.published)
        .execute(&mut **tx).await?;
        id
    };

    let var_ex: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM product_variants WHERE tenant_id=$1 AND UPPER(sku_code)=UPPER($2) AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).bind(s.sku).fetch_optional(&mut **tx).await?;
    if var_ex.is_none() {
        sqlx::query(
            "INSERT INTO product_variants \
             (id, tenant_id, product_id, sku_code, name, linked_inventory_item_id, \
              product_fulfillment_mode, po_quota_weight, selling_price, is_active) \
             VALUES ($1,$2,$3,$4,$5,$6,'HYBRID'::product_fulfillment_mode,1,$7,TRUE)",
        )
        .bind(Uuid::now_v7()).bind(tid).bind(prod_id).bind(s.sku).bind(s.variant_name).bind(fg_id).bind(dec(s.sell_price))
        .execute(&mut **tx).await?;
    }

    let rec_ex: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM recipes WHERE tenant_id=$1 AND output_inventory_item_id=$2 AND version=1 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(tid).bind(fg_id).fetch_optional(&mut **tx).await?;
    let rid = if let Some((id,)) = rec_ex {
        sqlx::query(
            "UPDATE recipes SET name=$3, base_recipe_multiplier=$4, expected_yield_qty=$5, \
                labor_low_pct=$6, labor_high_pct=$7, ops_low_pct=$8, ops_high_pct=$9, \
                risk_pct=$10, profit_low_pct=$11, profit_high_pct=$12, bake_loss_pct=0, \
                updated_at=NOW() \
             WHERE id=$1 AND tenant_id=$2",
        )
        .bind(id).bind(tid).bind(format!("Resep {}", s.sku))
        .bind(dec(s.mult)).bind(dec(s.yield_qty))
        .bind(dec(s.l_lo)).bind(dec(s.l_hi)).bind(dec(s.o_lo)).bind(dec(s.o_hi))
        .bind(dec(s.risk)).bind(dec(s.p_lo)).bind(dec(s.p_hi))
        .execute(&mut **tx).await?;
        id
    } else {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO recipes \
             (id, tenant_id, output_inventory_item_id, name, version, is_active, \
              base_recipe_multiplier, expected_yield_qty, labor_low_pct, labor_high_pct, \
              ops_low_pct, ops_high_pct, risk_pct, profit_low_pct, profit_high_pct, \
              estimated_prep_minutes, bake_loss_pct, change_note, created_by_user_id) \
             VALUES ($1,$2,$3,$4,1,TRUE,$5,$6,$7,$8,$9,$10,$11,$12,$13,90,0,'Seed SSOT BROCIT_SYSTEM_v2.1.xlsx',$14)",
        )
        .bind(id).bind(tid).bind(fg_id).bind(format!("Resep {}", s.sku))
        .bind(dec(s.mult)).bind(dec(s.yield_qty))
        .bind(dec(s.l_lo)).bind(dec(s.l_hi)).bind(dec(s.o_lo)).bind(dec(s.o_hi))
        .bind(dec(s.risk)).bind(dec(s.p_lo)).bind(dec(s.p_hi)).bind(tctx.owner_id)
        .execute(&mut **tx).await?;
        id
    };

    for ing in s.ings {
        let (ing_id,): (Uuid,) = sqlx::query_as(
            "SELECT id FROM inventory_items WHERE tenant_id=$1 AND UPPER(sku_code)=UPPER($2) AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tid).bind(ing.sku).fetch_one(&mut **tx).await?;
        let sg_id = ing.sub_group_code.map(|_| sg_cocoa);
        sqlx::query(
            "INSERT INTO recipe_ingredients \
             (id, tenant_id, recipe_id, inventory_item_id, qty_per_base_recipe, \
              scales_with_yield, is_packaging, substitution_group, substitution_group_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
             ON CONFLICT (tenant_id, recipe_id, inventory_item_id) DO UPDATE SET \
              qty_per_base_recipe=EXCLUDED.qty_per_base_recipe, \
              scales_with_yield=EXCLUDED.scales_with_yield, \
              is_packaging=EXCLUDED.is_packaging, \
              substitution_group=EXCLUDED.substitution_group, \
              substitution_group_id=EXCLUDED.substitution_group_id, \
              deleted_at=NULL, updated_at=NOW()",
        )
        .bind(Uuid::now_v7()).bind(tid).bind(rid).bind(ing_id)
        .bind(dec(ing.qty)).bind(!ing.is_packaging).bind(ing.is_packaging)
        .bind(ing.sub_group_code).bind(sg_id)
        .execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn run_f3_brocit(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let owner = tctx.owner_id;
    let ctx = tctx.clone();

    with_tenant_tx(pool, tid, owner, move |mut tx| async move {
        let master_items = [
            MasterBahanSpec { sku: "BHN-01", name: "DCC (Colatta)", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "250", unit_cost: "80.0000", min_alert: "500", use_chiller: false },
            MasterBahanSpec { sku: "BHN-02", name: "MINYAK GORENG", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "ml", pack_size: "2000", unit_cost: "22.5000", min_alert: "200", use_chiller: false },
            MasterBahanSpec { sku: "BHN-03", name: "BUTTER (Anchor)", item_type: "RAW_MATERIAL", cat_key: "INV_DAIRY", unit_key: "gr", pack_size: "225", unit_cost: "248.8889", min_alert: "250", use_chiller: true },
            MasterBahanSpec { sku: "BHN-04", name: "MARGARIN", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "200", unit_cost: "45.0000", min_alert: "300", use_chiller: false },
            MasterBahanSpec { sku: "BHN-05", name: "TELUR", item_type: "RAW_MATERIAL", cat_key: "INV_DAIRY", unit_key: "butir", pack_size: "16", unit_cost: "1875.0000", min_alert: "12", use_chiller: true },
            MasterBahanSpec { sku: "BHN-06", name: "GULA PASIR", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "1000", unit_cost: "20.0000", min_alert: "500", use_chiller: false },
            MasterBahanSpec { sku: "BHN-07", name: "GARAM", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "1000", unit_cost: "15.0000", min_alert: "100", use_chiller: false },
            MasterBahanSpec { sku: "BHN-08", name: "TEPUNG PRODANG", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "1000", unit_cost: "13.0000", min_alert: "1000", use_chiller: false },
            MasterBahanSpec { sku: "BHN-09", name: "ESPRESSO", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "10", unit_cost: "1100.0000", min_alert: "0", use_chiller: false },
            MasterBahanSpec { sku: "BHN-10", name: "COKELAT BUBUK (Van Houten)", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "165", unit_cost: "272.7273", min_alert: "100", use_chiller: false },
            MasterBahanSpec { sku: "BHN-11", name: "COKELAT BUBUK (Bensdorp)", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "500", unit_cost: "110.0000", min_alert: "100", use_chiller: false },
            MasterBahanSpec { sku: "BHN-12", name: "ALMOND SLICE", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "250", unit_cost: "220.0000", min_alert: "100", use_chiller: false },
            MasterBahanSpec { sku: "BHN-13", name: "KEJU CHEDDAR (250g)", item_type: "RAW_MATERIAL", cat_key: "INV_DAIRY", unit_key: "gr", pack_size: "250", unit_cost: "60.0000", min_alert: "200", use_chiller: true },
            MasterBahanSpec { sku: "BHN-14", name: "KEJU BLOK PROCHIZ (2kg)", item_type: "RAW_MATERIAL", cat_key: "INV_DAIRY", unit_key: "gr", pack_size: "2000", unit_cost: "52.5000", min_alert: "500", use_chiller: true },
            MasterBahanSpec { sku: "BHN-15", name: "KACANG TANAH", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "100", unit_cost: "70.0000", min_alert: "0", use_chiller: false },
            MasterBahanSpec { sku: "BHN-16", name: "CHOCOCHIP", item_type: "RAW_MATERIAL", cat_key: "INV_UTAMA", unit_key: "gr", pack_size: "500", unit_cost: "110.0000", min_alert: "100", use_chiller: false },
            MasterBahanSpec { sku: "KMS-01", name: "MIKA BROWNIES", item_type: "PACKAGING", cat_key: "INV_KEMASAN", unit_key: "pcs", pack_size: "100", unit_cost: "140.0000", min_alert: "50", use_chiller: false },
            MasterBahanSpec { sku: "KMS-02", name: "BOX 20X10", item_type: "PACKAGING", cat_key: "INV_KEMASAN", unit_key: "pcs", pack_size: "1", unit_cost: "2000.0000", min_alert: "20", use_chiller: false },
            MasterBahanSpec { sku: "KMS-03", name: "BOX 20X20", item_type: "PACKAGING", cat_key: "INV_KEMASAN", unit_key: "pcs", pack_size: "1", unit_cost: "4000.0000", min_alert: "20", use_chiller: false },
            MasterBahanSpec { sku: "KMS-04", name: "STIKER", item_type: "PACKAGING", cat_key: "INV_KEMASAN", unit_key: "pcs", pack_size: "100", unit_cost: "70.0000", min_alert: "50", use_chiller: false },
        ];
        for m in &master_items {
            upsert_master_bahan(&mut tx, &ctx, m).await?;
        }

        let sg_dcc = ensure_sub_group(&mut tx, tid, "DARK_CHOCOLATE", "Dark Chocolate Compound", "Alternatif merek DCC batang/compound").await?;
        let sg_cocoa = ensure_sub_group(&mut tx, tid, "COKELAT_BUBUK", "Cokelat Bubuk", "Substitusi bubuk cokelat premium vs ekonomis").await?;
        fix_bhn01_substitution_pivot(&mut tx, tid, sg_dcc, sg_cocoa).await?;

        let raw = |sku, qty| BrocitIng { sku, qty, is_packaging: false, sub_group_code: None };
        let cocoa = |sku, qty| BrocitIng { sku, qty, is_packaging: false, sub_group_code: Some("COKELAT_BUBUK") };
        let pkg = |sku, qty| BrocitIng { sku, qty, is_packaging: true, sub_group_code: None };

        let scenarios = [
            BrocitScenario {
                sku: "BCG-REG", slug: "bcg-reg", name: "Brownies Citra Reguler 20x10", variant_name: "Reguler 20x10",
                description: "Brownies cokelat panggang dengan tekstur fudgy dan aroma cokelat pekat.", published: true,
                mult: "4", yield_qty: "5", l_lo: "20", l_hi: "30", o_lo: "10", o_hi: "20", risk: "5", p_lo: "30", p_hi: "50",
                sell_price: "55000", unit_hpp_ref: "35027",
                ings: &[
                    raw("BHN-01", "150"), raw("BHN-02", "30"), raw("BHN-03", "0"), raw("BHN-04", "60"),
                    raw("BHN-05", "2"), raw("BHN-06", "100"), raw("BHN-07", "1"), raw("BHN-08", "100"),
                    raw("BHN-09", "0"), cocoa("BHN-10", "20"), raw("BHN-12", "5"), raw("BHN-13", "5"),
                    raw("BHN-15", "0"), raw("BHN-16", "5"), pkg("KMS-02", "5"), pkg("KMS-04", "5"),
                ],
            },
            BrocitScenario {
                sku: "BCG-LRG", slug: "bcg-lrg", name: "Brownies Citra Large 20x20", variant_name: "Large 20x20",
                description: "Brownies panggang ukuran loyang besar 20x20 cm cocok untuk hantaran keluarga.", published: true,
                mult: "4", yield_qty: "2.5", l_lo: "20", l_hi: "30", o_lo: "10", o_hi: "20", risk: "5", p_lo: "28", p_hi: "50",
                sell_price: "90000", unit_hpp_ref: "71814",
                ings: &[
                    raw("BHN-01", "150"), raw("BHN-02", "30"), raw("BHN-03", "0"), raw("BHN-04", "60"),
                    raw("BHN-05", "2"), raw("BHN-06", "100"), raw("BHN-07", "1"), raw("BHN-08", "100"),
                    raw("BHN-09", "0"), cocoa("BHN-10", "20"), raw("BHN-12", "5"), raw("BHN-13", "5"),
                    raw("BHN-15", "5"), raw("BHN-16", "5"), pkg("KMS-03", "3"), pkg("KMS-04", "3"),
                ],
            },
            BrocitScenario {
                sku: "BCG-MIK", slug: "bcg-mik", name: "Skenario Alt 1 (12 Mika Topping)", variant_name: "12 Mika Topping",
                description: "Skenario R&D brownies porsi mika satuan lengkap topping almond dan keju.", published: false,
                mult: "1", yield_qty: "12", l_lo: "20", l_hi: "30", o_lo: "10", o_hi: "20", risk: "5", p_lo: "30", p_hi: "50",
                sell_price: "7500", unit_hpp_ref: "4582",
                ings: &[
                    raw("BHN-01", "200"), raw("BHN-02", "60"), raw("BHN-04", "75"), raw("BHN-05", "3"),
                    raw("BHN-06", "150"), raw("BHN-07", "1"), raw("BHN-08", "150"), cocoa("BHN-10", "15"),
                    raw("BHN-12", "10"), raw("BHN-13", "10"), pkg("KMS-01", "12"), pkg("KMS-04", "12"),
                ],
            },
            BrocitScenario {
                sku: "BCG-EKO", slug: "bcg-eko", name: "Skenario Alt 2 Ekonomis (20x10)", variant_name: "Ekonomis 20x10",
                description: "Skenario R&D brownies ukuran 20x10 cm formulasi ekonomis untuk promo massal.", published: false,
                mult: "1", yield_qty: "1", l_lo: "20", l_hi: "30", o_lo: "10", o_hi: "20", risk: "5", p_lo: "30", p_hi: "50",
                sell_price: "45000", unit_hpp_ref: "31672",
                ings: &[
                    raw("BHN-01", "100"), raw("BHN-02", "30"), raw("BHN-04", "37.5"), raw("BHN-05", "2"),
                    raw("BHN-06", "90"), raw("BHN-07", "0.5"), raw("BHN-08", "75"), cocoa("BHN-10", "7.5"),
                    raw("BHN-12", "7"), raw("BHN-13", "7"), raw("BHN-15", "7"), pkg("KMS-02", "1"), pkg("KMS-04", "1"),
                ],
            },
            BrocitScenario {
                sku: "BCV-NIS", slug: "bcv-nis", name: "Brownies Citra Nisa 20x10", variant_name: "Nisa 20x10",
                description: "Varian brownies resep Nisa dengan tekstur moist dan taburan almond-chocochip.", published: true,
                mult: "1.5", yield_qty: "2", l_lo: "20", l_hi: "30", o_lo: "10", o_hi: "20", risk: "5", p_lo: "30", p_hi: "50",
                sell_price: "85000", unit_hpp_ref: "31631",
                ings: &[
                    raw("BHN-01", "150"), raw("BHN-02", "30"), raw("BHN-04", "60"), raw("BHN-05", "2"),
                    raw("BHN-06", "100"), raw("BHN-07", "1"), raw("BHN-08", "100"), cocoa("BHN-10", "15"),
                    raw("BHN-12", "5"), raw("BHN-13", "5"), raw("BHN-16", "5"), pkg("KMS-02", "2"), pkg("KMS-04", "2"),
                ],
            },
            BrocitScenario {
                sku: "BCV-PLS", slug: "bcv-pls", name: "Brownies Citra Polos (12 Mika)", variant_name: "Polos 12 Mika",
                description: "Skenario brownies polos mika tanpa topping untuk pesanan arisan dan snack box.", published: false,
                mult: "1", yield_qty: "12", l_lo: "15", l_hi: "30", o_lo: "15", o_hi: "35", risk: "5", p_lo: "90", p_hi: "100",
                sell_price: "5000", unit_hpp_ref: "3268",
                ings: &[
                    raw("BHN-01", "150"), raw("BHN-02", "30"), raw("BHN-04", "60"), raw("BHN-05", "2"),
                    raw("BHN-06", "100"), raw("BHN-07", "1"), raw("BHN-08", "100"), cocoa("BHN-10", "15"),
                    pkg("KMS-01", "12"), pkg("KMS-04", "12"),
                ],
            },
        ];
        for s in &scenarios {
            ensure_brocit_scenario(&mut tx, &ctx, sg_cocoa, s).await?;
        }
        Ok(((), tx))
    })
    .await
}
