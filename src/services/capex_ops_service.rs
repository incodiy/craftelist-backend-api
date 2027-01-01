//! Transactional CapEx mutations (`Enh-28`): idempotent create with `payload_hash` + `CAPEX_OUT`,
//! anti-`COALESCE`-trap updates, lifecycle FSM, disposal, append-only `CAPEX_OUT` reversal on delete,
//! actor enrichment, and private proof asset verification.

use chrono::{DateTime, NaiveTime, Utc};
use craftelist_core::{round_scale4, validate_capex_financials, validate_capex_transition, CapexStatus};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::capex_service::{assert_capex_row_scope, get_capex_detail_in_tx};
use crate::services::capex_types::{
    CapexAssetDto, CapexScope, ChangeCapexStatusRequest, CreateCapexRequest, DisposeCapexRequest,
    UpdateCapexRequest,
};
use crate::services::inventory_common::{
    advisory_xact_lock_idem, assert_private_asset_owned_kind_in_tx, clean_optional_note,
};
use crate::services::order_service::tenant_local_now_in_tx;
use crate::services::payable_ops_service::{compute_payment_payload_hash, fetch_actor_names};
use crate::services::recipe_hpp_types::map_db_err;

async fn assert_outlet_owned(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, oid: Uuid) -> AppResult<()> {
    let ok: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(oid).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    if ok.is_none() {
        return Err(AppError::NotFound("Outlet tidak ditemukan pada tenant ini".to_owned()));
    }
    Ok(())
}

async fn assert_category_owned(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, cid: Uuid) -> AppResult<()> {
    let ok: Option<(bool,)> = sqlx::query_as(
        "SELECT is_active FROM capex_categories WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(cid).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    match ok {
        Some((true,)) => Ok(()),
        Some((false,)) => Err(AppError::validation("category_id", "Kategori CapEx sedang nonaktif")),
        None => Err(AppError::NotFound("Kategori CapEx tidak ditemukan".to_owned())),
    }
}

fn clean_opt_text(raw: Option<&str>, max_len: usize) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| ammonia::clean(s).chars().take(max_len).collect())
}

async fn validate_proof_asset(tx: &mut Transaction<'_, Postgres>, tenant_id: Uuid, aid: Uuid) -> AppResult<()> {
    if assert_private_asset_owned_kind_in_tx(tx, tenant_id, aid, "CASH_RECEIPT").await.is_ok() {
        return Ok(());
    }
    assert_private_asset_owned_kind_in_tx(tx, tenant_id, aid, "PAYMENT_PROOF").await
}

pub async fn enrich_capex_actors(pool: &sqlx::PgPool, items: &mut [CapexAssetDto]) -> AppResult<()> {
    let ids: Vec<Uuid> = items.iter().filter_map(|i| i.created_by_user_id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let map = fetch_actor_names(pool, ids).await?;
    for item in items.iter_mut() {
        if let Some(uid) = item.created_by_user_id {
            item.created_by_name = map.get(&uid).cloned();
        }
    }
    Ok(())
}

pub async fn create_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    scope: &CapexScope,
    idem_key: Option<&str>,
    req: &CreateCapexRequest,
) -> AppResult<(CapexAssetDto, bool)> {
    assert_capex_row_scope(scope, req.outlet_id)?;
    let clean_name = ammonia::clean(req.name.trim());
    if clean_name.is_empty() {
        return Err(AppError::validation("name", "Nama aset CapEx wajib diisi"));
    }
    let cost = round_scale4(req.acquisition_cost);
    let salvage = round_scale4(req.salvage_value.unwrap_or(Decimal::ZERO));
    validate_capex_financials(cost, salvage, req.useful_life_months, req.target_payback_months)
        .map_err(|e| AppError::validation("capex", e.to_string()))?;

    let (local_today, _) = tenant_local_now_in_tx(tx, tenant_id).await?;
    let record_cash_out = req.record_cash_out.unwrap_or(true);
    if record_cash_out && req.purchase_date > local_today {
        return Err(AppError::validation(
            "purchase_date",
            "Tanggal pembelian tidak boleh di masa depan jika otomatis mencatat kas keluar (CAPEX_OUT)",
        ));
    }
    if let Some(oid) = req.outlet_id { assert_outlet_owned(tx, tenant_id, oid).await?; }
    if let Some(cid) = req.category_id { assert_category_owned(tx, tenant_id, cid).await?; }
    if let Some(pid) = req.proof_asset_id { validate_proof_asset(tx, tenant_id, pid).await?; }

    let asset_code = clean_opt_text(req.asset_code.as_deref(), 64).map(|s| s.to_ascii_uppercase());
    let serial_number = clean_opt_text(req.serial_number.as_deref(), 120);
    let vendor_name = clean_opt_text(req.vendor_name.as_deref(), 160);
    let clean_notes = clean_optional_note(req.notes.as_deref());
    let dep_start = req.depreciation_start_date.unwrap_or(req.purchase_date);

    let payload_hash = compute_payment_payload_hash(&[
        &clean_name,
        &cost.to_string(),
        &salvage.to_string(),
        &req.purchase_date.to_string(),
        &req.outlet_id.map(|u| u.to_string()).unwrap_or_default(),
        &req.category_id.map(|u| u.to_string()).unwrap_or_default(),
        &asset_code.clone().unwrap_or_default(),
        &record_cash_out.to_string(),
    ]);

    if let Some(key) = idem_key {
        advisory_xact_lock_idem(tx, tenant_id, "capex-create", key).await?;
        let existing: Option<(Uuid, Option<String>)> = sqlx::query_as(
            "SELECT id, payload_hash FROM capex_assets WHERE tenant_id=$1 AND idempotency_key=$2 LIMIT 1",
        )
        .bind(tenant_id).bind(key).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if let Some((eid, ehash)) = existing {
            if let Some(h) = ehash {
                if h != payload_hash {
                    return Err(AppError::Conflict(
                        "Idempotency-Key sudah dipakai dengan data aset CapEx yang berbeda".to_owned(),
                    ));
                }
            }
            let dto = get_capex_detail_in_tx(tx, tenant_id, scope, eid).await?;
            return Ok((dto, true));
        }
    }

    if let Some(ref code) = asset_code {
        let dup: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM capex_assets WHERE tenant_id=$1 AND UPPER(asset_code)=$2 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tenant_id).bind(code).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if dup.is_some() {
            return Err(AppError::Conflict(format!("Kode aset '{code}' sudah digunakan")));
        }
    }

    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO capex_assets \
            (id, tenant_id, outlet_id, category_id, asset_code, name, serial_number, vendor_name, \
             warranty_until, purchase_date, acquisition_cost, salvage_value, useful_life_months, \
             depreciation_start_date, target_payback_months, notes, proof_asset_id, \
             created_by_user_id, idempotency_key, payload_hash) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)",
    )
    .bind(id).bind(tenant_id).bind(req.outlet_id).bind(req.category_id).bind(&asset_code)
    .bind(&clean_name).bind(&serial_number).bind(&vendor_name).bind(req.warranty_until)
    .bind(req.purchase_date).bind(cost).bind(salvage).bind(req.useful_life_months)
    .bind(dep_start).bind(req.target_payback_months).bind(&clean_notes).bind(req.proof_asset_id)
    .bind(actor_user_id).bind(idem_key).bind(&payload_hash)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    if record_cash_out {
        let cash_id = Uuid::now_v7();
        let cash_idem = idem_key.map(|k| format!("capex:{k}")).unwrap_or_else(|| format!("capex:{id}"));
        let occurred = req.purchase_date.and_time(NaiveTime::from_hms_opt(9, 0, 0).unwrap_or_default()).and_utc();
        let cash_note = format!("Investasi CapEx: {clean_name}");
        let cash_hash = compute_payment_payload_hash(&["CAPEX_OUT", &id.to_string(), &cost.to_string()]);
        sqlx::query(
            "INSERT INTO cash_ledger_entries \
                (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, \
                 occurred_at, ref_table, ref_id, notes, idempotency_key, created_by_user_id, payload_hash, proof_asset_id) \
             VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'OUT'::cash_direction,\
                     'CAPEX_OUT'::cash_entry_kind,$4,$5,'capex_assets',$6,$7,$8,$9,$10,$11)",
        )
        .bind(cash_id).bind(tenant_id).bind(req.outlet_id).bind(cost).bind(occurred)
        .bind(id).bind(&cash_note).bind(&cash_idem).bind(actor_user_id).bind(&cash_hash).bind(req.proof_asset_id)
        .execute(&mut **tx).await.map_err(map_db_err)?;
        sqlx::query("UPDATE capex_assets SET cash_ledger_entry_id=$3 WHERE id=$1 AND tenant_id=$2")
            .bind(id).bind(tenant_id).bind(cash_id).execute(&mut **tx).await.map_err(map_db_err)?;
    }

    let dto = get_capex_detail_in_tx(tx, tenant_id, scope, id).await?;
    Ok((dto, false))
}

#[derive(sqlx::FromRow)]
struct LockCapexRow {
    outlet_id: Option<Uuid>,
    category_id: Option<Uuid>,
    asset_code: Option<String>,
    name: String,
    serial_number: Option<String>,
    vendor_name: Option<String>,
    warranty_until: Option<chrono::NaiveDate>,
    purchase_date: chrono::NaiveDate,
    acquisition_cost: Decimal,
    salvage_value: Decimal,
    useful_life_months: Option<i32>,
    depreciation_start_date: Option<chrono::NaiveDate>,
    target_payback_months: Option<i32>,
    status: String,
    notes: Option<String>,
    proof_asset_id: Option<Uuid>,
    cash_ledger_entry_id: Option<Uuid>,
}

pub async fn update_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scope: &CapexScope,
    capex_id: Uuid,
    req: &UpdateCapexRequest,
) -> AppResult<CapexAssetDto> {
    let cur: LockCapexRow = sqlx::query_as(
        "SELECT outlet_id, category_id, asset_code, name, serial_number, vendor_name, warranty_until, \
                purchase_date, acquisition_cost, salvage_value, useful_life_months, depreciation_start_date, \
                target_payback_months, status::text AS status, notes, proof_asset_id, cash_ledger_entry_id \
         FROM capex_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(capex_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?
    .ok_or_else(|| AppError::NotFound("Aset CapEx tidak ditemukan".to_owned()))?;

    assert_capex_row_scope(scope, cur.outlet_id)?;
    if cur.status == "DISPOSED" {
        return Err(AppError::Conflict("Aset yang sudah dilepas (DISPOSED) bersifat arsip dan tidak dapat diubah".to_owned()));
    }
    let next_outlet = if req.clear_outlet.unwrap_or(false) { None } else { req.outlet_id.or(cur.outlet_id) };
    assert_capex_row_scope(scope, next_outlet)?;
    if let Some(oid) = next_outlet { if Some(oid) != cur.outlet_id { assert_outlet_owned(tx, tenant_id, oid).await?; } }

    let next_cat = if req.clear_category.unwrap_or(false) { None } else { req.category_id.or(cur.category_id) };
    if let Some(cid) = next_cat { if Some(cid) != cur.category_id { assert_category_owned(tx, tenant_id, cid).await?; } }

    let next_proof = if req.clear_proof_asset.unwrap_or(false) { None } else { req.proof_asset_id.or(cur.proof_asset_id) };
    if let Some(pid) = next_proof { if Some(pid) != cur.proof_asset_id { validate_proof_asset(tx, tenant_id, pid).await?; } }

    let (dep_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM asset_depreciation_runs WHERE tenant_id=$1 AND capex_asset_id=$2",
    )
    .bind(tenant_id).bind(capex_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;

    let next_cost = req.acquisition_cost.map(round_scale4).unwrap_or(cur.acquisition_cost);
    let next_salvage = req.salvage_value.map(round_scale4).unwrap_or(cur.salvage_value);
    let next_life = if req.clear_useful_life_months.unwrap_or(false) { None } else { req.useful_life_months.or(cur.useful_life_months) };
    let next_pdate = req.purchase_date.unwrap_or(cur.purchase_date);
    let next_dstart = if req.clear_depreciation_start_date.unwrap_or(false) { None } else { req.depreciation_start_date.or(cur.depreciation_start_date) };
    let next_target = if req.clear_target_payback_months.unwrap_or(false) { None } else { req.target_payback_months.or(cur.target_payback_months) };

    if dep_cnt > 0 && (next_cost != cur.acquisition_cost || next_salvage != cur.salvage_value || next_life != cur.useful_life_months || next_pdate != cur.purchase_date || next_dstart != cur.depreciation_start_date) {
        return Err(AppError::Conflict(
            "Biaya akuisisi, residu, umur ekonomis, dan tanggal penyusutan terkunci karena aset sudah memiliki jurnal penyusutan GL".to_owned(),
        ));
    }
    if cur.cash_ledger_entry_id.is_some() && (next_cost != cur.acquisition_cost || next_pdate != cur.purchase_date) {
        return Err(AppError::Conflict(
            "Nilai akuisisi dan tanggal beli terkunci karena sudah tercatat di Buku Kas (CAPEX_OUT). Hapus & catat ulang untuk koreksi.".to_owned(),
        ));
    }
    validate_capex_financials(next_cost, next_salvage, next_life, next_target)
        .map_err(|e| AppError::validation("capex", e.to_string()))?;

    let next_name = req.name.as_deref().map(|s| ammonia::clean(s.trim())).filter(|s| !s.is_empty()).unwrap_or(cur.name);
    let next_code = if req.clear_asset_code.unwrap_or(false) { None } else { clean_opt_text(req.asset_code.as_deref(), 64).map(|s| s.to_ascii_uppercase()).or(cur.asset_code) };
    let next_serial = if req.clear_serial_number.unwrap_or(false) { None } else { clean_opt_text(req.serial_number.as_deref(), 120).or(cur.serial_number) };
    let next_vendor = if req.clear_vendor_name.unwrap_or(false) { None } else { clean_opt_text(req.vendor_name.as_deref(), 160).or(cur.vendor_name) };
    let next_warranty = if req.clear_warranty_until.unwrap_or(false) { None } else { req.warranty_until.or(cur.warranty_until) };
    let next_notes = if req.clear_notes.unwrap_or(false) { None } else { req.notes.as_deref().map(|s| clean_optional_note(Some(s))).unwrap_or(cur.notes) };

    if let Some(ref code) = next_code {
        let dup: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM capex_assets WHERE tenant_id=$1 AND UPPER(asset_code)=$2 AND id<>$3 AND deleted_at IS NULL LIMIT 1",
        )
        .bind(tenant_id).bind(code).bind(capex_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
        if dup.is_some() {
            return Err(AppError::Conflict(format!("Kode aset '{code}' sudah digunakan")));
        }
    }

    sqlx::query(
        "UPDATE capex_assets SET outlet_id=$3, category_id=$4, asset_code=$5, name=$6, \
            serial_number=$7, vendor_name=$8, warranty_until=$9, purchase_date=$10, \
            acquisition_cost=$11, salvage_value=$12, useful_life_months=$13, \
            depreciation_start_date=$14, target_payback_months=$15, notes=$16, \
            proof_asset_id=$17, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(capex_id).bind(tenant_id).bind(next_outlet).bind(next_cat).bind(&next_code).bind(&next_name)
    .bind(&next_serial).bind(&next_vendor).bind(next_warranty).bind(next_pdate).bind(next_cost)
    .bind(next_salvage).bind(next_life).bind(next_dstart).bind(next_target).bind(&next_notes).bind(next_proof)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    get_capex_detail_in_tx(tx, tenant_id, scope, capex_id).await
}

pub async fn change_capex_status_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    scope: &CapexScope,
    capex_id: Uuid,
    req: &ChangeCapexStatusRequest,
) -> AppResult<CapexAssetDto> {
    let row: Option<(Option<Uuid>, String)> = sqlx::query_as(
        "SELECT outlet_id, status::text FROM capex_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(capex_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let (oid, cur_raw) = row.ok_or_else(|| AppError::NotFound("Aset CapEx tidak ditemukan".to_owned()))?;
    assert_capex_row_scope(scope, oid)?;

    let cur = CapexStatus::parse(&cur_raw).map_err(|e| AppError::validation("status", e.to_string()))?;
    let next = CapexStatus::parse(&req.status).map_err(|e| AppError::validation("status", e.to_string()))?;
    if next == CapexStatus::Disposed {
        return Err(AppError::validation("status", "Gunakan alur Pelepasan Aset (/dispose) untuk status DISPOSED"));
    }
    validate_capex_transition(cur, next).map_err(|e| AppError::Conflict(e.to_string()))?;

    sqlx::query("UPDATE capex_assets SET status=$3::capex_status, updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
        .bind(capex_id).bind(tenant_id).bind(next.as_str()).execute(&mut **tx).await.map_err(map_db_err)?;
    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'CAPEX_STATUS_CHANGE','capex_assets',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(capex_id)
    .bind(json!({ "from": cur.as_str(), "to": next.as_str(), "reason": clean_optional_note(req.reason.as_deref()) }))
    .execute(&mut **tx).await.map_err(map_db_err)?;

    get_capex_detail_in_tx(tx, tenant_id, scope, capex_id).await
}

pub async fn dispose_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    scope: &CapexScope,
    capex_id: Uuid,
    req: &DisposeCapexRequest,
) -> AppResult<CapexAssetDto> {
    let reason = ammonia::clean(req.reason.trim());
    if reason.len() < 5 {
        return Err(AppError::validation("reason", "Alasan pelepasan aset minimal 5 karakter"));
    }
    let proceeds = req.disposal_proceeds.map(round_scale4).unwrap_or(Decimal::ZERO);
    if proceeds < Decimal::ZERO {
        return Err(AppError::validation("disposal_proceeds", "Nilai jual/sisa tidak boleh negatif"));
    }
    let row: Option<(Option<Uuid>, String)> = sqlx::query_as(
        "SELECT outlet_id, status::text FROM capex_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(capex_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let (oid, cur_raw) = row.ok_or_else(|| AppError::NotFound("Aset CapEx tidak ditemukan".to_owned()))?;
    assert_capex_row_scope(scope, oid)?;

    let cur = CapexStatus::parse(&cur_raw).map_err(|e| AppError::validation("status", e.to_string()))?;
    validate_capex_transition(cur, CapexStatus::Disposed).map_err(|e| AppError::Conflict(e.to_string()))?;

    let disposed_at: DateTime<Utc> = req.disposed_at.unwrap_or_else(Utc::now);
    sqlx::query(
        "UPDATE capex_assets SET status='DISPOSED'::capex_status, disposed_at=$3, disposal_proceeds=$4, \
                disposal_reason=$5, updated_at=NOW() WHERE id=$1 AND tenant_id=$2",
    )
    .bind(capex_id).bind(tenant_id).bind(disposed_at).bind(proceeds).bind(&reason)
    .execute(&mut **tx).await.map_err(map_db_err)?;

    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'CAPEX_DISPOSE','capex_assets',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(capex_id)
    .bind(json!({ "disposal_proceeds": proceeds.to_string(), "reason": reason }))
    .execute(&mut **tx).await.map_err(map_db_err)?;

    get_capex_detail_in_tx(tx, tenant_id, scope, capex_id).await
}

pub async fn delete_capex_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    scope: &CapexScope,
    capex_id: Uuid,
) -> AppResult<bool> {
    let row: Option<(Option<Uuid>, String, Option<Uuid>, Decimal)> = sqlx::query_as(
        "SELECT outlet_id, name, cash_ledger_entry_id, acquisition_cost \
         FROM capex_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(capex_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let (oid, name, cash_id, cost) = row.ok_or_else(|| AppError::NotFound("Aset CapEx tidak ditemukan".to_owned()))?;
    assert_capex_row_scope(scope, oid)?;

    let (dep_cnt,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM asset_depreciation_runs WHERE tenant_id=$1 AND capex_asset_id=$2",
    )
    .bind(tenant_id).bind(capex_id).fetch_one(&mut **tx).await.map_err(map_db_err)?;
    if dep_cnt > 0 {
        return Err(AppError::Conflict(format!(
            "Aset memiliki {dep_cnt} histori penyusutan GL. Gunakan aksi Pelepasan Aset (DISPOSED) agar histori akuntansi tetap utuh."
        )));
    }

    let mut reversed_cash = false;
    if let Some(cid) = cash_id {
        let already_rev: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM cash_ledger_entries WHERE tenant_id=$1 AND reversal_of_id=$2)",
        )
        .bind(tenant_id).bind(cid).fetch_one(&mut **tx).await.map_err(map_db_err)?;
        if !already_rev {
            sqlx::query(
                "INSERT INTO cash_ledger_entries \
                    (id, tenant_id, outlet_id, allocation, direction, entry_kind, amount, occurred_at, \
                     ref_table, ref_id, notes, idempotency_key, created_by_user_id, reversal_of_id, reversal_reason) \
                 VALUES ($1,$2,$3,'BISNIS'::expense_allocation,'IN'::cash_direction,'CAPEX_OUT'::cash_entry_kind,\
                         $4,NOW(),'capex_assets',$5,$6,$7,$8,$9,'Hapus aset CapEx sebelum penyusutan')",
            )
            .bind(Uuid::now_v7()).bind(tenant_id).bind(oid).bind(round_scale4(cost)).bind(capex_id)
            .bind(format!("Pembalik CAPEX_OUT: {name}")).bind(format!("capex-rev:{cid}"))
            .bind(actor_user_id).bind(cid)
            .execute(&mut **tx).await.map_err(map_db_err)?;
            reversed_cash = true;
        }
    }

    sqlx::query("UPDATE capex_assets SET deleted_at=NOW(), updated_at=NOW() WHERE id=$1 AND tenant_id=$2")
        .bind(capex_id).bind(tenant_id).execute(&mut **tx).await.map_err(map_db_err)?;
    Ok(reversed_cash)
}

pub async fn get_capex_proof_asset_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    scope: &CapexScope,
    capex_id: Uuid,
) -> AppResult<(Uuid, String, String)> {
    let row: Option<(Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
        "SELECT outlet_id, proof_asset_id FROM capex_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(capex_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    let (oid, proof_id) = row.ok_or_else(|| AppError::NotFound("Aset CapEx tidak ditemukan".to_owned()))?;
    assert_capex_row_scope(scope, oid)?;
    let pid = proof_id.ok_or_else(|| AppError::NotFound("Aset ini belum memiliki lampiran bukti pembelian".to_owned()))?;
    let asset: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, storage_bucket, object_key FROM private_assets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
    )
    .bind(pid).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_db_err)?;
    asset.ok_or_else(|| AppError::NotFound("Berkas bukti pembelian tidak ditemukan".to_owned()))
}
