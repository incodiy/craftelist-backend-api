use chrono::{DateTime, NaiveDate, Utc};
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::cockpit_analytics_service::validate_optional_channel;
use crate::services::recipe_hpp_types::map_db_err;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DrilldownOrderRowDto {
    pub order_id: Uuid,
    pub order_no: String,
    pub outlet_name: String,
    pub channel: String,
    pub order_type: String,
    pub status: String,
    pub pickup_date: Option<NaiveDate>,
    pub is_overdue: bool,
    pub occurred_at: DateTime<Utc>,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub discount_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub total_amount: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub paid_amount: Decimal,
    pub items_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DrilldownCashRowDto {
    pub id: Uuid,
    pub outlet_name: Option<String>,
    pub allocation: String,
    pub direction: String,
    pub entry_kind: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub occurred_at: DateTime<Utc>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DrilldownPaymentRowDto {
    pub id: Uuid,
    pub order_id: Uuid,
    pub order_no: String,
    pub outlet_name: String,
    pub payment_method_name: String,
    pub payment_kind: String,
    pub verification_status: String,
    #[serde(with = "rust_decimal::serde::str")]
    #[schema(value_type = String)]
    pub amount: Decimal,
    pub paid_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CockpitDrilldownDto {
    pub mode: String,
    pub orders: Vec<DrilldownOrderRowDto>,
    pub cash_entries: Vec<DrilldownCashRowDto>,
    pub payments: Vec<DrilldownPaymentRowDto>,
}

pub struct DrilldownFilter {
    pub mode: String,
    pub outlet_id: Option<Uuid>,
    pub date_from: NaiveDate,
    pub date_to: NaiveDate,
    pub channel: Option<String>,
    pub order_type: Option<String>,
    pub payment_method_id: Option<Uuid>,
    pub order_status: Option<String>,
    pub entry_kind: Option<String>,
    pub page: i64,
    pub per_page: i64,
}

/// Paginated, explicitly projected drill-down synchronized with Cockpit cross-filters (`OWNER` only).
pub async fn fetch_cockpit_drilldown_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    today: NaiveDate,
    f: DrilldownFilter,
) -> AppResult<(CockpitDrilldownDto, i64)> {
    if f.date_to < f.date_from {
        return Err(AppError::validation(
            "date_to",
            "Tanggal akhir tidak boleh lebih awal dari tanggal awal",
        ));
    }
    if (f.date_to - f.date_from).num_days() + 1 > 366 {
        return Err(AppError::validation(
            "date_to",
            "Rentang tanggal maksimal 366 hari per permintaan",
        ));
    }
    let channel = validate_optional_channel(f.channel.as_deref())?;
    let limit = f.per_page.clamp(1, 100);
    let offset = (f.page.max(1) - 1) * limit;
    let mode = f.mode.trim().to_ascii_lowercase();

    match mode.as_str() {
        "cash_ledger" => {
            let ek = f
                .entry_kind
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_uppercase);
            let (total,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM cash_ledger_entries c \
                 JOIN tenants t ON t.id = c.tenant_id \
                 WHERE c.tenant_id=$1 \
                   AND ($4::uuid IS NULL OR c.outlet_id=$4) \
                   AND ($5::text IS NULL OR ($5='OWNER_DRAW' AND c.allocation='PRIBADI'::expense_allocation) \
                                         OR ($5='OTHER_OUT' AND c.allocation='BISNIS'::expense_allocation \
                                             AND c.direction='OUT'::cash_direction \
                                             AND c.entry_kind NOT IN ('OPERATIONAL_EXPENSE'::cash_entry_kind,'SUPPLIER_PAYMENT'::cash_entry_kind,'CAPEX_OUT'::cash_entry_kind,'PAYROLL_EXPENSE'::cash_entry_kind,'EMPLOYEE_CASH_ADVANCE'::cash_entry_kind,'REFUND_OUT'::cash_entry_kind)) \
                                         OR c.entry_kind::text=$5) \
                   AND (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
            )
            .bind(tenant_id)
            .bind(f.date_from)
            .bind(f.date_to)
            .bind(f.outlet_id)
            .bind(ek.as_deref())
            .fetch_one(&mut **tx)
            .await
            .map_err(map_db_err)?;

            type CashRow = (
                Uuid,
                Option<String>,
                String,
                String,
                String,
                Decimal,
                DateTime<Utc>,
                Option<String>,
            );
            let rows: Vec<CashRow> = sqlx::query_as(
                "SELECT c.id, outl.name, c.allocation::text, c.direction::text, c.entry_kind::text, \
                        c.amount, c.occurred_at, c.notes \
                 FROM cash_ledger_entries c \
                 JOIN tenants t ON t.id = c.tenant_id \
                 LEFT JOIN outlets outl ON outl.id = c.outlet_id AND outl.tenant_id = c.tenant_id \
                 WHERE c.tenant_id=$1 \
                   AND ($4::uuid IS NULL OR c.outlet_id=$4) \
                   AND ($5::text IS NULL OR ($5='OWNER_DRAW' AND c.allocation='PRIBADI'::expense_allocation) \
                                         OR ($5='OTHER_OUT' AND c.allocation='BISNIS'::expense_allocation \
                                             AND c.direction='OUT'::cash_direction \
                                             AND c.entry_kind NOT IN ('OPERATIONAL_EXPENSE'::cash_entry_kind,'SUPPLIER_PAYMENT'::cash_entry_kind,'CAPEX_OUT'::cash_entry_kind,'PAYROLL_EXPENSE'::cash_entry_kind,'EMPLOYEE_CASH_ADVANCE'::cash_entry_kind,'REFUND_OUT'::cash_entry_kind)) \
                                         OR c.entry_kind::text=$5) \
                   AND (c.occurred_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
                 ORDER BY c.occurred_at DESC \
                 LIMIT $6 OFFSET $7",
            )
            .bind(tenant_id)
            .bind(f.date_from)
            .bind(f.date_to)
            .bind(f.outlet_id)
            .bind(ek.as_deref())
            .bind(limit)
            .bind(offset)
            .fetch_all(&mut **tx)
            .await
            .map_err(map_db_err)?;

            Ok((
                CockpitDrilldownDto {
                    mode: "cash_ledger".to_owned(),
                    orders: Vec::new(),
                    cash_entries: rows
                        .into_iter()
                        .map(|r| DrilldownCashRowDto {
                            id: r.0,
                            outlet_name: r.1,
                            allocation: r.2,
                            direction: r.3,
                            entry_kind: r.4,
                            amount: round_scale4(r.5),
                            occurred_at: r.6,
                            notes: r.7,
                        })
                        .collect(),
                    payments: Vec::new(),
                },
                total,
            ))
        }
        "payments" => {
            let (total,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM order_payments op \
                 JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id \
                 JOIN tenants t ON t.id=op.tenant_id \
                 WHERE op.tenant_id=$1 \
                   AND ($4::uuid IS NULL OR o.outlet_id=$4) \
                   AND ($5::text IS NULL OR o.channel::text=$5) \
                   AND ($6::uuid IS NULL OR op.payment_method_id=$6) \
                   AND (op.paid_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3",
            )
            .bind(tenant_id)
            .bind(f.date_from)
            .bind(f.date_to)
            .bind(f.outlet_id)
            .bind(channel.as_deref())
            .bind(f.payment_method_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_db_err)?;

            type PayRow = (
                Uuid,
                Uuid,
                String,
                String,
                String,
                String,
                String,
                Decimal,
                DateTime<Utc>,
            );
            let rows: Vec<PayRow> = sqlx::query_as(
                "SELECT op.id, o.id, o.order_no, outl.name, pm.name, op.payment_kind::text, \
                        op.verification_status::text, op.amount, op.paid_at \
                 FROM order_payments op \
                 JOIN orders o ON o.id=op.order_id AND o.tenant_id=op.tenant_id \
                 JOIN outlets outl ON outl.id=o.outlet_id AND outl.tenant_id=o.tenant_id \
                 JOIN payment_methods pm ON pm.id=op.payment_method_id AND pm.tenant_id=op.tenant_id \
                 JOIN tenants t ON t.id=op.tenant_id \
                 WHERE op.tenant_id=$1 \
                   AND ($4::uuid IS NULL OR o.outlet_id=$4) \
                   AND ($5::text IS NULL OR o.channel::text=$5) \
                   AND ($6::uuid IS NULL OR op.payment_method_id=$6) \
                   AND (op.paid_at AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3 \
                 ORDER BY op.paid_at DESC \
                 LIMIT $7 OFFSET $8",
            )
            .bind(tenant_id)
            .bind(f.date_from)
            .bind(f.date_to)
            .bind(f.outlet_id)
            .bind(channel.as_deref())
            .bind(f.payment_method_id)
            .bind(limit)
            .bind(offset)
            .fetch_all(&mut **tx)
            .await
            .map_err(map_db_err)?;

            Ok((
                CockpitDrilldownDto {
                    mode: "payments".to_owned(),
                    orders: Vec::new(),
                    cash_entries: Vec::new(),
                    payments: rows
                        .into_iter()
                        .map(|r| DrilldownPaymentRowDto {
                            id: r.0,
                            order_id: r.1,
                            order_no: r.2,
                            outlet_name: r.3,
                            payment_method_name: r.4,
                            payment_kind: r.5,
                            verification_status: r.6,
                            amount: round_scale4(r.7),
                            paid_at: r.8,
                        })
                        .collect(),
                },
                total,
            ))
        }
        "orders" | "" => {
            let st_filter = f
                .order_status
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_uppercase);
            let ot_filter = match f
                .order_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_uppercase)
                .as_deref()
            {
                Some("PRE_ORDER") => Some("PRE_ORDER".to_owned()),
                Some("WALK_IN") => Some("WALK_IN".to_owned()),
                Some(_) => {
                    return Err(AppError::validation(
                        "order_type",
                        "Tipe pesanan tidak valid (gunakan PRE_ORDER atau WALK_IN)",
                    ));
                }
                None => None,
            };
            let is_po_active_filter = ot_filter.as_deref() == Some("PRE_ORDER")
                && matches!(
                    st_filter.as_deref(),
                    Some(
                        "PENDING_PAYMENT"
                            | "AWAITING_VERIFICATION"
                            | "CONFIRMED"
                            | "IN_PRODUCTION"
                            | "READY"
                    )
                );
            let (total,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM orders o \
                 JOIN tenants t ON t.id = o.tenant_id \
                 WHERE o.tenant_id=$1 \
                   AND ($4::uuid IS NULL OR o.outlet_id=$4) \
                   AND ($5::text IS NULL OR o.channel::text=$5) \
                   AND ($6::text IS NULL OR o.status::text=$6) \
                   AND ($7::uuid IS NULL OR EXISTS (SELECT 1 FROM order_payments op WHERE op.tenant_id=o.tenant_id AND op.order_id=o.id AND op.payment_method_id=$7)) \
                   AND ($9::text IS NULL OR o.order_type::text=$9) \
                   AND ($8::bool OR (COALESCE(o.completed_at, o.created_at) AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3)",
            )
            .bind(tenant_id)
            .bind(f.date_from)
            .bind(f.date_to)
            .bind(f.outlet_id)
            .bind(channel.as_deref())
            .bind(st_filter.as_deref())
            .bind(f.payment_method_id)
            .bind(is_po_active_filter)
            .bind(ot_filter.as_deref())
            .fetch_one(&mut **tx)
            .await
            .map_err(map_db_err)?;

            type OrdRow = (
                Uuid,
                String,
                String,
                String,
                String,
                String,
                Option<NaiveDate>,
                DateTime<Utc>,
                Decimal,
                Decimal,
                Decimal,
                i64,
            );
            let rows: Vec<OrdRow> = sqlx::query_as(
                "SELECT o.id, o.order_no, outl.name, o.channel::text, o.order_type::text, o.status::text, \
                        o.pickup_date, COALESCE(o.completed_at, o.created_at), o.discount_amount, \
                        o.total_amount, o.paid_amount, \
                        (SELECT COUNT(*) FROM order_items oi WHERE oi.tenant_id=o.tenant_id AND oi.order_id=o.id) \
                 FROM orders o \
                 JOIN outlets outl ON outl.id=o.outlet_id AND outl.tenant_id=o.tenant_id \
                 JOIN tenants t ON t.id = o.tenant_id \
                 WHERE o.tenant_id=$1 \
                   AND ($4::uuid IS NULL OR o.outlet_id=$4) \
                   AND ($5::text IS NULL OR o.channel::text=$5) \
                   AND ($6::text IS NULL OR o.status::text=$6) \
                   AND ($7::uuid IS NULL OR EXISTS (SELECT 1 FROM order_payments op WHERE op.tenant_id=o.tenant_id AND op.order_id=o.id AND op.payment_method_id=$7)) \
                   AND ($11::text IS NULL OR o.order_type::text=$11) \
                   AND ($8::bool OR (COALESCE(o.completed_at, o.created_at) AT TIME ZONE COALESCE(NULLIF(t.timezone,''),'Asia/Jakarta'))::date BETWEEN $2 AND $3) \
                 ORDER BY COALESCE(o.completed_at, o.created_at) DESC \
                 LIMIT $9 OFFSET $10",
            )
            .bind(tenant_id)
            .bind(f.date_from)
            .bind(f.date_to)
            .bind(f.outlet_id)
            .bind(channel.as_deref())
            .bind(st_filter.as_deref())
            .bind(f.payment_method_id)
            .bind(is_po_active_filter)
            .bind(limit)
            .bind(offset)
            .bind(ot_filter.as_deref())
            .fetch_all(&mut **tx)
            .await
            .map_err(map_db_err)?;

            Ok((
                CockpitDrilldownDto {
                    mode: "orders".to_owned(),
                    orders: rows
                        .into_iter()
                        .map(|r| {
                            let is_active_po = r.4 == "PRE_ORDER"
                                && matches!(
                                    r.5.as_str(),
                                    "PENDING_PAYMENT"
                                        | "AWAITING_VERIFICATION"
                                        | "CONFIRMED"
                                        | "IN_PRODUCTION"
                                        | "READY"
                                );
                            DrilldownOrderRowDto {
                                order_id: r.0,
                                order_no: r.1,
                                outlet_name: r.2,
                                channel: r.3,
                                order_type: r.4,
                                status: r.5,
                                pickup_date: r.6,
                                is_overdue: is_active_po && r.6.is_some_and(|d| d < today),
                                occurred_at: r.7,
                                discount_amount: round_scale4(r.8),
                                total_amount: round_scale4(r.9),
                                paid_amount: round_scale4(r.10),
                                items_count: r.11,
                            }
                        })
                        .collect(),
                    cash_entries: Vec::new(),
                    payments: Vec::new(),
                },
                total,
            ))
        }
        _ => Err(AppError::validation(
            "mode",
            "Mode drill-down tidak valid (gunakan orders, cash_ledger, atau payments)",
        )),
    }
}
