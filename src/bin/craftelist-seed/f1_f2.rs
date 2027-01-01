use std::collections::HashMap;

use chrono::{Duration, Utc};
use rust_decimal::Decimal;
use sqlx::PgPool;
use uuid::Uuid;

use craftelist_api::db::rls_tx::{
    with_auth_tx, with_auth_user_tx, with_superadmin_tx, with_tenant_tx,
};
use craftelist_api::error::{AppError, AppResult};
use craftelist_api::security::password::hash_password;
use craftelist_api::services::auto_seed::seed_tenant_defaults;

use crate::f1_f2_helpers::{ensure_category, ensure_location, ensure_outlet, OutletSeed};

#[derive(Debug, Clone)]
pub struct SeedTenantContext {
    pub oven_tenant_id: Uuid,
    pub owner_id: Uuid,
    pub out_pusat_id: Uuid,
    pub rak_kering_id: Uuid,
    pub chiller_id: Uuid,
    pub etalase_id: Uuid,
    pub units: HashMap<String, Uuid>,
    pub categories: HashMap<String, Uuid>,
    pub suppliers: HashMap<String, Uuid>,
    pub waste_reasons: HashMap<String, Uuid>,
}

async fn upsert_user(
    pool: &PgPool,
    email: &str,
    full_name: &str,
    password_hash: &str,
) -> AppResult<Uuid> {
    let email_owned = email.to_ascii_lowercase();
    let name_owned = full_name.to_owned();
    let hash_owned = password_hash.to_owned();
    with_auth_tx(pool, move |mut tx| async move {
        let existing: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM users WHERE email = $1 AND deleted_at IS NULL")
                .bind(&email_owned)
                .fetch_optional(&mut *tx)
                .await?;
        let id = if let Some((found,)) = existing {
            sqlx::query(
                "UPDATE users SET password_hash = $2, full_name = $3, updated_at = NOW() \
                 WHERE id = $1",
            )
            .bind(found)
            .bind(&hash_owned)
            .bind(&name_owned)
            .execute(&mut *tx)
            .await?;
            found
        } else {
            let new_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO users (id, email, password_hash, full_name, platform_role) \
                 VALUES ($1, $2, $3, $4, 'USER'::platform_role)",
            )
            .bind(new_id)
            .bind(&email_owned)
            .bind(&hash_owned)
            .bind(&name_owned)
            .execute(&mut *tx)
            .await?;
            new_id
        };
        Ok((id, tx))
    })
    .await
}

struct TenantSpec<'a> {
    slug: &'a str,
    business_name: &'a str,
    owner_id: Uuid,
    tenant_status: &'a str,
    plan_code: &'a str,
    billing_mode: &'a str,
    sub_status: &'a str,
}

async fn ensure_tenant(
    pool: &PgPool,
    superadmin_id: Uuid,
    spec: TenantSpec<'_>,
) -> AppResult<Uuid> {
    let slug = spec.slug.to_owned();
    let biz_name = spec.business_name.to_owned();
    let status = spec.tenant_status.to_owned();
    let owner_id = spec.owner_id;

    let (tenant_id, created) = with_auth_user_tx(pool, owner_id, move |mut tx| async move {
        let existing: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM tenants WHERE slug = $1 AND deleted_at IS NULL")
                .bind(&slug)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some((id,)) = existing {
            return Ok(((id, false), tx));
        }
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO tenants (id, slug, business_name, owner_user_id, status) \
             VALUES ($1, $2, $3, $4, $5::tenant_status)",
        )
        .bind(id)
        .bind(&slug)
        .bind(&biz_name)
        .bind(owner_id)
        .bind(&status)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) \
             VALUES ($1, $2, $3, 'OWNER'::tenant_member_role, TRUE) \
             ON CONFLICT (tenant_id, user_id) WHERE deleted_at IS NULL DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(owner_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO privacy_consents (id, user_id, tenant_id, controller_scope, policy_version) \
             VALUES ($1, $2, $3, 'PLATFORM'::privacy_controller_scope, '1.0')",
        )
        .bind(Uuid::now_v7())
        .bind(owner_id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        Ok(((id, true), tx))
    })
    .await?;

    if created {
        with_tenant_tx(pool, tenant_id, owner_id, move |mut tx| async move {
            seed_tenant_defaults(&mut tx, tenant_id).await?;
            Ok(((), tx))
        })
        .await?;
    }

    let plan_code = spec.plan_code.to_owned();
    let billing_mode = spec.billing_mode.to_owned();
    let sub_status = spec.sub_status.to_owned();
    with_superadmin_tx(pool, superadmin_id, move |mut tx| async move {
        let existing_sub: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM tenant_subscriptions WHERE tenant_id = $1 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await?;
        if existing_sub.is_none() {
            let (plan_id,): (Uuid,) =
                sqlx::query_as("SELECT id FROM subscription_plans WHERE code = $1 LIMIT 1")
                    .bind(&plan_code)
                    .fetch_one(&mut *tx)
                    .await?;
            let now = Utc::now();
            sqlx::query(
                "INSERT INTO tenant_subscriptions \
                 (id, tenant_id, plan_id, billing_mode, billing_cycle, status, \
                  current_period_start, current_period_end, override_reason, override_by_user_id) \
                 VALUES ($1, $2, $3, $4::subscription_billing_mode, \
                         'NONE'::subscription_billing_cycle, $5::subscription_status, \
                         $6, $7, $8, $9)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_id)
            .bind(plan_id)
            .bind(&billing_mode)
            .bind(&sub_status)
            .bind(now)
            .bind(now + Duration::days(365))
            .bind(if billing_mode == "INTERNAL_COMPED" {
                Some("Craftelist dev seed enterprise tenant")
            } else {
                None
            })
            .bind(if billing_mode == "INTERNAL_COMPED" {
                Some(superadmin_id)
            } else {
                None
            })
            .execute(&mut *tx)
            .await?;
        }
        Ok(((), tx))
    })
    .await?;

    Ok(tenant_id)
}

async fn ensure_membership(
    pool: &PgPool,
    tenant_id: Uuid,
    user_id: Uuid,
    role: &str,
) -> AppResult<Uuid> {
    let role_owned = role.to_owned();
    with_auth_user_tx(pool, user_id, move |mut tx| async move {
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role, is_active) \
             VALUES ($1, $2, $3, $4::tenant_member_role, TRUE) \
             ON CONFLICT (tenant_id, user_id) WHERE deleted_at IS NULL DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(user_id)
        .bind(&role_owned)
        .execute(&mut *tx)
        .await?;
        let (mid,): (Uuid,) = sqlx::query_as(
            "SELECT id FROM tenant_memberships \
             WHERE tenant_id = $1 AND user_id = $2 AND deleted_at IS NULL",
        )
        .bind(tenant_id)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        Ok((mid, tx))
    })
    .await
}

pub async fn run_f1_f2(
    pool: &PgPool,
    superadmin_id: Uuid,
    demo_password: &str,
) -> AppResult<SeedTenantContext> {
    let pw_hash = hash_password(demo_password)?;
    let owner_id =
        upsert_user(pool, "owner@ovenibu.demo.local", "Owner Oven Ibu", &pw_hash).await?;
    let manager_id = upsert_user(
        pool,
        "manager@ovenibu.demo.local",
        "Manajer Outlet",
        &pw_hash,
    )
    .await?;
    let kasir_id = upsert_user(pool, "kasir@ovenibu.demo.local", "Kasir Utama", &pw_hash).await?;
    let dapur_id = upsert_user(pool, "dapur@ovenibu.demo.local", "Kepala Dapur", &pw_hash).await?;
    let finance_id = upsert_user(pool, "finance@ovenibu.demo.local", "Admin Keuangan", &pw_hash).await?;
    let roti_owner_id = upsert_user(
        pool,
        "owner@rotinusantara.demo.local",
        "Owner Roti Nusantara",
        &pw_hash,
    )
    .await?;

    let oven_tenant_id = ensure_tenant(
        pool,
        superadmin_id,
        TenantSpec {
            slug: "oven-ibu",
            business_name: "Oven Ibu Bakery",
            owner_id,
            tenant_status: "ACTIVE",
            plan_code: "ENTERPRISE",
            billing_mode: "INTERNAL_COMPED",
            sub_status: "ACTIVE",
        },
    )
    .await?;
    let roti_tenant_id = ensure_tenant(
        pool,
        superadmin_id,
        TenantSpec {
            slug: "roti-nusantara",
            business_name: "Roti Nusantara",
            owner_id: roti_owner_id,
            tenant_status: "TRIAL",
            plan_code: "STARTER",
            billing_mode: "TRIAL",
            sub_status: "TRIAL",
        },
    )
    .await?;

    let mgr_mid = ensure_membership(pool, oven_tenant_id, manager_id, "ADMIN_OUTLET").await?;
    let kasir_mid = ensure_membership(pool, oven_tenant_id, kasir_id, "CASHIER").await?;
    let dapur_mid = ensure_membership(pool, oven_tenant_id, dapur_id, "KITCHEN_WAREHOUSE").await?;
    let _finance_mid = ensure_membership(pool, oven_tenant_id, finance_id, "FINANCE_ADMIN").await?;

    with_tenant_tx(
        pool,
        roti_tenant_id,
        roti_owner_id,
        move |mut tx| async move {
            ensure_outlet(
                &mut tx,
                roti_tenant_id,
                OutletSeed {
                    code: "OUT-JKT-01",
                    name: "Outlet Kemang Jakarta",
                    address: "Jl. Kemang Raya No. 22, Jakarta Selatan",
                    city: "Jakarta Selatan",
                    district: "Mampang Prapatan",
                    lat: "-6.2607180",
                    lng: "106.8132920",
                    quota: 20,
                    qr_token: "qr-rotinusantara-kemang",
                },
            )
            .await?;
            Ok(((), tx))
        },
    )
    .await?;

    let staff_mids = vec![mgr_mid, kasir_mid, dapur_mid];
    with_tenant_tx(pool, oven_tenant_id, owner_id, move |mut tx| async move {
        let out_pusat_id = ensure_outlet(&mut tx, oven_tenant_id, OutletSeed {
            code: "OUT-BDG-01", name: "Outlet Pusat Bandung",
            address: "Jl. LLRE Martadinata No. 48, Bandung", city: "Bandung",
            district: "Bandung Wetan", lat: "-6.9059770", lng: "107.6131440",
            quota: 40, qr_token: "qr-ovenibu-pusat-bdg",
        }).await?;
        let out_dago_id = ensure_outlet(&mut tx, oven_tenant_id, OutletSeed {
            code: "OUT-BDG-02", name: "Outlet Cabang Dago",
            address: "Jl. Ir. H. Juanda No. 112, Bandung", city: "Bandung",
            district: "Coblong", lat: "-6.8895200", lng: "107.6137800",
            quota: 25, qr_token: "qr-ovenibu-cabang-dago",
        }).await?;

        for mid in staff_mids {
            sqlx::query(
                "INSERT INTO outlet_member_assignments (id, tenant_id, membership_id, outlet_id) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT (tenant_id, membership_id, outlet_id) DO NOTHING",
            ).bind(Uuid::now_v7()).bind(oven_tenant_id).bind(mid).bind(out_pusat_id)
            .execute(&mut *tx).await?;
        }

        let (gdg_utama_id,): (Uuid,) = sqlx::query_as(
            "SELECT id FROM warehouses WHERE tenant_id = $1 AND code = 'GDG-UTAMA' AND deleted_at IS NULL",
        ).bind(oven_tenant_id).fetch_one(&mut *tx).await?;
        sqlx::query("UPDATE warehouses SET outlet_id = $1 WHERE id = $2 AND outlet_id IS NULL")
            .bind(out_pusat_id).bind(gdg_utama_id).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO warehouses (id, tenant_id, outlet_id, code, name, is_central_kitchen) \
             VALUES ($1, $2, $3, 'GDG-DAGO', 'Gudang Cabang Dago', FALSE) \
             ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
        ).bind(Uuid::now_v7()).bind(oven_tenant_id).bind(out_dago_id)
        .execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE outlets SET production_source_warehouse_id = $1 \
             WHERE tenant_id = $2 AND production_source_warehouse_id IS NULL",
        ).bind(gdg_utama_id).bind(oven_tenant_id).execute(&mut *tx).await?;

        let rak_kering_id = ensure_location(&mut tx, oven_tenant_id, gdg_utama_id, "RAK-KERING", "Rak Bahan Kering", "AMBIENT").await?;
        let chiller_id = ensure_location(&mut tx, oven_tenant_id, gdg_utama_id, "CHILLER-01", "Chiller Mentega & Keju", "CHILLER").await?;
        let _freezer_id = ensure_location(&mut tx, oven_tenant_id, gdg_utama_id, "FREEZER-01", "Freezer Adonan", "FREEZER").await?;
        let etalase_id = ensure_location(&mut tx, oven_tenant_id, gdg_utama_id, "RAK-ETALASE", "Etalase Produk Jadi", "AMBIENT").await?;

        for (code, name, dim) in [("butir", "Butir", "COUNT"), ("sak", "Sak", "MASS"), ("pack", "Pack", "COUNT"), ("loyang", "Loyang", "COUNT")] {
            sqlx::query(
                "INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) \
                 VALUES ($1, $2, $3, $4, $5::unit_dimension, FALSE) \
                 ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
            ).bind(Uuid::now_v7()).bind(oven_tenant_id).bind(code).bind(name).bind(dim)
            .execute(&mut *tx).await?;
        }
        let unit_rows: Vec<(String, Uuid)> = sqlx::query_as("SELECT code, id FROM units WHERE tenant_id = $1 AND deleted_at IS NULL")
            .bind(oven_tenant_id).fetch_all(&mut *tx).await?;
        let units: HashMap<String, Uuid> = unit_rows.into_iter().collect();
        let gr_id = *units.get("gr").ok_or_else(|| AppError::Internal("unit gr missing".to_owned()))?;
        for (from_code, factor) in [("kg", "1000"), ("sak", "25000")] {
            if let Some(&from_id) = units.get(from_code) {
                let fac = factor.parse::<Decimal>().unwrap_or(Decimal::ONE);
                sqlx::query(
                    "INSERT INTO unit_conversions (id, tenant_id, from_unit_id, to_unit_id, factor) \
                     VALUES ($1, $2, $3, $4, $5) ON CONFLICT (tenant_id, from_unit_id, to_unit_id) DO NOTHING",
                ).bind(Uuid::now_v7()).bind(oven_tenant_id).bind(from_id).bind(gr_id).bind(fac)
                .execute(&mut *tx).await?;
            }
        }

        let mut categories = HashMap::new();
        for (key, scope, name, sort) in [
            ("INV_UTAMA", "INVENTORY", "Bahan Baku Utama", 10),
            ("INV_DAIRY", "INVENTORY", "Dairy & Dingin", 11),
            ("INV_KEMASAN", "INVENTORY", "Kemasan", 12),
            ("PROD_ROTI", "PRODUCT", "Roti & Pastry", 1),
            ("PROD_CAKE", "PRODUCT", "Cake & Kue", 2),
        ] {
            categories.insert(key.to_owned(), ensure_category(&mut tx, oven_tenant_id, scope, name, sort).await?);
        }

        let mut suppliers = HashMap::new();
        for (code, name, contact, phone, address, terms) in [
            ("SUP-01", "PT Bogasari Distributor", "Hendra Wijaya", "081220001111", "Jl. Soekarno Hatta No. 412, Bandung", 14),
            ("SUP-02", "CV Cokelat Nusantara", "Siti Rahma", "081220002222", "Jl. Asia Afrika No. 88, Bandung", 7),
            ("SUP-03", "Toko Bahan Kue Prima", "Budi Santoso", "081220003333", "Jl. Sudirman No. 210, Bandung", 0),
        ] {
            sqlx::query(
                "INSERT INTO suppliers (id, tenant_id, code, name, contact_name, phone, address, default_payment_terms_days) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
                 ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL \
                 DO UPDATE SET address = COALESCE(NULLIF(suppliers.address, ''), EXCLUDED.address)",
            ).bind(Uuid::now_v7()).bind(oven_tenant_id).bind(code).bind(name).bind(contact).bind(phone).bind(address).bind(terms)
            .execute(&mut *tx).await?;
            let (sid,): (Uuid,) = sqlx::query_as("SELECT id FROM suppliers WHERE tenant_id = $1 AND code = $2 AND deleted_at IS NULL")
                .bind(oven_tenant_id).bind(code).fetch_one(&mut *tx).await?;
            suppliers.insert(code.to_owned(), sid);
        }

        sqlx::query(
            "INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, requires_manual_verification, is_active) \
             VALUES ($1, $2, 'QRIS', 'QRIS Statis Toko', 'STATIC_QRIS'::payment_channel_type, TRUE, FALSE, TRUE) \
             ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
        ).bind(Uuid::now_v7()).bind(oven_tenant_id).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, requires_manual_verification, account_number, account_holder, is_active) \
             VALUES ($1, $2, 'TRF-BCA', 'Transfer BCA Oven Ibu', 'MANUAL_TRANSFER'::payment_channel_type, FALSE, TRUE, '7750123456', 'Oven Ibu Bakery', TRUE) \
             ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
        ).bind(Uuid::now_v7()).bind(oven_tenant_id).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, requires_manual_verification, is_active) \
             VALUES ($1, $2, 'QRIS-DYN', 'QRIS Dinamis Midtrans', 'DYNAMIC_QRIS'::payment_channel_type, FALSE, FALSE, TRUE) \
             ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
        ).bind(Uuid::now_v7()).bind(oven_tenant_id).execute(&mut *tx).await?;

        let wr_rows: Vec<(String, Uuid)> = sqlx::query_as("SELECT code, id FROM waste_reasons WHERE tenant_id = $1 AND deleted_at IS NULL")
            .bind(oven_tenant_id).fetch_all(&mut *tx).await?;
        let waste_reasons: HashMap<String, Uuid> = wr_rows.into_iter().collect();

        Ok((SeedTenantContext {
            oven_tenant_id, owner_id, out_pusat_id,
            rak_kering_id, chiller_id, etalase_id, units, categories, suppliers, waste_reasons,
        }, tx))
    }).await
}
