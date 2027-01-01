//! Permission constants, metadata, defaults, and DTO types for dynamic tenant RBAC.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::middleware::rbac::{
    ROLE_ADMIN_OUTLET, ROLE_CASHIER, ROLE_FINANCE_ADMIN, ROLE_KITCHEN_WAREHOUSE, ROLE_OWNER,
};

pub const PERM_PROMO_VIEW: &str = "promotions.view";
pub const PERM_PROMO_MANAGE_OUTLET: &str = "promotions.manage_outlet";
pub const PERM_PROMO_MANAGE_GLOBAL: &str = "promotions.manage_global";
pub const PERM_CATALOG_VIEW_COSTS: &str = "catalog.view_costs";
pub const PERM_CATALOG_MANAGE: &str = "catalog.manage";
pub const PERM_INV_VIEW_COSTS: &str = "inventory.view_costs";
pub const PERM_INV_MANAGE_PURCHASES: &str = "inventory.manage_purchases";
pub const PERM_INV_MANAGE_OPNAME: &str = "inventory.manage_opname";
pub const PERM_INV_MANAGE_TRANSFER: &str = "inventory.manage_transfer";
pub const PERM_PROD_VIEW_COSTS: &str = "production.view_costs";
pub const PERM_PROD_MANAGE: &str = "production.manage";
pub const PERM_FIN_VIEW_LEDGER: &str = "finance.view_ledger";
pub const PERM_FIN_MANAGE_LEDGER: &str = "finance.manage_ledger";
pub const PERM_FIN_REVERSE_LEDGER: &str = "finance.reverse_ledger";
pub const PERM_FIN_VIEW_PAYABLES: &str = "finance.view_payables";
pub const PERM_FIN_MANAGE_PAYABLES: &str = "finance.manage_payables";
pub const PERM_FIN_VIEW_RECEIVABLES: &str = "finance.view_receivables";
pub const PERM_FIN_MANAGE_RECEIVABLES: &str = "finance.manage_receivables";
pub const PERM_FIN_VIEW_CAPEX: &str = "finance.view_capex";
pub const PERM_FIN_MANAGE_CAPEX: &str = "finance.manage_capex";
pub const PERM_FIN_DISPOSE_CAPEX: &str = "finance.dispose_capex";
pub const PERM_FIN_VIEW_GL: &str = "finance.view_gl";
pub const PERM_FIN_MANAGE_GL: &str = "finance.manage_gl";
pub const PERM_FIN_CLOSE_PERIOD: &str = "finance.close_period";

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
    PERM_PROD_VIEW_COSTS,
    PERM_PROD_MANAGE,
    PERM_FIN_VIEW_LEDGER,
    PERM_FIN_MANAGE_LEDGER,
    PERM_FIN_REVERSE_LEDGER,
    PERM_FIN_VIEW_PAYABLES,
    PERM_FIN_MANAGE_PAYABLES,
    PERM_FIN_VIEW_RECEIVABLES,
    PERM_FIN_MANAGE_RECEIVABLES,
    PERM_FIN_VIEW_CAPEX,
    PERM_FIN_MANAGE_CAPEX,
    PERM_FIN_DISPOSE_CAPEX,
    PERM_FIN_VIEW_GL,
    PERM_FIN_MANAGE_GL,
    PERM_FIN_CLOSE_PERIOD,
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
    pub can_view_production_costs: bool,
    pub can_manage_production: bool,
    pub can_view_ledger: bool,
    pub can_manage_ledger: bool,
    pub can_reverse_ledger: bool,
    pub can_view_payables: bool,
    pub can_manage_payables: bool,
    pub can_view_receivables: bool,
    pub can_manage_receivables: bool,
    pub can_view_capex: bool,
    pub can_manage_capex: bool,
    pub can_dispose_capex: bool,
    pub can_view_gl: bool,
    pub can_manage_gl: bool,
    pub can_close_period: bool,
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
        PERM_INV_VIEW_COSTS => matches!(role, ROLE_ADMIN_OUTLET | ROLE_FINANCE_ADMIN),
        PERM_INV_MANAGE_PURCHASES => matches!(role, ROLE_ADMIN_OUTLET | ROLE_KITCHEN_WAREHOUSE),
        PERM_INV_MANAGE_OPNAME => matches!(role, ROLE_ADMIN_OUTLET | ROLE_KITCHEN_WAREHOUSE),
        PERM_INV_MANAGE_TRANSFER => role == ROLE_ADMIN_OUTLET,
        PERM_PROD_VIEW_COSTS => matches!(role, ROLE_ADMIN_OUTLET | ROLE_FINANCE_ADMIN),
        PERM_PROD_MANAGE => matches!(role, ROLE_ADMIN_OUTLET | ROLE_KITCHEN_WAREHOUSE),
        PERM_FIN_VIEW_LEDGER => matches!(role, ROLE_ADMIN_OUTLET | ROLE_FINANCE_ADMIN),
        PERM_FIN_MANAGE_LEDGER => matches!(role, ROLE_ADMIN_OUTLET | ROLE_FINANCE_ADMIN),
        PERM_FIN_REVERSE_LEDGER => role == ROLE_FINANCE_ADMIN,
        PERM_FIN_VIEW_PAYABLES => matches!(role, ROLE_ADMIN_OUTLET | ROLE_FINANCE_ADMIN),
        PERM_FIN_MANAGE_PAYABLES => matches!(role, ROLE_ADMIN_OUTLET | ROLE_FINANCE_ADMIN),
        PERM_FIN_VIEW_RECEIVABLES => role == ROLE_FINANCE_ADMIN,
        PERM_FIN_MANAGE_RECEIVABLES => role == ROLE_FINANCE_ADMIN,
        PERM_FIN_VIEW_CAPEX => matches!(role, ROLE_ADMIN_OUTLET | ROLE_FINANCE_ADMIN),
        PERM_FIN_MANAGE_CAPEX => matches!(role, ROLE_ADMIN_OUTLET | ROLE_FINANCE_ADMIN),
        PERM_FIN_DISPOSE_CAPEX => role == ROLE_FINANCE_ADMIN,
        PERM_FIN_VIEW_GL => role == ROLE_FINANCE_ADMIN,
        PERM_FIN_MANAGE_GL => role == ROLE_FINANCE_ADMIN,
        PERM_FIN_CLOSE_PERIOD => role == ROLE_FINANCE_ADMIN,
        _ => false,
    }
}

pub(crate) fn permission_meta(key: &'static str) -> (&'static str, &'static str) {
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
        PERM_PROD_VIEW_COSTS => (
            "Lihat Biaya Bahan & HPP Batch Produksi",
            "Menampilkan total biaya bahan aktual, biaya modifier, HPP/unit lot hasil, dan beban waste produksi.",
        ),
        PERM_PROD_MANAGE => (
            "Kelola Batch Produksi Dapur",
            "Menjadwalkan, mengubah draf, memulai, membatalkan, dan menyelesaikan batch produksi serta melihat Shortage Board PO.",
        ),
        PERM_FIN_VIEW_LEDGER => (
            "Lihat Buku Kas Bisnis",
            "Melihat daftar, grafik, dan ringkasan arus kas BISNIS (kas PRIBADI dan Laba Rugi tetap eksklusif OWNER).",
        ),
        PERM_FIN_MANAGE_LEDGER => (
            "Catat Entri Buku Kas Manual",
            "Mencatat arus kas manual BISNIS (beban operasional, setoran modal, titipan DP). Kas PRIBADI tetap eksklusif OWNER.",
        ),
        PERM_FIN_REVERSE_LEDGER => (
            "Balik Entri Buku Kas & AP/AR (Reversal)",
            "Membuat entri pembalik append-only untuk koreksi kas manual, pembayaran AP/AR, dan hapus buku piutang (wajib alasan).",
        ),
        PERM_FIN_VIEW_PAYABLES => (
            "Lihat Utang Supplier (AP)",
            "Melihat daftar, ringkasan aging, dan histori cicilan nota pembelian TEMPO/PARTIAL sesuai cakupan cabang.",
        ),
        PERM_FIN_MANAGE_PAYABLES => (
            "Bayar & Cicil Utang Supplier (AP)",
            "Mencatat pembayaran dan cicilan hutang supplier beserta bukti transfer privat.",
        ),
        PERM_FIN_VIEW_RECEIVABLES => (
            "Lihat Piutang B2B (AR)",
            "Melihat invoice piutang pelanggan B2B, aging, dan histori pembayaran.",
        ),
        PERM_FIN_MANAGE_RECEIVABLES => (
            "Kelola & Terima Piutang B2B (AR)",
            "Membuat invoice piutang B2B, memperbarui jatuh tempo, dan mencatat pelunasan/cicilan piutang.",
        ),
        PERM_FIN_VIEW_CAPEX => (
            "Lihat Aset CapEx & ROI",
            "Melihat daftar aset peralatan, progres ROI proporsional, dan jadwal penyusutan sesuai cakupan cabang.",
        ),
        PERM_FIN_MANAGE_CAPEX => (
            "Catat & Edit Aset CapEx",
            "Mencatat investasi aset baru, memperbarui metadata/kategori, dan mengubah status perawatan aset.",
        ),
        PERM_FIN_DISPOSE_CAPEX => (
            "Pelepasan (Disposal) & Hapus CapEx",
            "Melepas aset tetap (DISPOSED), menghapus aset belum disusutkan (dengan reversal kas), serta mengelola kategori CapEx.",
        ),
        PERM_FIN_VIEW_GL => (
            "Lihat Akuntansi Double-Entry GL",
            "Melihat Neraca Saldo, Jurnal GL, CoA, aturan mapping, Cutover, dan riwayat Tutup Buku Tahunan.",
        ),
        PERM_FIN_MANAGE_GL => (
            "Kelola Jurnal, CoA & Mapping GL",
            "Membuat/memposting jurnal manual, membuat reversal (wajib alasan), mengelola akun CoA, aturan mapping, beban rutin, dan settlement gateway.",
        ),
        PERM_FIN_CLOSE_PERIOD => (
            "Tutup Periode, Cutover & Tutup Buku Tahunan",
            "Mengaktifkan Cutover GL LITE ke FULL, menutup periode fiskal bulanan, serta menjalankan Tutup Buku Tahunan ke Laba Ditahan (3300).",
        ),
        _ => (key, ""),
    }
}
