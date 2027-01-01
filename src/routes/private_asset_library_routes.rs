//! Role-scoped Private Asset Library (`GET /api/v1/assets`, `INV-04`, `ADR-016`).
//!
//! Enables reusing previously uploaded `CASH_RECEIPT`, `PAYMENT_PROOF`, and `INVOICE_PDF`
//! assets inside modal pickers without ever exposing `PRIVACY_EXPORT`, `PAYSLIP_PDF`,
//! `ATTENDANCE_SELFIE`, `LEAVE_ATTACHMENT`, `IMPORT_FILE`, `EXPORT_FILE`, other tenants'
//! files, other outlets' files (for `ADMIN_OUTLET`), or `PRIBADI` cash receipts (non-OWNER).

use axum::extract::{Query, State};
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::middleware::rbac::{
    ROLE_ADMIN_OUTLET, ROLE_CASHIER, ROLE_FINANCE_ADMIN, ROLE_KITCHEN_WAREHOUSE, ROLE_OWNER,
};
use crate::response::{ApiEnvelope, PaginationMeta};
use crate::services::recipe_hpp_types::map_db_err;
use crate::services::tenant_rbac_service::resolve_strict_outlet_scope_in_tx;
use crate::AppState;

const PICKABLE_KINDS: &[&str] = &["CASH_RECEIPT", "PAYMENT_PROOF", "INVOICE_PDF"];
const MAX_SIGNED_URL_TTL_SECS: u64 = 300;

#[derive(Debug, Deserialize)]
pub struct ListPrivateAssetsQuery {
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub asset_kinds: Option<String>,
    pub search: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PrivateAssetLibraryItemDto {
    pub id: Uuid,
    pub asset_kind: String,
    pub label: String,
    pub category_label: String,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    pub signed_url: String,
    pub expires_in_seconds: u64,
    pub is_mine: bool,
    pub linked_entity_type: Option<String>,
    pub linked_entity_label: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct PrivateAssetRow {
    id: Uuid,
    asset_kind: String,
    object_key: String,
    storage_bucket: String,
    mime_type: Option<String>,
    size_bytes: Option<i64>,
    owner_user_id: Option<Uuid>,
    created_at: DateTime<Utc>,
    linked_entity_type: Option<String>,
    linked_entity_label: Option<String>,
}

fn kind_category_label(kind: &str) -> &'static str {
    match kind {
        "CASH_RECEIPT" => "Bukti Kas & CapEx",
        "PAYMENT_PROOF" => "Bukti Pembayaran",
        "INVOICE_PDF" => "Faktur PDF",
        _ => "Aset Privat",
    }
}

fn build_display_label(row: &PrivateAssetRow) -> String {
    if let (Some(etype), Some(elabel)) = (&row.linked_entity_type, &row.linked_entity_label) {
        let trimmed = elabel.trim();
        if !trimmed.is_empty() {
            let prefix = match etype.as_str() {
                "CAPEX" => "CapEx",
                "CASH_LEDGER" => "Kas",
                "SUPPLIER_PAYMENT" => "Bayar Supplier",
                "AR_PAYMENT" => "Bayar Piutang",
                "ORDER_PAYMENT" => "Pesanan",
                _ => "Lampiran",
            };
            let short: String = trimmed.chars().take(60).collect();
            return format!("{prefix}: {short}");
        }
    }
    let ext = row
        .object_key
        .rsplit('.')
        .next()
        .unwrap_or("file")
        .to_ascii_uppercase();
    let date_str = row.created_at.format("%d/%m/%Y");
    format!("{} · {} ({})", kind_category_label(&row.asset_kind), date_str, ext)
}

fn resolve_allowed_kinds(role: &str, requested_raw: Option<&str>) -> AppResult<Vec<String>> {
    let role_allowed: &[&str] = match role {
        ROLE_OWNER | ROLE_FINANCE_ADMIN | ROLE_ADMIN_OUTLET => {
            &["CASH_RECEIPT", "PAYMENT_PROOF", "INVOICE_PDF"]
        }
        ROLE_KITCHEN_WAREHOUSE | ROLE_CASHIER => &["PAYMENT_PROOF"],
        _ => {
            return Err(AppError::Forbidden(
                "Peran akun tidak memiliki akses ke galeri aset privat".to_owned(),
            ));
        }
    };

    let Some(raw) = requested_raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(role_allowed.iter().map(|s| (*s).to_owned()).collect());
    };

    let mut out = Vec::new();
    for part in raw.split(',') {
        let kind = part.trim().to_ascii_uppercase();
        if kind.is_empty() {
            continue;
        }
        if !PICKABLE_KINDS.contains(&kind.as_str()) {
            return Err(AppError::Forbidden(format!(
                "Jenis aset privat '{kind}' tidak diizinkan untuk ditampilkan di galeri"
            )));
        }
        if !role_allowed.contains(&kind.as_str()) {
            return Err(AppError::Forbidden(format!(
                "Peran Anda tidak memiliki akses ke galeri '{kind}'"
            )));
        }
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    if out.is_empty() {
        return Ok(role_allowed.iter().map(|s| (*s).to_owned()).collect());
    }
    Ok(out)
}

const PRIVATE_ASSET_CTE: &str = "
    WITH enriched AS (
        SELECT
            pa.id,
            pa.asset_kind::text AS asset_kind,
            pa.object_key,
            pa.storage_bucket,
            pa.mime_type,
            pa.size_bytes,
            pa.owner_user_id,
            pa.created_at,
            ca.outlet_id AS capex_outlet_id,
            cl.outlet_id AS cash_outlet_id,
            cl.allocation::text AS cash_allocation,
            po.outlet_id AS po_outlet_id,
            cr.outlet_id AS ar_outlet_id,
            ord.outlet_id AS ord_outlet_id,
            (sp.id IS NOT NULL) AS is_sup_proof,
            (rp.id IS NOT NULL) AS is_ar_proof,
            (ca.id IS NOT NULL) AS is_capex_proof,
            (cl.id IS NOT NULL) AS is_cash_proof,
            CASE
                WHEN ca.id IS NOT NULL THEN 'CAPEX'
                WHEN cl.id IS NOT NULL THEN 'CASH_LEDGER'
                WHEN sp.id IS NOT NULL THEN 'SUPPLIER_PAYMENT'
                WHEN rp.id IS NOT NULL THEN 'AR_PAYMENT'
                WHEN op.id IS NOT NULL THEN 'ORDER_PAYMENT'
                ELSE NULL
            END AS linked_entity_type,
            CASE
                WHEN ca.id IS NOT NULL THEN ca.name
                WHEN cl.id IS NOT NULL THEN COALESCE(NULLIF(cl.notes, ''), cl.entry_kind::text)
                WHEN sp.id IS NOT NULL THEN COALESCE(po.po_number, po.id::text)
                WHEN rp.id IS NOT NULL THEN COALESCE(cr.invoice_no, rp.id::text)
                WHEN op.id IS NOT NULL THEN COALESCE(ord.order_no, op.id::text)
                ELSE NULL
            END AS linked_entity_label
        FROM private_assets pa
        LEFT JOIN LATERAL (
            SELECT id, name, outlet_id FROM capex_assets
            WHERE tenant_id = pa.tenant_id AND proof_asset_id = pa.id AND deleted_at IS NULL
            ORDER BY created_at DESC LIMIT 1
        ) ca ON TRUE
        LEFT JOIN LATERAL (
            SELECT id, outlet_id, allocation, notes, entry_kind FROM cash_ledger_entries
            WHERE tenant_id = pa.tenant_id AND proof_asset_id = pa.id
            ORDER BY occurred_at DESC LIMIT 1
        ) cl ON TRUE
        LEFT JOIN LATERAL (
            SELECT id, purchase_order_id FROM supplier_payments
            WHERE tenant_id = pa.tenant_id AND proof_asset_id = pa.id
            ORDER BY created_at DESC LIMIT 1
        ) sp ON TRUE
        LEFT JOIN purchase_orders po
            ON po.id = sp.purchase_order_id AND po.tenant_id = pa.tenant_id AND po.deleted_at IS NULL
        LEFT JOIN LATERAL (
            SELECT id, receivable_id FROM receivable_payments
            WHERE tenant_id = pa.tenant_id AND proof_asset_id = pa.id
            ORDER BY created_at DESC LIMIT 1
        ) rp ON TRUE
        LEFT JOIN customer_receivables cr
            ON cr.id = rp.receivable_id AND cr.tenant_id = pa.tenant_id AND cr.deleted_at IS NULL
        LEFT JOIN LATERAL (
            SELECT id, order_id FROM order_payments
            WHERE tenant_id = pa.tenant_id AND proof_asset_id = pa.id
            ORDER BY created_at DESC LIMIT 1
        ) op ON TRUE
        LEFT JOIN orders ord
            ON ord.id = op.order_id AND ord.tenant_id = pa.tenant_id
        WHERE pa.tenant_id = $1
          AND pa.deleted_at IS NULL
          AND pa.asset_kind::text = ANY($2)
    )
";

const PRIVATE_ASSET_WHERE: &str = "
    WHERE ($3::boolean OR COALESCE(cash_allocation, '') <> 'PRIBADI')
      AND (
          NOT $4::boolean
          OR (
              NOT is_sup_proof
              AND NOT is_ar_proof
              AND NOT is_capex_proof
              AND NOT is_cash_proof
              AND owner_user_id = $5
          )
      )
      AND (
          NOT $6::boolean
          OR (
              CASE
                  WHEN is_capex_proof THEN capex_outlet_id = ANY($7)
                  WHEN is_cash_proof THEN cash_outlet_id = ANY($7)
                  WHEN is_sup_proof THEN po_outlet_id = ANY($7)
                  WHEN is_ar_proof THEN ar_outlet_id = ANY($7)
                  WHEN linked_entity_type = 'ORDER_PAYMENT' THEN ord_outlet_id = ANY($7)
                  ELSE owner_user_id = $5
              END
          )
      )
      AND (
          $8::text IS NULL
          OR LOWER(COALESCE(linked_entity_label, '')) LIKE $8
          OR LOWER(object_key) LIKE $8
          OR LOWER(COALESCE(mime_type, '')) LIKE $8
          OR LOWER(asset_kind) LIKE $8
      )
";

/// `GET /api/v1/assets` — Role-scoped paginated private asset gallery with short-lived Signed URLs.
pub async fn list_private_assets(
    State(state): State<AppState>,
    ctx: TenantContext,
    Query(q): Query<ListPrivateAssetsQuery>,
) -> AppResult<Json<ApiEnvelope<Vec<PrivateAssetLibraryItemDto>>>> {
    let allowed_kinds = resolve_allowed_kinds(ctx.role.as_str(), q.asset_kinds.as_deref())?;
    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(24).clamp(1, 100);
    let offset = (page - 1) * per_page;
    let search = q
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", s.to_ascii_lowercase()));

    let is_owner = ctx.user.is_superadmin || ctx.role == ROLE_OWNER;
    let own_unlinked_only =
        matches!(ctx.role.as_str(), ROLE_KITCHEN_WAREHOUSE | ROLE_CASHIER) && !is_owner;
    let role_for_scope = ctx.role.clone();
    let actor_uid = ctx.user.user_id;

    let (rows, total) = with_tenant_tx(
        &state.pg,
        ctx.tenant_id,
        actor_uid,
        move |mut tx| async move {
            let (enforce_outlet, allowed_outlets) = if own_unlinked_only {
                (false, Vec::new())
            } else {
                resolve_strict_outlet_scope_in_tx(
                    &mut tx,
                    ctx.tenant_id,
                    actor_uid,
                    &role_for_scope,
                    ctx.user.is_superadmin,
                    None,
                )
                .await?
            };

            let count_sql = format!("{PRIVATE_ASSET_CTE} SELECT COUNT(*) FROM enriched {PRIVATE_ASSET_WHERE}");
            let (total,): (i64,) = sqlx::query_as(&count_sql)
                .bind(ctx.tenant_id)
                .bind(&allowed_kinds)
                .bind(is_owner)
                .bind(own_unlinked_only)
                .bind(actor_uid)
                .bind(enforce_outlet)
                .bind(&allowed_outlets)
                .bind(&search)
                .fetch_one(&mut *tx)
                .await
                .map_err(map_db_err)?;

            let list_sql = format!(
                "{PRIVATE_ASSET_CTE} \
                 SELECT id, asset_kind, object_key, storage_bucket, mime_type, size_bytes, \
                        owner_user_id, created_at, linked_entity_type, linked_entity_label \
                 FROM enriched {PRIVATE_ASSET_WHERE} \
                 ORDER BY created_at DESC \
                 LIMIT $9 OFFSET $10"
            );
            let rows: Vec<PrivateAssetRow> = sqlx::query_as(&list_sql)
                .bind(ctx.tenant_id)
                .bind(&allowed_kinds)
                .bind(is_owner)
                .bind(own_unlinked_only)
                .bind(actor_uid)
                .bind(enforce_outlet)
                .bind(&allowed_outlets)
                .bind(&search)
                .bind(per_page)
                .bind(offset)
                .fetch_all(&mut *tx)
                .await
                .map_err(map_db_err)?;
            Ok(((rows, total), tx))
        },
    )
    .await?;

    let ttl = state.s3.signed_url_ttl_seconds.min(MAX_SIGNED_URL_TTL_SECS);
    let now = Utc::now();
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let signed_url = state
            .s3
            .presign_get(&row.storage_bucket, &row.object_key, ttl, now)?;
        let label = build_display_label(&row);
        let category_label = kind_category_label(&row.asset_kind).to_owned();
        items.push(PrivateAssetLibraryItemDto {
            id: row.id,
            asset_kind: row.asset_kind,
            label,
            category_label,
            mime_type: row.mime_type,
            size_bytes: row.size_bytes,
            signed_url,
            expires_in_seconds: ttl,
            is_mine: row.owner_user_id == Some(actor_uid),
            linked_entity_type: row.linked_entity_type,
            linked_entity_label: row.linked_entity_label,
            created_at: row.created_at,
        });
    }

    Ok(Json(ApiEnvelope::ok_paginated(
        items,
        PaginationMeta {
            current_page: page as u64,
            per_page: per_page as u64,
            total: total.max(0) as u64,
        },
        "Daftar galeri aset privat sesuai peran",
    )))
}
