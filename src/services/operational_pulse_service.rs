use std::collections::HashMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::AppResult;
use crate::middleware::rbac::{role_in, PULSE_FINANCE_ROLES, PULSE_HR_ROLES, PULSE_OPERATIONS_ROLES};
use crate::services::alerts_service::InventoryAlertItemDto;
use crate::services::cockpit_enterprise_service::{
    fetch_finance_gl_counts_in_tx, fetch_hr_counts_in_tx, CockpitEntitlementFlags,
    PulseFinanceSummaryDto, PulseHrSummaryDto,
};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PulseShiftDto {
    pub shift_id: Uuid,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub cashier_name: String,
    pub opened_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PulseStatusCountDto {
    pub status: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PulsePickupItemDto {
    pub order_id: Uuid,
    pub order_no: String,
    pub outlet_name: String,
    pub status: String,
    pub pickup_date: NaiveDate,
    pub is_overdue: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PulseProductionItemDto {
    pub batch_id: Uuid,
    pub batch_code: String,
    pub recipe_name: String,
    pub outlet_name: String,
    pub status: String,
    pub expected_yield_qty: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PulseAlertItemDto {
    pub category: String,
    pub severity: String,
    pub title: String,
    pub message: String,
    pub entity_id: Uuid,
    pub outlet_name: Option<String>,
    pub recommended_action: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperationalPulseDto {
    pub as_of_date: NaiveDate,
    pub timezone: String,
    pub active_shifts: Vec<PulseShiftDto>,
    pub today_orders_by_status: Vec<PulseStatusCountDto>,
    pub po_pickups_upcoming: Vec<PulsePickupItemDto>,
    pub overdue_pickups_count: i64,
    pub production_queue: Vec<PulseProductionItemDto>,
    pub operational_alerts: Vec<PulseAlertItemDto>,
    pub hr_summary: Option<PulseHrSummaryDto>,
    pub finance_summary: Option<PulseFinanceSummaryDto>,
}

pub struct PulseShiftRaw {
    pub shift_id: Uuid,
    pub outlet_id: Uuid,
    pub outlet_name: String,
    pub cashier_user_id: Uuid,
    pub opened_at: DateTime<Utc>,
}

/// Non-privileged role-scoped dashboard pulse (allowlists centralized in `middleware::rbac`).
/// STRICT ZERO LEAK (`ADR-016`): excludes `PRIBADI` cash, P&L, HPP, salaries, and `MARGIN_EROSION`.
pub async fn compute_operational_pulse_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_role: &str,
    flags: CockpitEntitlementFlags,
    outlet_id: Option<Uuid>,
    raw_alerts: Vec<InventoryAlertItemDto>,
) -> AppResult<(OperationalPulseDto, Vec<PulseShiftRaw>)> {
    let (today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let (timezone,): (String,) = sqlx::query_as(
        "SELECT COALESCE(NULLIF(timezone,''),'Asia/Jakarta') FROM tenants WHERE id = $1",
    )
    .bind(tenant_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let include_ops = role_in(actor_role, PULSE_OPERATIONS_ROLES);
    let include_hr = role_in(actor_role, PULSE_HR_ROLES) && flags.hr_read;
    let include_fin = role_in(actor_role, PULSE_FINANCE_ROLES);

    let raw_shifts: Vec<PulseShiftRaw> = if include_ops {
        let shift_rows: Vec<(Uuid, Uuid, String, Uuid, DateTime<Utc>)> = sqlx::query_as(
            "SELECT cs.id, cs.outlet_id, outl.name, cs.cashier_user_id, cs.opened_at \
             FROM cashier_shifts cs \
             JOIN outlets outl ON outl.id=cs.outlet_id AND outl.tenant_id=cs.tenant_id \
             WHERE cs.tenant_id=$1 AND cs.status='OPEN'::cashier_shift_status \
               AND ($2::uuid IS NULL OR cs.outlet_id=$2) \
             ORDER BY cs.opened_at DESC LIMIT 20",
        )
        .bind(tenant_id).bind(outlet_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
        shift_rows
            .into_iter()
            .map(|(shift_id, outlet_id, outlet_name, cashier_user_id, opened_at)| PulseShiftRaw {
                shift_id, outlet_id, outlet_name, cashier_user_id, opened_at,
            })
            .collect()
    } else {
        Vec::new()
    };

    let (ord_rows, po_rows, prod_rows) = if include_ops {
        let ord_rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT o.status::text, COUNT(*) FROM orders o JOIN tenants t ON t.id = o.tenant_id \
             WHERE o.tenant_id=$1 AND ($3::uuid IS NULL OR o.outlet_id=$3) \
               AND (o.status IN ('PENDING_PAYMENT'::order_status,'AWAITING_VERIFICATION'::order_status,'CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status) \
                    OR (o.completed_at IS NOT NULL AND (o.completed_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date = $2)) \
             GROUP BY o.status ORDER BY o.status ASC",
        )
        .bind(tenant_id).bind(today).bind(outlet_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
        let po_rows: Vec<(Uuid, String, String, String, NaiveDate)> = sqlx::query_as(
            "SELECT o.id, o.order_no, outl.name, o.status::text, o.pickup_date \
             FROM orders o JOIN outlets outl ON outl.id=o.outlet_id AND outl.tenant_id=o.tenant_id \
             WHERE o.tenant_id=$1 AND o.order_type='PRE_ORDER'::order_type \
               AND o.pickup_date IS NOT NULL AND o.pickup_date <= ($2::date + 2) \
               AND o.status IN ('PENDING_PAYMENT'::order_status,'AWAITING_VERIFICATION'::order_status,'CONFIRMED'::order_status,'IN_PRODUCTION'::order_status,'READY'::order_status) \
               AND ($3::uuid IS NULL OR o.outlet_id=$3) \
             ORDER BY o.pickup_date ASC, o.created_at ASC LIMIT 20",
        )
        .bind(tenant_id).bind(today).bind(outlet_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
        let prod_rows: Vec<(Uuid, String, String, String, String, rust_decimal::Decimal)> =
            sqlx::query_as(
                "SELECT pb.id, pb.batch_code, r.name, outl.name, pb.status::text, pb.expected_yield_qty \
                 FROM production_batches pb \
                 JOIN recipes r ON r.id=pb.recipe_id AND r.tenant_id=pb.tenant_id \
                 JOIN outlets outl ON outl.id=pb.outlet_id AND outl.tenant_id=pb.tenant_id \
                 WHERE pb.tenant_id=$1 AND pb.deleted_at IS NULL \
                   AND pb.status IN ('PLANNED'::production_batch_status,'IN_PROGRESS'::production_batch_status) \
                   AND ($2::uuid IS NULL OR pb.outlet_id=$2) \
                 ORDER BY CASE WHEN pb.status='IN_PROGRESS'::production_batch_status THEN 0 ELSE 1 END, pb.created_at ASC LIMIT 15",
            )
            .bind(tenant_id).bind(outlet_id).fetch_all(&mut **tx).await.map_err(map_db_err)?;
        (ord_rows, po_rows, prod_rows)
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };

    let overdue_pickups_count = po_rows.iter().filter(|r| r.4 < today).count() as i64;
    let operational_alerts: Vec<PulseAlertItemDto> = if include_ops {
        raw_alerts
            .into_iter()
            .filter(|a| a.category != "MARGIN_EROSION")
            .map(|a| PulseAlertItemDto {
                category: a.category, severity: a.severity, title: a.title,
                message: a.message, entity_id: a.entity_id, outlet_name: a.outlet_name,
                recommended_action: a.recommended_action,
            })
            .collect()
    } else {
        Vec::new()
    };

    let hr_summary = if include_hr {
        let (active_employees_count, pending_leaves_count, open_cash_advances_count, _, latest_payroll_status, latest_payroll_period) =
            fetch_hr_counts_in_tx(tx, tenant_id, outlet_id).await?;
        Some(PulseHrSummaryDto {
            active_employees_count, pending_leaves_count, open_cash_advances_count,
            latest_payroll_status, latest_payroll_period,
        })
    } else {
        None
    };

    let finance_summary = if include_fin {
        if flags.finance_full_read {
            let (cutover, draft_journals_count, unbalanced_draft_journals_count, pending_manual_payments_count, unpaid_supplier_invoices_count) =
                fetch_finance_gl_counts_in_tx(tx, tenant_id, outlet_id).await?;
            Some(PulseFinanceSummaryDto {
                pending_manual_payments_count, unpaid_supplier_invoices_count,
                gl_cutover_status: Some(cutover), draft_journals_count, unbalanced_draft_journals_count,
            })
        } else {
            let (pending_pay,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM order_payments op JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id \
                 WHERE op.tenant_id=$1 AND op.verification_status='PENDING_MANUAL'::payment_verification_status \
                   AND ($2::uuid IS NULL OR o.outlet_id=$2)",
            ).bind(tenant_id).bind(outlet_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
            let (unpaid_po,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM purchase_orders WHERE tenant_id=$1 AND status='RECEIVED'::purchase_order_status \
                   AND payment_status IN ('TEMPO'::purchase_payment_status,'PARTIAL'::purchase_payment_status) \
                   AND ($2::uuid IS NULL OR outlet_id=$2)",
            ).bind(tenant_id).bind(outlet_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
            Some(PulseFinanceSummaryDto {
                pending_manual_payments_count: pending_pay, unpaid_supplier_invoices_count: unpaid_po,
                gl_cutover_status: None, draft_journals_count: 0, unbalanced_draft_journals_count: 0,
            })
        }
    } else {
        None
    };

    Ok((
        OperationalPulseDto {
            as_of_date: today,
            timezone,
            active_shifts: Vec::new(),
            today_orders_by_status: ord_rows.into_iter().map(|(status, count)| PulseStatusCountDto { status, count }).collect(),
            po_pickups_upcoming: po_rows.into_iter().map(|(id, no, oname, status, pd)| PulsePickupItemDto {
                order_id: id, order_no: no, outlet_name: oname, status, pickup_date: pd, is_overdue: pd < today,
            }).collect(),
            overdue_pickups_count,
            production_queue: prod_rows.into_iter().map(|(id, code, rname, oname, status, exp)| PulseProductionItemDto {
                batch_id: id, batch_code: code, recipe_name: rname, outlet_name: oname, status, expected_yield_qty: exp.normalize().to_string(),
            }).collect(),
            operational_alerts,
            hr_summary,
            finance_summary,
        },
        raw_shifts,
    ))
}

/// Attaches cashier display names resolved via `with_auth_tx` without widening tenant RLS on `users`.
pub fn attach_shift_cashier_names(
    mut dto: OperationalPulseDto,
    raw_shifts: Vec<PulseShiftRaw>,
    names: &HashMap<Uuid, String>,
) -> OperationalPulseDto {
    dto.active_shifts = raw_shifts
        .into_iter()
        .map(|s| PulseShiftDto {
            shift_id: s.shift_id,
            outlet_id: s.outlet_id,
            outlet_name: s.outlet_name,
            cashier_name: names
                .get(&s.cashier_user_id)
                .cloned()
                .unwrap_or_else(|| "Kasir".to_owned()),
            opened_at: s.opened_at,
        })
        .collect();
    dto
}
