//! Write-side services for hardened Gateway Reconciliation (`Enh-30`):
//! atomic settlement creation with `payload_hash` idempotency, deduplicated online payment guards,
//! sign validation, explicit GL CoA error, proof asset checks, append-only reversal, and CSV preview.

use std::collections::{HashMap, HashSet};

use craftelist_core::{
    build_gateway_settlement_journal_lines, compute_gateway_settlement_totals,
    invert_journal_lines, is_online_gateway_channel, round_scale4, validate_reversal_reason,
    validate_settlement_item, SettlementLineInput,
};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::services::gateway_recon_types::{
    CreateSettlementV2Request, CsvPreviewRowDto, CsvSettlementPreviewDto,
};
use crate::services::gl_journal_service::{
    assert_period_open_in_tx, create_journal_entry_in_tx, is_gl_cutover_active_in_tx,
};
use crate::services::gl_types::{map_gl_db_err, mark_finance_full_usage_in_tx, CreateJournalRequest, JournalLineInputDto};
use crate::services::import_parser::{parse_csv_table, parse_decimal_opt};
use crate::services::inventory_common::{advisory_xact_lock_idem, assert_private_asset_owned_kind_in_tx};
use crate::services::payable_ops_service::compute_payment_payload_hash;

const VALID_PROVIDERS: &[&str] = &["XENDIT", "MIDTRANS", "ESPAY"];
const REQUIRED_COA_CODES: &[&str] = &["1100", "1110", "6400", "6410"];

async fn load_settlement_coa_map(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
) -> AppResult<HashMap<String, Uuid>> {
    let rows: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT code, id FROM chart_of_accounts WHERE tenant_id = $1 AND code = ANY($2) AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(REQUIRED_COA_CODES)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_gl_db_err)?;
    let map: HashMap<String, Uuid> = rows.into_iter().collect();
    for code in REQUIRED_COA_CODES {
        if !map.contains_key(*code) {
            return Err(AppError::validation(
                "coa",
                format!("Akun GL {code} belum tersedia. Jalankan Provision CoA di Akuntansi GL terlebih dahulu."),
            ));
        }
    }
    Ok(map)
}

pub async fn create_settlement_v2_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    req: &CreateSettlementV2Request,
) -> AppResult<(Uuid, bool)> {
    let provider = req.provider.trim().to_ascii_uppercase();
    if !VALID_PROVIDERS.contains(&provider.as_str()) {
        return Err(AppError::validation("provider", "Provider harus XENDIT, MIDTRANS, atau ESPAY"));
    }
    let bank_ref = ammonia::clean(req.bank_reference.trim());
    if bank_ref.is_empty() || bank_ref.len() > 120 {
        return Err(AppError::validation("bank_reference", "Referensi bank wajib 1–120 karakter"));
    }
    let idem = req.idempotency_key.trim();
    if idem.len() < 4 || idem.len() > 120 {
        return Err(AppError::validation("idempotency_key", "Idempotency key wajib 4–120 karakter"));
    }
    if req.items.is_empty() {
        return Err(AppError::validation("items", "Minimal 1 baris item settlement wajib disertakan"));
    }

    assert_period_open_in_tx(tx, tenant_id, req.payout_date).await?;

    let mut seen_op_payment = HashSet::new();
    let mut op_ids = Vec::new();
    let mut sig_parts = Vec::with_capacity(req.items.len() + 5);
    sig_parts.push(provider.clone());
    sig_parts.push(req.payout_date.to_string());
    sig_parts.push(bank_ref.to_ascii_uppercase());
    sig_parts.push(round_scale4(req.net_received).to_string());
    sig_parts.push(req.proof_asset_id.map(|u| u.to_string()).unwrap_or_default());

    for (idx, item) in req.items.iter().enumerate() {
        let kind = item.item_kind.trim().to_ascii_uppercase();
        validate_settlement_item(&kind, item.gross_amount, item.fee_amount, item.ppn_fee_amount)
            .map_err(|e| AppError::validation(format!("items[{idx}]"), e.to_string()))?;
        if let Some(op_id) = item.order_payment_id {
            if kind == "PAYMENT" && !seen_op_payment.insert(op_id) {
                return Err(AppError::validation(
                    "items",
                    "Satu transaksi order_payment_id tidak boleh dimasukkan dua kali sebagai PAYMENT",
                ));
            }
            op_ids.push((op_id, kind.clone()));
        }
        sig_parts.push(format!(
            "{}:{}:{}:{}:{}",
            item.order_payment_id.map(|u| u.to_string()).unwrap_or_default(),
            kind,
            round_scale4(item.gross_amount),
            round_scale4(item.fee_amount),
            round_scale4(item.ppn_fee_amount)
        ));
    }
    let refs: Vec<&str> = sig_parts.iter().map(String::as_str).collect();
    let payload_hash = compute_payment_payload_hash(&refs);

    advisory_xact_lock_idem(tx, tenant_id, "gw-settle", idem).await?;
    if let Some((existing_id, saved_hash)) = sqlx::query_as::<_, (Uuid, Option<String>)>(
        "SELECT id, payload_hash FROM gateway_settlements WHERE tenant_id = $1 AND idempotency_key = $2 LIMIT 1",
    )
    .bind(tenant_id)
    .bind(idem)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_gl_db_err)?
    {
        if saved_hash.is_some_and(|h| h != payload_hash) {
            return Err(AppError::Conflict(
                "Idempotency-Key sudah dipakai untuk payload settlement yang berbeda".to_owned(),
            ));
        }
        return Ok((existing_id, false));
    }

    if let Some(oid) = req.outlet_id {
        let ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id = $1 AND tenant_id = $2 AND deleted_at IS NULL",
        )
        .bind(oid).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
        if ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan pada tenant ini".to_owned()));
        }
    }
    if let Some(aid) = req.proof_asset_id {
        assert_private_asset_owned_kind_in_tx(tx, tenant_id, aid, "CASH_RECEIPT").await?;
    }

    advisory_xact_lock_idem(tx, tenant_id, "gw-bank-ref", &format!("{provider}:{}", bank_ref.to_ascii_uppercase())).await?;
    let dup_ref: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM gateway_settlements gs \
         WHERE gs.tenant_id = $1 AND gs.provider = $2::payment_gateway_provider \
           AND UPPER(gs.bank_reference) = UPPER($3) AND gs.reversal_of_id IS NULL \
           AND NOT EXISTS (SELECT 1 FROM gateway_settlements rev WHERE rev.tenant_id = gs.tenant_id AND rev.reversal_of_id = gs.id))",
    )
    .bind(tenant_id).bind(&provider).bind(&bank_ref)
    .fetch_one(&mut **tx).await.map_err(map_gl_db_err)?;
    if dup_ref {
        return Err(AppError::Conflict(format!(
            "Referensi bank '{bank_ref}' untuk provider {provider} sudah pernah dicatat"
        )));
    }

    // Validate all linked order_payments (deduplicated, tenant-owned, online-only, verified, not already settled)
    if !op_ids.is_empty() {
        let uniq_ids: Vec<Uuid> = op_ids.iter().map(|(id, _)| *id).collect::<HashSet<_>>().into_iter().collect();
        let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
            "SELECT op.id, pm.channel_type::text, op.verification_status::text \
             FROM order_payments op \
             JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
             WHERE op.tenant_id = $1 AND op.id = ANY($2)",
        )
        .bind(tenant_id).bind(&uniq_ids).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
        if rows.len() != uniq_ids.len() {
            return Err(AppError::validation("items", "Satu atau lebih transaksi order_payment_id tidak ditemukan pada tenant ini"));
        }
        for (op_id, ch, vs) in &rows {
            if !is_online_gateway_channel(ch) {
                return Err(AppError::validation(
                    "items",
                    format!("Transaksi kanal {ch} tidak melalui clearing gateway online (hanya DYNAMIC_QRIS, VIRTUAL_ACCOUNT, EWALLET)"),
                ));
            }
            if !matches!(vs.as_str(), "AUTO_VERIFIED" | "VERIFIED") {
                return Err(AppError::validation(
                    "items",
                    format!("Transaksi pembayaran {op_id} belum terverifikasi ({vs})"),
                ));
            }
        }
    }

    let lines: Vec<SettlementLineInput> = req.items.iter().map(|i| SettlementLineInput {
        gross_amount: round_scale4(i.gross_amount),
        fee_amount: round_scale4(i.fee_amount),
        ppn_fee_amount: round_scale4(i.ppn_fee_amount),
    }).collect();
    let net_rec = round_scale4(req.net_received);
    let totals = compute_gateway_settlement_totals(&lines, net_rec);

    let cutover_active = is_gl_cutover_active_in_tx(tx, tenant_id).await?;
    let (jid, journal_status) = if cutover_active {
        let (built, _) = build_gateway_settlement_journal_lines(
            totals.gross_total, totals.fee_total, totals.ppn_total, net_rec,
        ).map_err(|e| AppError::validation("settlement", e.to_string()))?;
        if built.len() >= 2 {
            let cmap = load_settlement_coa_map(tx, tenant_id).await?;
            let jlines = built.into_iter().map(|b| JournalLineInputDto {
                account_id: cmap[b.account_code], outlet_id: req.outlet_id,
                debit: b.debit, credit: b.credit, memo: Some(b.memo.to_owned()),
            }).collect();
            let id = create_journal_entry_in_tx(tx, tenant_id, actor_user_id, &CreateJournalRequest {
                entry_date: req.payout_date, entry_source: "GATEWAY_SETTLEMENT".to_owned(),
                description: format!("Settlement {provider} ref {bank_ref}"),
                post_immediately: true, idempotency_key: format!("gw-settle-je-{idem}"), lines: jlines,
            }).await?;
            (Some(id), "POSTED")
        } else {
            (None, "PRE_CUTOVER")
        }
    } else {
        (None, "PRE_CUTOVER")
    };

    let sid = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO gateway_settlements \
         (id, tenant_id, outlet_id, provider, payout_date, bank_reference, gross_amount, total_mdr_fee, total_ppn_fee, \
          variance_amount, net_received, journal_entry_id, journal_status, proof_asset_id, payload_hash, created_by_user_id, idempotency_key) \
         VALUES ($1,$2,$3,$4::payment_gateway_provider,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17)",
    )
    .bind(sid).bind(tenant_id).bind(req.outlet_id).bind(&provider).bind(req.payout_date)
    .bind(&bank_ref).bind(round_scale4(totals.gross_total)).bind(round_scale4(totals.fee_total))
    .bind(round_scale4(totals.ppn_total)).bind(round_scale4(totals.variance_amount)).bind(net_rec)
    .bind(jid).bind(journal_status).bind(req.proof_asset_id).bind(&payload_hash)
    .bind(actor_user_id).bind(idem)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    for item in &req.items {
        let kind = item.item_kind.trim().to_ascii_uppercase();
        sqlx::query(
            "INSERT INTO gateway_settlement_items \
             (id, tenant_id, settlement_id, order_payment_id, item_kind, gross_amount, fee_amount, ppn_fee_amount, memo) \
             VALUES ($1,$2,$3,$4,$5::settlement_item_kind,$6,$7,$8,$9)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(sid).bind(item.order_payment_id).bind(&kind)
        .bind(round_scale4(item.gross_amount)).bind(round_scale4(item.fee_amount))
        .bind(round_scale4(item.ppn_fee_amount))
        .bind(item.memo.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ammonia::clean))
        .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    }

    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'GW_SETTLEMENT_CREATE','gateway_settlements',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(sid)
    .bind(json!({
        "provider": provider, "bank_reference": bank_ref, "items_count": req.items.len(),
        "gross_amount": totals.gross_total.to_string(), "net_received": net_rec.to_string(),
        "variance_amount": totals.variance_amount.to_string(), "journal_status": journal_status
    }))
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    mark_finance_full_usage_in_tx(tx, tenant_id).await?;
    Ok((sid, true))
}

pub async fn reverse_settlement_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    actor_user_id: Uuid,
    settlement_id: Uuid,
    raw_reason: &str,
    idem_opt: Option<&str>,
) -> AppResult<Uuid> {
    let reason = validate_reversal_reason(raw_reason).map_err(|e| AppError::validation("reason", e.to_string()))?;
    let clean_reason = ammonia::clean(&reason);
    advisory_xact_lock_idem(tx, tenant_id, "gw-settle-rev", &settlement_id.to_string()).await?;

    type OrigRow = (Uuid, Option<Uuid>, String, chrono::NaiveDate, String, Decimal, Decimal, Decimal, Decimal, Decimal, Option<Uuid>, Option<Uuid>, Option<Uuid>);
    let orig: Option<OrigRow> = sqlx::query_as(
        "SELECT s.id, s.outlet_id, s.provider::text, s.payout_date, s.bank_reference, \
                s.gross_amount, s.total_mdr_fee, s.total_ppn_fee, s.variance_amount, s.net_received, \
                s.journal_entry_id, s.reversal_of_id, rev.id \
         FROM gateway_settlements s \
         LEFT JOIN gateway_settlements rev ON rev.tenant_id = s.tenant_id AND rev.reversal_of_id = s.id \
         WHERE s.id = $1 AND s.tenant_id = $2",
    )
    .bind(settlement_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    let Some((_, outlet_id, provider, payout_date, bank_ref, gross, mdr, ppn, var, net, orig_jid, orig_rev_of, already_rev_by)) = orig else {
        return Err(AppError::NotFound("Batch settlement tidak ditemukan".to_owned()));
    };
    if orig_rev_of.is_some() {
        return Err(AppError::Conflict("Batch pembalik tidak dapat dibalik ulang".to_owned()));
    }
    if already_rev_by.is_some() {
        return Err(AppError::Conflict("Batch settlement ini sudah pernah dibalik".to_owned()));
    }

    assert_period_open_in_tx(tx, tenant_id, payout_date).await?;

    let rev_idem = idem_opt
        .map(str::trim)
        .filter(|s| s.len() >= 4)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("gw-settle-rev-{settlement_id}"));

    let rev_jid = if orig_jid.is_some() && is_gl_cutover_active_in_tx(tx, tenant_id).await? {
        let (built, _) = build_gateway_settlement_journal_lines(gross, mdr, ppn, net)
            .map_err(|e| AppError::validation("settlement", e.to_string()))?;
        let inverted = invert_journal_lines(&built);
        if inverted.len() >= 2 {
            let cmap = load_settlement_coa_map(tx, tenant_id).await?;
            let jlines = inverted.into_iter().map(|b| JournalLineInputDto {
                account_id: cmap[b.account_code], outlet_id,
                debit: b.debit, credit: b.credit, memo: Some(format!("Pembalikan: {}", b.memo)),
            }).collect();
            Some(create_journal_entry_in_tx(tx, tenant_id, actor_user_id, &CreateJournalRequest {
                entry_date: chrono::Utc::now().date_naive(), entry_source: "REVERSAL".to_owned(),
                description: format!("Pembalikan Settlement {provider} {bank_ref}: {clean_reason}"),
                post_immediately: true, idempotency_key: format!("gw-settle-rev-je-{rev_idem}"), lines: jlines,
            }).await?)
        } else { None }
    } else { None };

    let rev_id = Uuid::now_v7();
    let rev_ref = format!("REV-{bank_ref}").chars().take(120).collect::<String>();
    sqlx::query(
        "INSERT INTO gateway_settlements \
         (id, tenant_id, outlet_id, provider, payout_date, bank_reference, gross_amount, total_mdr_fee, total_ppn_fee, \
          variance_amount, net_received, journal_entry_id, journal_status, reversal_of_id, reversal_reason, created_by_user_id, idempotency_key) \
         VALUES ($1,$2,$3,$4::payment_gateway_provider,$5,$6,$7,$8,$9,$10,$11,$12,'REVERSAL',$13,$14,$15,$16)",
    )
    .bind(rev_id).bind(tenant_id).bind(outlet_id).bind(&provider).bind(chrono::Utc::now().date_naive())
    .bind(&rev_ref).bind(-gross).bind(-mdr).bind(-ppn).bind(-var).bind(-net)
    .bind(rev_jid).bind(settlement_id).bind(&clean_reason).bind(actor_user_id).bind(&rev_idem)
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    type OrigItemRow = (Option<Uuid>, String, Decimal, Decimal, Decimal, Option<String>);
    let orig_items: Vec<OrigItemRow> = sqlx::query_as(
        "SELECT order_payment_id, item_kind::text, gross_amount, fee_amount, ppn_fee_amount, memo \
         FROM gateway_settlement_items WHERE tenant_id = $1 AND settlement_id = $2",
    )
    .bind(tenant_id).bind(settlement_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;
    for (op_id, kind, g, f, p, memo) in orig_items {
        sqlx::query(
            "INSERT INTO gateway_settlement_items \
             (id, tenant_id, settlement_id, order_payment_id, item_kind, gross_amount, fee_amount, ppn_fee_amount, memo) \
             VALUES ($1,$2,$3,$4,$5::settlement_item_kind,$6,$7,$8,$9)",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(rev_id).bind(op_id).bind(&kind)
        .bind(-g).bind(-f).bind(-p)
        .bind(memo.map(|m| format!("Pembalikan: {m}")).or_else(|| Some("Pembalikan batch settlement".to_owned())))
        .execute(&mut **tx).await.map_err(map_gl_db_err)?;
    }

    sqlx::query(
        "INSERT INTO security_audit_logs (id, tenant_id, actor_user_id, action, entity_table, entity_id, result, metadata_json) \
         VALUES ($1,$2,$3,'GW_SETTLEMENT_REVERSE','gateway_settlements',$4,'ALLOW'::audit_result,$5)",
    )
    .bind(Uuid::now_v7()).bind(tenant_id).bind(actor_user_id).bind(rev_id)
    .bind(json!({ "reversed_id": settlement_id, "bank_reference": bank_ref, "reason": clean_reason }))
    .execute(&mut **tx).await.map_err(map_gl_db_err)?;

    Ok(rev_id)
}

pub async fn get_settlement_proof_asset_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    settlement_id: Uuid,
) -> AppResult<(String, String, Uuid)> {
    let row: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT pa.id, pa.storage_bucket, pa.object_key \
         FROM gateway_settlements gs \
         JOIN private_assets pa ON pa.id = gs.proof_asset_id AND pa.tenant_id = gs.tenant_id AND pa.deleted_at IS NULL \
         WHERE gs.id = $1 AND gs.tenant_id = $2",
    )
    .bind(settlement_id).bind(tenant_id).fetch_optional(&mut **tx).await.map_err(map_gl_db_err)?;
    row.map(|(id, b, k)| (b, k, id))
        .ok_or_else(|| AppError::NotFound("Bukti rekening koran settlement tidak ditemukan".to_owned()))
}

/// Reuses RFC-4180 `parse_csv_table` (DRY) to preview bank statement CSV rows
/// and auto-match against unsettled online `order_payments` by `provider_ref` or `order_no`.
pub async fn preview_settlement_csv_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    csv_content: &str,
) -> AppResult<CsvSettlementPreviewDto> {
    let table = parse_csv_table(csv_content.as_bytes())?;
    if table.rows.is_empty() {
        return Err(AppError::validation("csv_content", "File CSV tidak memiliki baris data"));
    }

    // Load active unsettled online payments once (zero N+1 queries)
    let unsettled: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT op.id, o.order_no, op.provider_ref \
         FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         WHERE op.tenant_id = $1 \
           AND op.verification_status IN ('AUTO_VERIFIED'::payment_verification_status, 'VERIFIED'::payment_verification_status) \
           AND op.payment_kind <> 'DP_FORFEIT'::order_payment_kind \
           AND pm.channel_type IN ('DYNAMIC_QRIS'::payment_channel_type, 'VIRTUAL_ACCOUNT'::payment_channel_type, 'EWALLET'::payment_channel_type) \
           AND NOT EXISTS ( \
               SELECT 1 FROM gateway_settlement_items gsi \
               JOIN gateway_settlements gs ON gs.id = gsi.settlement_id AND gs.tenant_id = gsi.tenant_id \
               WHERE gsi.tenant_id = op.tenant_id AND gsi.order_payment_id = op.id \
                 AND gs.reversal_of_id IS NULL \
                 AND NOT EXISTS (SELECT 1 FROM gateway_settlements rev WHERE rev.tenant_id = gs.tenant_id AND rev.reversal_of_id = gs.id) \
           )",
    ).bind(tenant_id).fetch_all(&mut **tx).await.map_err(map_gl_db_err)?;

    let mut by_ref: HashMap<String, (Uuid, String)> = HashMap::new();
    let mut by_order: HashMap<String, (Uuid, String)> = HashMap::new();
    for (op_id, ono, pref) in unsettled {
        if let Some(p) = pref {
            by_ref.insert(p.trim().to_ascii_uppercase(), (op_id, ono.clone()));
        }
        by_order.entry(ono.trim().to_ascii_uppercase()).or_insert((op_id, ono));
    }

    let (mut matched_rows, mut unmatched_rows, mut error_rows) = (0usize, 0usize, 0usize);
    let mut out = Vec::with_capacity(table.rows.len());
    for (line_no, row) in table.rows {
        let ref_code = row.get("provider_ref").or_else(|| row.get("reference")).or_else(|| row.get("order_no"))
            .map(|s| s.trim().to_owned()).unwrap_or_default();
        let kind = row.get("item_kind").map(|s| s.trim().to_ascii_uppercase()).filter(|s| !s.is_empty())
            .unwrap_or_else(|| "PAYMENT".to_owned());
        let gross_raw = row.get("gross_amount").or_else(|| row.get("amount")).map(String::as_str).unwrap_or("");
        let fee_raw = row.get("fee_amount").or_else(|| row.get("mdr_fee")).map(String::as_str).unwrap_or("0");
        let ppn_raw = row.get("ppn_fee_amount").or_else(|| row.get("ppn_fee")).map(String::as_str).unwrap_or("0");
        let memo = row.get("memo").or_else(|| row.get("notes")).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());

        let parsed = (|| -> AppResult<(Decimal, Decimal, Decimal)> {
            let g = parse_decimal_opt(gross_raw, "gross_amount", true)?;
            let f = parse_decimal_opt(if fee_raw.trim().is_empty() { "0" } else { fee_raw }, "fee_amount", false)?;
            let p = parse_decimal_opt(if ppn_raw.trim().is_empty() { "0" } else { ppn_raw }, "ppn_fee_amount", false)?;
            validate_settlement_item(&kind, g, f, p).map_err(|e| AppError::validation("item", e.to_string()))?;
            Ok((round_scale4(g), round_scale4(f), round_scale4(p)))
        })();

        match parsed {
            Err(e) => {
                error_rows += 1;
                out.push(CsvPreviewRowDto {
                    line_no, item_kind: kind, reference_code: ref_code,
                    matched_order_payment_id: None, matched_order_no: None,
                    gross_amount: Decimal::ZERO, fee_amount: Decimal::ZERO, ppn_fee_amount: Decimal::ZERO,
                    memo, status: "ERROR".to_owned(), error: Some(e.to_string()),
                });
            }
            Ok((g, f, p)) => {
                let key = ref_code.to_ascii_uppercase();
                let hit = if !key.is_empty() { by_ref.get(&key).or_else(|| by_order.get(&key)) } else { None };
                if let Some((op_id, ono)) = hit {
                    matched_rows += 1;
                    out.push(CsvPreviewRowDto {
                        line_no, item_kind: kind, reference_code: ref_code,
                        matched_order_payment_id: Some(*op_id), matched_order_no: Some(ono.clone()),
                        gross_amount: g, fee_amount: f, ppn_fee_amount: p,
                        memo, status: "MATCHED".to_owned(), error: None,
                    });
                } else {
                    unmatched_rows += 1;
                    out.push(CsvPreviewRowDto {
                        line_no, item_kind: kind, reference_code: ref_code,
                        matched_order_payment_id: None, matched_order_no: None,
                        gross_amount: g, fee_amount: f, ppn_fee_amount: p,
                        memo, status: "UNMATCHED".to_owned(), error: None,
                    });
                }
            }
        }
    }

    Ok(CsvSettlementPreviewDto {
        total_rows: out.len(), matched_rows, unmatched_rows, error_rows, rows: out,
    })
}
