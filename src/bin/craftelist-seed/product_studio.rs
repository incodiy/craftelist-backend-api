//! Idempotent dev seeder for Product Studio / R&D Workbench (Enh-10, `PRD-F-04`/`PRD-F-05`).
//! Strictly double-run safe (zero `23505` errors, zero overwrites of user edits).

use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use craftelist_api::db::rls_tx::with_tenant_tx;
use craftelist_api::error::AppResult;

use crate::f1_f2::SeedTenantContext;

fn dec(val: &str) -> Decimal {
    val.parse::<Decimal>().unwrap_or(Decimal::ZERO)
}

async fn ensure_sub_group(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    code: &str,
    name: &str,
    desc: &str,
) -> AppResult<Uuid> {
    sqlx::query(
        "INSERT INTO substitution_groups (id, tenant_id, code, name, description, is_active) \
         VALUES ($1, $2, $3, $4, $5, TRUE) \
         ON CONFLICT (tenant_id, UPPER(code)) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(code)
    .bind(name)
    .bind(desc)
    .execute(&mut **tx)
    .await?;
    let (id,): (Uuid,) = sqlx::query_as(
        "SELECT id FROM substitution_groups WHERE tenant_id = $1 AND UPPER(code) = UPPER($2) AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(code)
    .fetch_one(&mut **tx)
    .await?;
    Ok(id)
}

async fn ensure_item_id(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    sku: &str,
) -> AppResult<Option<Uuid>> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM inventory_items WHERE tenant_id = $1 AND sku_code = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(sku)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| r.0))
}

async fn ensure_supplier_id(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    code: &str,
) -> AppResult<Option<Uuid>> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM suppliers WHERE tenant_id = $1 AND code = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(code)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| r.0))
}

struct QuoteSpec<'a> {
    supplier_id: Uuid,
    item_id: Uuid,
    pack_size: &'a str,
    pack_price: &'a str,
    lead_days: i32,
    moq: Option<&'a str>,
    days_valid: i64,
    notes: &'a str,
}

async fn ensure_supplier_quote(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    spec: QuoteSpec<'_>,
) -> AppResult<Uuid> {
    let existing: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM supplier_item_prices \
         WHERE tenant_id = $1 AND supplier_id = $2 AND inventory_item_id = $3 AND deleted_at IS NULL \
         ORDER BY created_at ASC LIMIT 1",
    )
    .bind(tenant_id)
    .bind(spec.supplier_id)
    .bind(spec.item_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((id,)) = existing {
        return Ok(id);
    }
    let ps = dec(spec.pack_size);
    let pp = dec(spec.pack_price);
    let up = (pp / ps).round_dp(4);
    let today = Utc::now().date_naive();
    let exp = today + Duration::days(spec.days_valid);
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO supplier_item_prices \
         (id, tenant_id, supplier_id, inventory_item_id, pack_size_base_qty, pack_price, \
          unit_price_base, lead_time_days, moq_pack_qty, is_active, quoted_at, expires_at, notes) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,TRUE,$10,$11,$12)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(spec.supplier_id)
    .bind(spec.item_id)
    .bind(ps)
    .bind(pp)
    .bind(up)
    .bind(spec.lead_days)
    .bind(spec.moq.map(dec))
    .bind(today)
    .bind(exp)
    .bind(spec.notes)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

struct PlanLineSeed {
    scenario_id: Uuid,
    item_id: Uuid,
    qty: &'static str,
    is_pkg: bool,
    sg_id: Option<Uuid>,
    quote_id: Option<Uuid>,
    sort_order: i32,
}

async fn insert_plan_line_if_absent(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    ln: PlanLineSeed,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO product_plan_lines \
         (id, tenant_id, scenario_id, inventory_item_id, qty_per_base_recipe, scales_with_yield, \
          is_packaging, substitution_group_id, selected_supplier_price_id, sort_order) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) \
         ON CONFLICT (tenant_id, scenario_id, inventory_item_id) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(ln.scenario_id)
    .bind(ln.item_id)
    .bind(dec(ln.qty))
    .bind(!ln.is_pkg)
    .bind(ln.is_pkg)
    .bind(ln.sg_id)
    .bind(ln.quote_id)
    .bind(ln.sort_order)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn run_product_studio_seed(pool: &PgPool, tctx: &SeedTenantContext) -> AppResult<()> {
    let tid = tctx.oven_tenant_id;
    let owner = tctx.owner_id;
    let cat_cake = tctx.categories.get("PROD_CAKE").copied();
    let unit_pcs = tctx.units.get("pcs").copied();

    with_tenant_tx(pool, tid, owner, move |mut tx| async move {
        let sg_cocoa = ensure_sub_group(&mut tx, tid, "COKELAT_BUBUK", "Cokelat Bubuk", "Substitusi bubuk cokelat premium vs ekonomis").await?;
        let sg_fat = ensure_sub_group(&mut tx, tid, "MENTEGA_MARGARIN", "Mentega & Margarin", "Substitusi lemak butter vs margarin").await?;
        let _sg_cheese = ensure_sub_group(&mut tx, tid, "KEJU", "Keju Olahan", "Kelompok keju cheddar dan alternatif").await?;

        if let Some(egg_id) = ensure_item_id(&mut tx, tid, "BHN-05").await? {
            sqlx::query("UPDATE inventory_items SET grams_per_base_unit = 50.0000 WHERE id = $1 AND tenant_id = $2 AND grams_per_base_unit IS NULL")
                .bind(egg_id).bind(tid).execute(&mut *tx).await?;
        }
        for sku in ["BHN-03", "BHN-04"] {
            if let Some(fid) = ensure_item_id(&mut tx, tid, sku).await? {
                sqlx::query("UPDATE inventory_items SET substitution_group_id = $3, substitution_group = 'MENTEGA_MARGARIN' WHERE id = $1 AND tenant_id = $2 AND substitution_group_id IS NULL")
                    .bind(fid).bind(tid).bind(sg_fat).execute(&mut *tx).await?;
            }
        }
        if let Some(cid) = ensure_item_id(&mut tx, tid, "BHN-13").await? {
            sqlx::query("UPDATE inventory_items SET substitution_group_id = $3, substitution_group = 'KEJU' WHERE id = $1 AND tenant_id = $2 AND substitution_group_id IS NULL")
                .bind(cid).bind(tid).bind(_sg_cheese).execute(&mut *tx).await?;
        }

        let sup1 = ensure_supplier_id(&mut tx, tid, "SUP-01").await?;
        let sup2 = ensure_supplier_id(&mut tx, tid, "SUP-02").await?;
        let sup3 = ensure_supplier_id(&mut tx, tid, "SUP-03").await?;

        let mut q_butter_sup3: Option<Uuid> = None;
        let mut q_cocoa_vh_sup2: Option<Uuid> = None;
        let mut q_cocoa_ben_sup2: Option<Uuid> = None;
        let mut q_marg_sup1: Option<Uuid> = None;

        if let (Some(s1), Some(s2), Some(s3)) = (sup1, sup2, sup3) {
            if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-08").await? {
                ensure_supplier_quote(&mut tx, tid, QuoteSpec { supplier_id: s1, item_id: id, pack_size: "1000", pack_price: "12500", lead_days: 2, moq: Some("5"), days_valid: 90, notes: "Harga grosir sak kecil" }).await?;
                ensure_supplier_quote(&mut tx, tid, QuoteSpec { supplier_id: s3, item_id: id, pack_size: "1000", pack_price: "13500", lead_days: 1, moq: None, days_valid: 60, notes: "Ambil cepat toko lokal" }).await?;
            }
            if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-01").await? {
                ensure_supplier_quote(&mut tx, tid, QuoteSpec { supplier_id: s2, item_id: id, pack_size: "1000", pack_price: "76000", lead_days: 3, moq: Some("2"), days_valid: 90, notes: "Langsung distributor cokelat" }).await?;
            }
            if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-03").await? {
                q_butter_sup3 = Some(ensure_supplier_quote(&mut tx, tid, QuoteSpec { supplier_id: s3, item_id: id, pack_size: "227", pack_price: "55000", lead_days: 1, moq: None, days_valid: 45, notes: "Pack 227gr Anchor" }).await?);
            }
            if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-04").await? {
                q_marg_sup1 = Some(ensure_supplier_quote(&mut tx, tid, QuoteSpec { supplier_id: s1, item_id: id, pack_size: "1000", pack_price: "42000", lead_days: 2, moq: None, days_valid: 90, notes: "Karton bakery 1kg" }).await?);
            }
            if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-10").await? {
                q_cocoa_vh_sup2 = Some(ensure_supplier_quote(&mut tx, tid, QuoteSpec { supplier_id: s2, item_id: id, pack_size: "1000", pack_price: "255000", lead_days: 3, moq: Some("1"), days_valid: 90, notes: "Kaleng 1kg Van Houten" }).await?);
            }
            if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-11").await? {
                q_cocoa_ben_sup2 = Some(ensure_supplier_quote(&mut tx, tid, QuoteSpec { supplier_id: s2, item_id: id, pack_size: "1000", pack_price: "105000", lead_days: 2, moq: Some("2"), days_valid: 90, notes: "Bensdorp grosir" }).await?);
            }
            if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-06").await? {
                ensure_supplier_quote(&mut tx, tid, QuoteSpec { supplier_id: s1, item_id: id, pack_size: "1000", pack_price: "18500", lead_days: 2, moq: Some("10"), days_valid: 60, notes: "Gula pasir 10kg" }).await?;
            }
        }

        if let (Some(cat_id), Some(u_id)) = (cat_cake, unit_pcs) {
            let existing_plan: Option<(Uuid,)> = sqlx::query_as(
                "SELECT id FROM product_plans WHERE tenant_id = $1 AND code = 'RND-BRW-01' AND deleted_at IS NULL",
            )
            .bind(tid)
            .fetch_optional(&mut *tx)
            .await?;

            if existing_plan.is_none() {
                let plan_id = Uuid::now_v7();
                let sc_prem = Uuid::now_v7();
                let sc_eko = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO product_plans (id, tenant_id, category_id, output_unit_id, code, name, status, estimated_prep_minutes, notes, created_by_user_id) \
                     VALUES ($1,$2,$3,$4,'RND-BRW-01','Brownies Fudge R&D','DRAFT'::product_plan_status,120,'Rencana perbandingan versi Premium (Butter Anchor + Van Houten) vs Ekonomis (Margarin + Bensdorp)',$5)",
                )
                .bind(plan_id).bind(tid).bind(cat_id).bind(u_id).bind(owner)
                .execute(&mut *tx).await?;

                sqlx::query(
                    "INSERT INTO product_plan_scenarios (id, tenant_id, plan_id, name, is_default, recipe_multiplier, expected_yield_qty, bake_loss_pct, selling_price_low, selling_price_high, avg_order_qty) \
                     VALUES ($1,$2,$3,'Premium',TRUE,1,8,8.0000,48000,60000,2)",
                )
                .bind(sc_prem).bind(tid).bind(plan_id).execute(&mut *tx).await?;
                sqlx::query(
                    "INSERT INTO product_plan_scenarios (id, tenant_id, plan_id, name, is_default, recipe_multiplier, expected_yield_qty, bake_loss_pct, selling_price_low, selling_price_high, avg_order_qty) \
                     VALUES ($1,$2,$3,'Ekonomis',FALSE,1,8,8.0000,25000,32000,2)",
                )
                .bind(sc_eko).bind(tid).bind(plan_id).execute(&mut *tx).await?;

                let common = [("BHN-01", "250", false, None), ("BHN-05", "4", false, None), ("BHN-06", "200", false, None), ("BHN-08", "140", false, None), ("KMS-02", "8", true, None)];
                for (i, (sku, qty, pkg, sg)) in common.iter().enumerate() {
                    if let Some(iid) = ensure_item_id(&mut tx, tid, sku).await? {
                        insert_plan_line_if_absent(&mut tx, tid, PlanLineSeed { scenario_id: sc_prem, item_id: iid, qty, is_pkg: *pkg, sg_id: *sg, quote_id: None, sort_order: i as i32 }).await?;
                        insert_plan_line_if_absent(&mut tx, tid, PlanLineSeed { scenario_id: sc_eko, item_id: iid, qty, is_pkg: *pkg, sg_id: *sg, quote_id: None, sort_order: i as i32 }).await?;
                    }
                }
                if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-03").await? {
                    insert_plan_line_if_absent(&mut tx, tid, PlanLineSeed { scenario_id: sc_prem, item_id: id, qty: "150", is_pkg: false, sg_id: Some(sg_fat), quote_id: q_butter_sup3, sort_order: 10 }).await?;
                }
                if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-10").await? {
                    insert_plan_line_if_absent(&mut tx, tid, PlanLineSeed { scenario_id: sc_prem, item_id: id, qty: "50", is_pkg: false, sg_id: Some(sg_cocoa), quote_id: q_cocoa_vh_sup2, sort_order: 11 }).await?;
                }
                if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-04").await? {
                    insert_plan_line_if_absent(&mut tx, tid, PlanLineSeed { scenario_id: sc_eko, item_id: id, qty: "150", is_pkg: false, sg_id: Some(sg_fat), quote_id: q_marg_sup1, sort_order: 10 }).await?;
                }
                if let Some(id) = ensure_item_id(&mut tx, tid, "BHN-11").await? {
                    insert_plan_line_if_absent(&mut tx, tid, PlanLineSeed { scenario_id: sc_eko, item_id: id, qty: "50", is_pkg: false, sg_id: Some(sg_cocoa), quote_id: q_cocoa_ben_sup2, sort_order: 11 }).await?;
                }
            }
        }
        Ok(((), tx))
    })
    .await
}
