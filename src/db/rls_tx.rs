use std::future::Future;

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::error::AppResult;

/// 7 explicit `SET LOCAL ROLE` transaction wrappers backed by the single
/// `NOINHERIT` runtime pool (`craftelist_app_router`), matching
/// `migrations/0003_rls_policies_and_views.up.sql`.
async fn set_local_role(tx: &mut Transaction<'_, Postgres>, role: &str) -> AppResult<()> {
    let sql = match role {
        "craftelist_role_tenant" => "SET LOCAL ROLE craftelist_role_tenant",
        "craftelist_role_customer" => "SET LOCAL ROLE craftelist_role_customer",
        "craftelist_role_public" => "SET LOCAL ROLE craftelist_role_public",
        "craftelist_role_webhook" => "SET LOCAL ROLE craftelist_role_webhook",
        "craftelist_role_worker" => "SET LOCAL ROLE craftelist_role_worker",
        "craftelist_role_auth" => "SET LOCAL ROLE craftelist_role_auth",
        "craftelist_role_superadmin" => "SET LOCAL ROLE craftelist_role_superadmin",
        _ => {
            return Err(crate::error::AppError::Internal(
                "invalid db role".to_owned(),
            ))
        }
    };
    sqlx::query(sql).execute(&mut **tx).await?;
    Ok(())
}

async fn set_local_cfg(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    value: &str,
) -> AppResult<()> {
    sqlx::query("SELECT set_config($1, $2, true)")
        .bind(key)
        .bind(value)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn with_tenant_tx<T, F, Fut>(
    pool: &PgPool,
    tenant_id: Uuid,
    user_id: Uuid,
    f: F,
) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_tenant").await?;
    set_local_cfg(&mut tx, "app.current_tenant_id", &tenant_id.to_string()).await?;
    set_local_cfg(&mut tx, "app.current_user_id", &user_id.to_string()).await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

/// Read-only tenant transaction with strict `statement_timeout` (5s) isolating heavy analytics from POS.
pub async fn with_tenant_readonly_tx<T, F, Fut>(
    pool: &PgPool,
    tenant_id: Uuid,
    user_id: Uuid,
    timeout_ms: u32,
    f: F,
) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_tenant").await?;
    set_local_cfg(&mut tx, "app.current_tenant_id", &tenant_id.to_string()).await?;
    set_local_cfg(&mut tx, "app.current_user_id", &user_id.to_string()).await?;
    sqlx::query("SET LOCAL transaction_read_only = on")
        .execute(&mut *tx)
        .await?;
    set_local_cfg(&mut tx, "statement_timeout", &timeout_ms.clamp(500, 15_000).to_string()).await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_customer_tx<T, F, Fut>(
    pool: &PgPool,
    tenant_id: Uuid,
    customer_id: Uuid,
    f: F,
) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_customer").await?;
    set_local_cfg(&mut tx, "app.current_tenant_id", &tenant_id.to_string()).await?;
    set_local_cfg(&mut tx, "app.current_customer_id", &customer_id.to_string()).await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

/// Cross-tenant customer transaction scoped strictly to `app.current_user_id` (`PRD-F-14`).
pub async fn with_customer_user_tx<T, F, Fut>(pool: &PgPool, user_id: Uuid, f: F) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_customer").await?;
    set_local_cfg(&mut tx, "app.current_user_id", &user_id.to_string()).await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_public_tx<T, F, Fut>(pool: &PgPool, tenant_id: Option<Uuid>, f: F) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_public").await?;
    if let Some(tid) = tenant_id {
        set_local_cfg(&mut tx, "app.public_tenant_id", &tid.to_string()).await?;
    }
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_public_tracking_tx<T, F, Fut>(
    pool: &PgPool,
    tenant_id: Uuid,
    tracking_token_hash: &str,
    f: F,
) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_public").await?;
    set_local_cfg(&mut tx, "app.public_tenant_id", &tenant_id.to_string()).await?;
    set_local_cfg(
        &mut tx,
        "app.public_tracking_token_hash",
        tracking_token_hash,
    )
    .await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_webhook_lookup_tx<T, F, Fut>(pool: &PgPool, f: F) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_webhook").await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_webhook_token_tx<T, F, Fut>(pool: &PgPool, token_hash: &str, f: F) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_webhook").await?;
    set_local_cfg(&mut tx, "app.webhook_token_hash", token_hash).await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_platform_webhook_tx<T, F, Fut>(
    pool: &PgPool,
    invoice_id: Uuid,
    tenant_id: Uuid,
    f: F,
) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_webhook").await?;
    set_local_cfg(&mut tx, "app.webhook_invoice_id", &invoice_id.to_string()).await?;
    set_local_cfg(&mut tx, "app.webhook_tenant_id", &tenant_id.to_string()).await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_worker_tx<T, F, Fut>(pool: &PgPool, tenant_id: Option<Uuid>, f: F) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_worker").await?;
    if let Some(tid) = tenant_id {
        set_local_cfg(&mut tx, "app.current_tenant_id", &tid.to_string()).await?;
    }
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_auth_tx<T, F, Fut>(pool: &PgPool, f: F) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_auth").await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_auth_user_tx<T, F, Fut>(pool: &PgPool, user_id: Uuid, f: F) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_auth").await?;
    set_local_cfg(&mut tx, "app.current_user_id", &user_id.to_string()).await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}

pub async fn with_superadmin_tx<T, F, Fut>(pool: &PgPool, admin_id: Uuid, f: F) -> AppResult<T>
where
    F: FnOnce(Transaction<'static, Postgres>) -> Fut,
    Fut: Future<Output = AppResult<(T, Transaction<'static, Postgres>)>>,
{
    let mut tx = pool.begin().await?;
    set_local_role(&mut tx, "craftelist_role_superadmin").await?;
    set_local_cfg(&mut tx, "app.current_user_id", &admin_id.to_string()).await?;
    let (val, tx) = f(tx).await?;
    tx.commit().await?;
    Ok(val)
}
