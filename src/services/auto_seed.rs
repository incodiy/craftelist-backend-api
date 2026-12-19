use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;

/// Auto-seeds the 6 minimal dynamic master groups for a newly registered tenant
/// inside the caller's database transaction, matching exact column definitions
/// from `migrations/0002_initial_schema.up.sql`.
pub async fn seed_tenant_defaults(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<()> {
    // 1. Units (gr, kg, ml, pcs)
    let units = [
        ("gr", "Gram", "MASS", true),
        ("kg", "Kilogram", "MASS", false),
        ("ml", "Mililiter", "VOLUME", true),
        ("pcs", "Pieces", "COUNT", true),
    ];
    for (code, name, dimension, is_base_unit) in units {
        sqlx::query(
            "INSERT INTO units (id, tenant_id, code, name, dimension, is_base_unit) \
             VALUES ($1, $2, $3, $4, $5::unit_dimension, $6) \
             ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(code)
        .bind(name)
        .bind(dimension)
        .bind(is_base_unit)
        .execute(&mut **tx)
        .await?;
    }

    // 2. Main warehouse + Rak Utama
    let warehouse_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO warehouses (id, tenant_id, code, name, is_central_kitchen) \
         VALUES ($1, $2, 'GDG-UTAMA', 'Gudang Utama', TRUE)",
    )
    .bind(warehouse_id)
    .bind(tenant_id)
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "INSERT INTO storage_locations (id, tenant_id, warehouse_id, code, name, temperature_zone) \
         VALUES ($1, $2, $3, 'RAK-UTAMA', 'Rak Utama', 'AMBIENT')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(warehouse_id)
    .execute(&mut **tx)
    .await?;

    // 3. Three default categories (no code column in schema)
    let categories = [
        ("PRODUCT", "Roti & Pastry", 1),
        ("PRODUCT", "Cake & Kue", 2),
        ("PRODUCT", "Minuman", 3),
    ];
    for (scope, name, sort_order) in categories {
        sqlx::query(
            "INSERT INTO categories (id, tenant_id, category_scope, name, sort_order) \
             VALUES ($1, $2, $3::category_scope, $4, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(scope)
        .bind(name)
        .bind(sort_order)
        .execute(&mut **tx)
        .await?;
    }

    // 4. Three default waste reasons
    let waste_reasons = [
        ("KEDALUWARSA", "Kedaluwarsa"),
        ("GOSONG", "Gosong / Gagal Panggang"),
        ("RUSAK", "Rusak / Tumpah"),
    ];
    for (code, name) in waste_reasons {
        sqlx::query(
            "INSERT INTO waste_reasons (id, tenant_id, code, name, affects_pnl_expense, is_active) \
             VALUES ($1, $2, $3, $4, TRUE, TRUE) \
             ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(code)
        .bind(name)
        .execute(&mut **tx)
        .await?;
    }

    // 5. Expense categories: BISNIS & PRIBADI
    let expense_categories = [
        ("BISNIS", "Operasional Bisnis", "BISNIS"),
        ("PRIBADI", "Prive / Pribadi", "PRIBADI"),
    ];
    for (code, name, allocation) in expense_categories {
        sqlx::query(
            "INSERT INTO expense_categories (id, tenant_id, code, name, default_allocation) \
             VALUES ($1, $2, $3, $4, $5::expense_allocation) \
             ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(code)
        .bind(name)
        .bind(allocation)
        .execute(&mut **tx)
        .await?;
    }

    // 6. Default payment method: Tunai
    sqlx::query(
        "INSERT INTO payment_methods (id, tenant_id, code, name, channel_type, is_offline_allowed, is_active) \
         VALUES ($1, $2, 'TUNAI', 'Tunai', 'CASH'::payment_channel_type, TRUE, TRUE) \
         ON CONFLICT (tenant_id, code) WHERE deleted_at IS NULL DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .execute(&mut **tx)
    .await?;

    Ok(())
}
