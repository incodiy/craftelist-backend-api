use rust_decimal::Decimal;
use sqlx::PgPool;
use uuid::Uuid;

use craftelist_api::db::rls_tx::{with_auth_tx, with_superadmin_tx};
use craftelist_api::error::{AppError, AppResult};
use craftelist_api::security::password::hash_password;

use crate::seed_config::SeedConfig;

struct PlanSeed<'a> {
    code: &'a str,
    name: &'a str,
    max_outlets: i32,
    max_users: i32,
    max_monthly_transactions: i32,
    monthly_price: &'a str,
    annual_price: &'a str,
    white_label_enabled: bool,
}

const SAAS_PLANS: &[PlanSeed<'_>] = &[
    PlanSeed {
        code: "STARTER",
        name: "Starter Bakery",
        max_outlets: 1,
        max_users: 3,
        max_monthly_transactions: 1500,
        monthly_price: "149000",
        annual_price: "1490000",
        white_label_enabled: false,
    },
    PlanSeed {
        code: "GROWTH",
        name: "Growth Bakery",
        max_outlets: 3,
        max_users: 10,
        max_monthly_transactions: 5000,
        monthly_price: "349000",
        annual_price: "3490000",
        white_label_enabled: false,
    },
    PlanSeed {
        code: "PRO",
        name: "Pro Omnichannel",
        max_outlets: 10,
        max_users: 30,
        max_monthly_transactions: 20000,
        monthly_price: "699000",
        annual_price: "6990000",
        white_label_enabled: false,
    },
    PlanSeed {
        code: "ENTERPRISE",
        name: "Enterprise Bakery",
        max_outlets: 999,
        max_users: 200,
        max_monthly_transactions: 200000,
        monthly_price: "1499000",
        annual_price: "14990000",
        white_label_enabled: true,
    },
];

/// Runs idempotent bootstrap seeding (Platform Superadmin + 4 SaaS subscription plans).
/// Safe for development, staging, and production when env variables are supplied.
pub async fn run_bootstrap(pool: &PgPool, cfg: &SeedConfig) -> AppResult<Uuid> {
    let email = cfg.superadmin_email.clone();
    let password_hash = hash_password(&cfg.superadmin_password)?;

    let superadmin_id = with_auth_tx(pool, move |mut tx| async move {
        let existing: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM users WHERE email = $1 AND deleted_at IS NULL")
                .bind(&email)
                .fetch_optional(&mut *tx)
                .await?;
        let id = if let Some((existing_id,)) = existing {
            sqlx::query(
                "UPDATE users SET password_hash = $2, platform_role = 'SUPERADMIN'::platform_role, updated_at = NOW() \
                 WHERE id = $1",
            )
            .bind(existing_id)
            .bind(&password_hash)
            .execute(&mut *tx)
            .await?;
            existing_id
        } else {
            let new_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO users (id, email, password_hash, full_name, platform_role) \
                 VALUES ($1, $2, $3, 'Craftelist Platform Superadmin', 'SUPERADMIN'::platform_role)",
            )
            .bind(new_id)
            .bind(&email)
            .bind(&password_hash)
            .execute(&mut *tx)
            .await?;
            new_id
        };
        Ok((id, tx))
    })
    .await?;

    with_superadmin_tx(pool, superadmin_id, move |mut tx| async move {
        for plan in SAAS_PLANS {
            let monthly = plan.monthly_price.parse::<Decimal>().map_err(|e| {
                AppError::Internal(format!("Invalid monthly_price for {}: {e}", plan.code))
            })?;
            let annual = plan.annual_price.parse::<Decimal>().map_err(|e| {
                AppError::Internal(format!("Invalid annual_price for {}: {e}", plan.code))
            })?;
            sqlx::query(
                "INSERT INTO subscription_plans \
                 (id, code, name, max_outlets, max_users, max_monthly_transactions, \
                  monthly_price, annual_price, white_label_enabled, is_active) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, TRUE) \
                 ON CONFLICT (code) DO UPDATE SET \
                  name = EXCLUDED.name, \
                  max_outlets = EXCLUDED.max_outlets, \
                  max_users = EXCLUDED.max_users, \
                  max_monthly_transactions = EXCLUDED.max_monthly_transactions, \
                  monthly_price = EXCLUDED.monthly_price, \
                  annual_price = EXCLUDED.annual_price, \
                  white_label_enabled = EXCLUDED.white_label_enabled, \
                  is_active = TRUE, \
                  updated_at = NOW()",
            )
            .bind(Uuid::now_v7())
            .bind(plan.code)
            .bind(plan.name)
            .bind(plan.max_outlets)
            .bind(plan.max_users)
            .bind(plan.max_monthly_transactions)
            .bind(monthly)
            .bind(annual)
            .bind(plan.white_label_enabled)
            .execute(&mut *tx)
            .await?;
        }
        crate::entitlements::seed_default_plan_entitlements(&mut tx).await?;
        Ok(((), tx))
    })
    .await?;

    Ok(superadmin_id)
}
