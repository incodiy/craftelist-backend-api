use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::middleware::rbac::{ALL_TENANT_ROLES, ROLE_ADMIN_OUTLET, ROLE_CASHIER, ROLE_OWNER};
use crate::services::recipe_hpp_types::map_db_err;

pub const PERM_PROMO_VIEW: &str = "promotions.view";
pub const PERM_PROMO_MANAGE_OUTLET: &str = "promotions.manage_outlet";
pub const PERM_PROMO_MANAGE_GLOBAL: &str = "promotions.manage_global";
pub const PERM_CATALOG_VIEW_COSTS: &str = "catalog.view_costs";
pub const PERM_CATALOG_MANAGE: &str = "catalog.manage";
pub const PERM_INV_VIEW_COSTS: &str = "inventory.view_costs";
pub const PERM_INV_MANAGE_PURCHASES: &str = "inventory.manage_purchases";
pub const PERM_INV_MANAGE_OPNAME: &str = "inventory.manage_opname";
pub const PERM_INV_MANAGE_TRANSFER: &str = "inventory.manage_transfer";

pub const MANAGED_PERMISSION_KEYS: &[&str] = &[
    PERM_PROMO_VIEW,
    PERM_PROMO_MANAGE_OUTLET,
    PERM_PROMO_MANAGE_GLOBAL,
    PERM_CATALOG_VIEW_COSTS,
    PERM_CATALOG_MANAGE,
    PERM_INV_VIEW_COSTS,
    PERM_INV_MANAGE_PURCHASES,
    PERM_INV_MANAGE_OPNAME,
    PERM_INV_MANAGE_TRANSFER,
];

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RbacPermissionMetaDto {
    pub permission_key: String,
    pub label: String,
    pub description: String,
    pub role_states: Vec<RbacRoleStateDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RbacRoleStateDto {
    pub role: String,
    pub is_allowed: bool,
    pub is_locked: bool,
    pub is_override: bool,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RbacMatrixDto {
    pub permissions: Vec<RbacPermissionMetaDto>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MyPromoPermissionsDto {
    pub role: String,
    pub can_view: bool,
    pub can_manage_outlet: bool,
    pub can_manage_global: bool,
    pub can_view_margin: bool,
    pub can_view_catalog_costs: bool,
    pub can_manage_catalog: bool,
    pub can_view_inventory_costs: bool,
    pub can_manage_purchases: bool,
    pub can_manage_opname: bool,
    pub can_post_opname: bool,
    pub can_manage_transfer: bool,
    pub assigned_outlet_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateRbacPolicyItem {
    pub permission_key: String,
    pub role: String,
    pub is_allowed: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateRbacPoliciesRequest {
    pub updates: Vec<UpdateRbacPolicyItem>,
}

pub fn default_permission_allowed(permission_key: &str, role: &str) -> bool {
    if role == ROLE_OWNER {
        return true;
    }
    match permission_key {
        PERM_PROMO_VIEW => matches!(role, ROLE_ADMIN_OUTLET | ROLE_CASHIER),
        PERM_PROMO_MANAGE_OUTLET => role == ROLE_ADMIN_OUTLET,
        PERM_PROMO_MANAGE_GLOBAL => false,
        PERM_CATALOG_VIEW_COSTS => role == ROLE_ADMIN_OUTLET,
        PERM_CATALOG_MANAGE => role == ROLE_ADMIN_OUTLET,
        PERM_INV_VIEW_COSTS => matches!(
            role,
            ROLE_ADMIN_OUTLET | crate::middleware::rbac::ROLE_FINANCE_ADMIN
        ),
        PERM_INV_MANAGE_PURCHASES => matches!(
            role,
            ROLE_ADMIN_OUTLET | crate::middleware::rbac::ROLE_KITCHEN_WAREHOUSE
        ),
        PERM_INV_MANAGE_OPNAME => matches!(
            role,
            ROLE_ADMIN_OUTLET | crate::middleware::rbac::ROLE_KITCHEN_WAREHOUSE
        ),
        PERM_INV_MANAGE_TRANSFER => role == ROLE_ADMIN_OUTLET,
        _ => false,
    }
}

fn permission_meta(key: &'static str) -> (&'static str, &'static str) {
    match key {
        PERM_PROMO_VIEW => (
            "Lihat Promo & Voucher",
            "Mengizinkan peran melihat daftar, analitik ringkas, dan kode promo aktif.",
        ),
        PERM_PROMO_MANAGE_OUTLET => (
            "Kelola Promo Cabang",
            "Membuat, mengubah, dan menghapus promo khusus cabang yang ditugaskan.",
        ),
        PERM_PROMO_MANAGE_GLOBAL => (
            "Kelola Promo Global (Semua Cabang)",
            "Membuat, mengubah, dan menghapus promo lintas seluruh cabang tenant.",
        ),
        PERM_CATALOG_VIEW_COSTS => (
            "Lihat Biaya Bahan & HPP Katalog",
            "Menampilkan harga acuan bahan, HPP simulasi varian, dan indikator margin erosi.",
        ),
        PERM_CATALOG_MANAGE => (
            "Kelola Bahan, Produk & Modifier",
            "Membuat, mengubah, dan menghapus item persediaan, produk, varian, galeri, dan modifier.",
        ),
        PERM_INV_VIEW_COSTS => (
            "Lihat Biaya Pembelian & Nilai Stok",
            "Menampilkan nominal nota pembelian, hutang supplier, biaya satuan lot, dan nilai stok Rp.",
        ),
        PERM_INV_MANAGE_PURCHASES => (
            "Catat Pembelian & Write-Off",
            "Mencatat nota pembelian bahan baru dan penghapusan stok (write-off lot FEFO).",
        ),
        PERM_INV_MANAGE_OPNAME => (
            "Buat & Kelola Draf Stock Opname",
            "Membuat, mengubah, dan membatalkan draf hitung fisik stok per gudang.",
        ),
        PERM_INV_MANAGE_TRANSFER => (
            "Buat & Kelola Transfer Antar-Outlet",
            "Membuat, mengubah, dan membatalkan draf mutasi transfer stok antar cabang.",
        ),
        _ => (key, ""),
    }
}

pub async fn has_tenant_permission_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    role: &str,
    permission_key: &str,
) -> AppResult<bool> {
    if role == ROLE_OWNER {
        return Ok(true);
    }
    let row: Option<(bool,)> = sqlx::query_as(
        "SELECT is_allowed FROM tenant_role_policies \
         WHERE tenant_id=$1 AND permission_key=$2 AND role=$3::tenant_member_role LIMIT 1",
    )
    .bind(tenant_id)
    .bind(permission_key)
    .bind(role)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(row
        .map(|(v,)| v)
        .unwrap_or_else(|| default_permission_allowed(permission_key, role)))
}

pub async fn load_assigned_outlet_ids_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
) -> AppResult<Vec<Uuid>> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT oma.outlet_id \
         FROM outlet_member_assignments oma \
         JOIN tenant_memberships tm ON tm.id = oma.membership_id AND tm.tenant_id = oma.tenant_id \
         WHERE oma.tenant_id=$1 AND tm.user_id=$2 AND tm.deleted_at IS NULL AND tm.is_active=TRUE",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

pub async fn ensure_promo_scope_access_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    role: &str,
    outlet_id: Option<Uuid>,
) -> AppResult<()> {
    if role == ROLE_OWNER {
        return Ok(());
    }
    match outlet_id {
        None => {
            if !has_tenant_permission_in_tx(tx, tenant_id, role, PERM_PROMO_MANAGE_GLOBAL).await? {
                return Err(AppError::Forbidden(
                    "Promo global (Semua Cabang) memerlukan izin 'promotions.manage_global'. OWNER dapat mengaturnya di Pengaturan Staf & RBAC."
                        .to_owned(),
                ));
            }
            Ok(())
        }
        Some(oid) => {
            let can_global =
                has_tenant_permission_in_tx(tx, tenant_id, role, PERM_PROMO_MANAGE_GLOBAL).await?;
            let can_outlet =
                has_tenant_permission_in_tx(tx, tenant_id, role, PERM_PROMO_MANAGE_OUTLET).await?;
            if !can_outlet && !can_global {
                return Err(AppError::Forbidden(
                    "Peran akun tidak memiliki izin mengelola promo cabang".to_owned(),
                ));
            }
            if !can_global {
                let assigned = load_assigned_outlet_ids_in_tx(tx, tenant_id, user_id).await?;
                if !assigned.is_empty() && !assigned.contains(&oid) {
                    return Err(AppError::Forbidden(
                        "Anda hanya dapat mengelola promo untuk cabang yang ditugaskan kepada akun ini"
                            .to_owned(),
                    ));
                }
            }
            Ok(())
        }
    }
}

pub async fn can_view_catalog_costs_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    role: &str,
    is_superadmin: bool,
) -> AppResult<bool> {
    if is_superadmin || role == ROLE_OWNER {
        return Ok(true);
    }
    has_tenant_permission_in_tx(tx, tenant_id, role, PERM_CATALOG_VIEW_COSTS).await
}

pub async fn ensure_catalog_manage_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    role: &str,
    is_superadmin: bool,
) -> AppResult<()> {
    if is_superadmin || role == ROLE_OWNER {
        return Ok(());
    }
    if !has_tenant_permission_in_tx(tx, tenant_id, role, PERM_CATALOG_MANAGE).await? {
        return Err(AppError::Forbidden(
            "Peran akun tidak memiliki izin mengelola katalog ('catalog.manage'). OWNER dapat mengaturnya di Pengaturan Staf & RBAC."
                .to_owned(),
        ));
    }
    Ok(())
}

pub async fn can_view_inventory_costs_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    role: &str,
    is_superadmin: bool,
) -> AppResult<bool> {
    if is_superadmin || role == ROLE_OWNER {
        return Ok(true);
    }
    has_tenant_permission_in_tx(tx, tenant_id, role, PERM_INV_VIEW_COSTS).await
}

pub async fn ensure_inventory_perm_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    role: &str,
    is_superadmin: bool,
    permission_key: &str,
    err_msg: &str,
) -> AppResult<()> {
    if is_superadmin || role == ROLE_OWNER {
        return Ok(());
    }
    if !has_tenant_permission_in_tx(tx, tenant_id, role, permission_key).await? {
        return Err(AppError::Forbidden(err_msg.to_owned()));
    }
    Ok(())
}

/// Ensures non-OWNER roles assigned to specific outlets cannot read or mutate other outlets.
pub async fn resolve_allowed_outlet_ids_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    role: &str,
    is_superadmin: bool,
    requested_outlet_id: Option<Uuid>,
) -> AppResult<Vec<Uuid>> {
    if is_superadmin || role == ROLE_OWNER {
        return Ok(requested_outlet_id.into_iter().collect());
    }
    let assigned = load_assigned_outlet_ids_in_tx(tx, tenant_id, user_id).await?;
    match requested_outlet_id {
        Some(oid) => {
            if !assigned.is_empty() && !assigned.contains(&oid) {
                return Err(AppError::Forbidden(
                    "Akun Anda tidak memiliki akses ke outlet yang dipilih".to_owned(),
                ));
            }
            Ok(vec![oid])
        }
        None => Ok(assigned),
    }
}

pub async fn ensure_outlet_access_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    role: &str,
    is_superadmin: bool,
    outlet_id: Uuid,
) -> AppResult<()> {
    let _ = resolve_allowed_outlet_ids_in_tx(
        tx,
        tenant_id,
        user_id,
        role,
        is_superadmin,
        Some(outlet_id),
    )
    .await?;
    Ok(())
}

pub async fn get_my_promo_permissions_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    user_id: Uuid,
    role: &str,
) -> AppResult<MyPromoPermissionsDto> {
    let can_view = has_tenant_permission_in_tx(tx, tenant_id, role, PERM_PROMO_VIEW).await?;
    let can_manage_outlet =
        has_tenant_permission_in_tx(tx, tenant_id, role, PERM_PROMO_MANAGE_OUTLET).await?;
    let can_manage_global =
        has_tenant_permission_in_tx(tx, tenant_id, role, PERM_PROMO_MANAGE_GLOBAL).await?;
    let can_view_catalog_costs =
        has_tenant_permission_in_tx(tx, tenant_id, role, PERM_CATALOG_VIEW_COSTS).await?;
    let can_manage_catalog =
        has_tenant_permission_in_tx(tx, tenant_id, role, PERM_CATALOG_MANAGE).await?;
    let can_view_inventory_costs =
        has_tenant_permission_in_tx(tx, tenant_id, role, PERM_INV_VIEW_COSTS).await?;
    let can_manage_purchases =
        has_tenant_permission_in_tx(tx, tenant_id, role, PERM_INV_MANAGE_PURCHASES).await?;
    let can_manage_opname =
        has_tenant_permission_in_tx(tx, tenant_id, role, PERM_INV_MANAGE_OPNAME).await?;
    let can_manage_transfer =
        has_tenant_permission_in_tx(tx, tenant_id, role, PERM_INV_MANAGE_TRANSFER).await?;
    let can_post_opname = role == ROLE_OWNER || role == ROLE_ADMIN_OUTLET;
    let can_view_margin = role == ROLE_OWNER || can_manage_outlet || can_manage_global;
    let assigned_outlet_ids = if role == ROLE_OWNER {
        Vec::new()
    } else {
        load_assigned_outlet_ids_in_tx(tx, tenant_id, user_id).await?
    };
    Ok(MyPromoPermissionsDto {
        role: role.to_owned(),
        can_view,
        can_manage_outlet,
        can_manage_global,
        can_view_margin,
        can_view_catalog_costs,
        can_manage_catalog,
        can_view_inventory_costs,
        can_manage_purchases,
        can_manage_opname,
        can_post_opname,
        can_manage_transfer,
        assigned_outlet_ids,
    })
}

pub async fn get_rbac_matrix_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<RbacMatrixDto> {
    let rows: Vec<(String, String, bool, DateTime<Utc>)> = sqlx::query_as(
        "SELECT permission_key, role::text, is_allowed, updated_at \
         FROM tenant_role_policies WHERE tenant_id=$1",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let mut permissions = Vec::with_capacity(MANAGED_PERMISSION_KEYS.len());
    for key in MANAGED_PERMISSION_KEYS {
        let (label, description) = permission_meta(key);
        let mut role_states = Vec::with_capacity(ALL_TENANT_ROLES.len());
        for role in ALL_TENANT_ROLES {
            let found = rows
                .iter()
                .find(|(k, r, _, _)| k == key && r == role);
            let is_locked = *role == ROLE_OWNER;
            let (is_allowed, is_override, updated_at) = if is_locked {
                (true, false, None)
            } else if let Some((_, _, allowed, ts)) = found {
                (*allowed, true, Some(*ts))
            } else {
                (default_permission_allowed(key, role), false, None)
            };
            role_states.push(RbacRoleStateDto {
                role: (*role).to_owned(),
                is_allowed,
                is_locked,
                is_override,
                updated_at,
            });
        }
        permissions.push(RbacPermissionMetaDto {
            permission_key: (*key).to_owned(),
            label: label.to_owned(),
            description: description.to_owned(),
            role_states,
        });
    }
    Ok(RbacMatrixDto { permissions })
}

pub async fn update_rbac_policies_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &UpdateRbacPoliciesRequest,
) -> AppResult<RbacMatrixDto> {
    for item in &req.updates {
        let key = item.permission_key.trim();
        let role = item.role.trim().to_ascii_uppercase();
        if !MANAGED_PERMISSION_KEYS.contains(&key) {
            return Err(AppError::validation(
                "permission_key",
                format!("Kunci izin '{key}' tidak dikenali"),
            ));
        }
        if !ALL_TENANT_ROLES.contains(&role.as_str()) {
            return Err(AppError::validation(
                "role",
                format!("Peran '{role}' tidak valid"),
            ));
        }
        if role == ROLE_OWNER && !item.is_allowed {
            return Err(AppError::Conflict(
                "Izin peran OWNER tidak dapat dicabut".to_owned(),
            ));
        }
        sqlx::query(
            "INSERT INTO tenant_role_policies \
                (id, tenant_id, permission_key, role, is_allowed, updated_by, updated_at) \
             VALUES ($1,$2,$3,$4::tenant_member_role,$5,$6,NOW()) \
             ON CONFLICT (tenant_id, permission_key, role) DO UPDATE \
                SET is_allowed=EXCLUDED.is_allowed, updated_by=EXCLUDED.updated_by, updated_at=NOW()",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(key)
        .bind(&role)
        .bind(item.is_allowed)
        .bind(actor_user_id)
        .execute(&mut **tx)
        .await
        .map_err(map_db_err)?;
    }

    sqlx::query(
        "INSERT INTO security_audit_logs \
            (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'RBAC_POLICY_UPDATE','tenant_role_policies',$2,'ALLOW'::audit_result,$4)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(actor_user_id)
    .bind(json!({ "updates_count": req.updates.len() }))
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    get_rbac_matrix_in_tx(tx, tenant_id).await
}
