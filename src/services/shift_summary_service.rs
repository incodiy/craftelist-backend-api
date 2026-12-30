use std::collections::HashMap;

use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_auth_tx;
use crate::error::{AppError, AppResult};
use crate::routes::shift_routes::CashierShiftDto;
use crate::services::recipe_hpp_types::map_db_err;
use crate::AppState;

#[derive(Debug, Serialize, ToSchema)]
pub struct ShiftSummaryDto {
    pub shift: CashierShiftDto,
    pub orders_count: i64,
    pub voided_count: i64,
    pub cash_sales: String,
    pub non_cash_sales: String,
    pub cash_refunds: String,
    pub expected_cash: String,
    pub net_cash_delta: String,
}

/// Resolves display names strictly for user IDs returned by a tenant-RLS-scoped query.
/// `craftelist_role_tenant` intentionally lacks `SELECT` on global `users`.
pub async fn resolve_user_display_names(
    st: &AppState,
    user_ids: &[Uuid],
) -> AppResult<HashMap<Uuid, String>> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids = user_ids.to_vec();
    let rows: Vec<(Uuid, String)> = with_auth_tx(&st.pg, move |mut tx| async move {
        let list: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, full_name FROM users WHERE id = ANY($1)")
                .bind(&ids)
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?;
        Ok((list, tx))
    })
    .await?;
    Ok(rows.into_iter().collect())
}

pub async fn load_shift_metrics_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    shift_id: Uuid,
    opening_cash: Decimal,
    actual_counted_cash: Option<Decimal>,
) -> AppResult<(i64, i64, Decimal, Decimal, Decimal, Decimal, Decimal)> {
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE status <> 'VOIDED'::order_status), \
                COUNT(*) FILTER (WHERE status = 'VOIDED'::order_status) \
         FROM orders WHERE tenant_id=$1 AND cashier_shift_id=$2",
    )
    .bind(tenant_id)
    .bind(shift_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let pay_sums: (Decimal, Decimal, Decimal) = sqlx::query_as(
        "SELECT \
           COALESCE(SUM(CASE WHEN o.status <> 'VOIDED'::order_status \
             AND pm.channel_type='CASH'::payment_channel_type \
             AND op.payment_kind IN ('FULL','DEPOSIT_DP','BALANCE_SETTLEMENT') \
             AND op.verification_status IN ('AUTO_VERIFIED','VERIFIED') THEN op.amount ELSE 0 END), 0), \
           COALESCE(SUM(CASE WHEN o.status <> 'VOIDED'::order_status \
             AND pm.channel_type <> 'CASH'::payment_channel_type \
             AND op.payment_kind IN ('FULL','DEPOSIT_DP','BALANCE_SETTLEMENT') \
             AND op.verification_status IN ('AUTO_VERIFIED','VERIFIED') THEN op.amount ELSE 0 END), 0), \
           COALESCE(SUM(CASE WHEN pm.channel_type='CASH'::payment_channel_type \
             AND op.payment_kind='REFUND' THEN op.amount ELSE 0 END), 0) \
         FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         WHERE op.tenant_id=$1 AND COALESCE(op.cashier_shift_id, o.cashier_shift_id)=$2",
    )
    .bind(tenant_id)
    .bind(shift_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let cash_sales = round_scale4(pay_sums.0);
    let non_cash_sales = round_scale4(pay_sums.1);
    let cash_refunds = round_scale4(pay_sums.2);
    let expected = round_scale4(opening_cash + cash_sales - cash_refunds);
    let delta = round_scale4(actual_counted_cash.unwrap_or(expected) - expected);
    Ok((
        counts.0,
        counts.1,
        cash_sales,
        non_cash_sales,
        cash_refunds,
        expected,
        delta,
    ))
}

pub fn ensure_shift_visible(
    role: &str,
    caller_user_id: Uuid,
    shift_cashier_id: Uuid,
) -> AppResult<()> {
    if role == crate::middleware::rbac::ROLE_CASHIER && shift_cashier_id != caller_user_id {
        return Err(AppError::Forbidden(
            "Kasir hanya dapat melihat ringkasan shift miliknya sendiri".to_owned(),
        ));
    }
    Ok(())
}
