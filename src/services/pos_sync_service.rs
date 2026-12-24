use chrono::Utc;
use craftelist_core::round_scale4;
use rust_decimal::Decimal;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::db::rls_tx::with_tenant_tx;
use crate::error::{AppError, AppResult};
use crate::middleware::auth::TenantContext;
use crate::services::inventory_fefo_service::invalidate_alerts_cache;
use crate::services::pos_sync_order_ops::{handle_local_void, handle_order_sale};
use crate::services::pos_sync_types::{
    PosSyncBatchData, PosSyncBatchRequest, PosSyncEventInput, PosSyncEventResultDto,
    SyncShiftClosePayload, SyncShiftOpenPayload, MAX_SYNC_BATCH_EVENTS,
};
use crate::services::recipe_hpp_types::{map_db_err, parse_non_neg_dec};
use crate::AppState;

const VALID_EVENTS: &[&str] = &[
    "ORDER_SALE",
    "ORDER_LOCAL_VOID",
    "SHIFT_OPEN",
    "SHIFT_CLOSE",
];

/// Processes an offline POS outbox batch (`max 50 events`) idempotently within a tenant RLS tx.
pub async fn process_sync_batch(
    st: &AppState,
    t: &TenantContext,
    req: &PosSyncBatchRequest,
) -> AppResult<PosSyncBatchData> {
    let device_id = req.device_id.trim().to_owned();
    if device_id.is_empty() || device_id.len() > 80 {
        return Err(AppError::validation(
            "device_id",
            "device_id wajib diisi (1–80 karakter)",
        ));
    }
    if req.events.is_empty() {
        return Ok(PosSyncBatchData {
            results: Vec::new(),
        });
    }
    if req.events.len() > MAX_SYNC_BATCH_EVENTS {
        return Err(AppError::validation(
            "events",
            format!("Maksimal {MAX_SYNC_BATCH_EVENTS} event per batch sinkronisasi"),
        ));
    }

    let outlet_id = req.outlet_id;
    let events = req.events.clone();
    let tenant_id = t.tenant_id;
    let actor_id = t.user.user_id;

    let results = with_tenant_tx(&st.pg, tenant_id, actor_id, move |mut tx| async move {
        let outlet_ok: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM outlets WHERE id=$1 AND tenant_id=$2 AND deleted_at IS NULL",
        )
        .bind(outlet_id)
        .bind(tenant_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db_err)?;
        if outlet_ok.is_none() {
            return Err(AppError::NotFound("Outlet tidak ditemukan".to_owned()));
        }

        let mut out = Vec::with_capacity(events.len());
        for ev in &events {
            let res =
                apply_single_event(&mut tx, tenant_id, outlet_id, actor_id, &device_id, ev).await?;
            out.push(res);
        }
        Ok((out, tx))
    })
    .await?;

    invalidate_alerts_cache(&st.redis, tenant_id, Some(outlet_id)).await;
    Ok(PosSyncBatchData { results })
}

async fn apply_single_event(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    actor_id: Uuid,
    device_id: &str,
    ev: &PosSyncEventInput,
) -> AppResult<PosSyncEventResultDto> {
    let ev_type = ev.event_type.trim().to_ascii_uppercase();
    if !VALID_EVENTS.contains(&ev_type.as_str()) {
        return Err(AppError::validation(
            "events.event_type",
            format!("event_type tidak valid: '{ev_type}'"),
        ));
    }

    let existing: Option<(Option<Uuid>,)> = sqlx::query_as(
        "SELECT server_entity_id FROM pos_sync_receipts \
         WHERE tenant_id=$1 AND client_event_id=$2",
    )
    .bind(tenant_id)
    .bind(ev.client_event_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    if let Some((srv_id,)) = existing {
        return Ok(PosSyncEventResultDto {
            client_event_id: ev.client_event_id,
            server_entity_id: srv_id,
            sync_status: "DUPLICATE_IGNORED".to_owned(),
            conflict_detail: None,
        });
    }

    let (server_id, status, conflict) = match ev_type.as_str() {
        "SHIFT_OPEN" => {
            handle_shift_open(tx, tenant_id, outlet_id, actor_id, device_id, ev).await?
        }
        "SHIFT_CLOSE" => handle_shift_close(tx, tenant_id, ev).await?,
        "ORDER_SALE" => handle_order_sale(tx, tenant_id, outlet_id, actor_id, ev).await?,
        "ORDER_LOCAL_VOID" => handle_local_void(tx, tenant_id, outlet_id, ev).await?,
        _ => unreachable!("validated above"),
    };

    sqlx::query(
        "INSERT INTO pos_sync_receipts \
            (id, tenant_id, outlet_id, device_id, client_event_id, event_type, \
             local_receipt_seq, paired_sale_client_id, server_entity_id, sync_status, \
             conflict_detail, processed_at) \
         VALUES ($1,$2,$3,$4,$5,$6::pos_sync_event_type,$7,$8,$9,$10::pos_sync_status,$11,NOW())",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(device_id)
    .bind(ev.client_event_id)
    .bind(&ev_type)
    .bind(ev.local_receipt_seq)
    .bind(ev.paired_sale_client_id)
    .bind(server_id)
    .bind(status)
    .bind(&conflict)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok(PosSyncEventResultDto {
        client_event_id: ev.client_event_id,
        server_entity_id: server_id,
        sync_status: status.to_owned(),
        conflict_detail: conflict,
    })
}

async fn handle_shift_open(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    outlet_id: Uuid,
    actor_id: Uuid,
    device_id: &str,
    ev: &PosSyncEventInput,
) -> AppResult<(Option<Uuid>, &'static str, Option<String>)> {
    let p: SyncShiftOpenPayload = serde_json::from_value(ev.payload.clone())
        .map_err(|e| AppError::validation("payload", format!("SHIFT_OPEN tidak valid: {e}")))?;
    let opening = round_scale4(parse_non_neg_dec("opening_cash", &p.opening_cash)?);
    let opened_at = p.opened_at.unwrap_or_else(Utc::now);

    if let Some((open_id,)) = sqlx::query_as::<_, (Uuid,)>(
        "SELECT id FROM cashier_shifts \
         WHERE tenant_id=$1 AND outlet_id=$2 AND cashier_user_id=$3 AND status='OPEN'",
    )
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(actor_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?
    {
        return Ok((
            Some(open_id),
            "APPLIED_WITH_CONFLICT",
            Some(
                "Shift kasir sudah berstatus OPEN di server; event ditautkan ke shift aktif"
                    .to_owned(),
            ),
        ));
    }

    let shift_id = p.client_shift_id.unwrap_or_else(Uuid::now_v7);
    sqlx::query(
        "INSERT INTO cashier_shifts \
            (id, tenant_id, outlet_id, cashier_user_id, device_id, opened_at, opening_cash, status) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,'OPEN'::cashier_shift_status)",
    )
    .bind(shift_id)
    .bind(tenant_id)
    .bind(outlet_id)
    .bind(actor_id)
    .bind(device_id)
    .bind(opened_at)
    .bind(opening)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok((Some(shift_id), "APPLIED", None))
}

async fn handle_shift_close(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    ev: &PosSyncEventInput,
) -> AppResult<(Option<Uuid>, &'static str, Option<String>)> {
    let p: SyncShiftClosePayload = serde_json::from_value(ev.payload.clone())
        .map_err(|e| AppError::validation("payload", format!("SHIFT_CLOSE tidak valid: {e}")))?;
    let actual = round_scale4(parse_non_neg_dec(
        "actual_counted_cash",
        &p.actual_counted_cash,
    )?);
    let reason = p
        .variance_reason
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let locked: Option<(Decimal, String)> = sqlx::query_as(
        "SELECT opening_cash, status::text FROM cashier_shifts \
         WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
    )
    .bind(p.shift_id)
    .bind(tenant_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let Some((opening_cash, status)) = locked else {
        return Ok((
            None,
            "APPLIED_WITH_CONFLICT",
            Some("Shift kasir tidak ditemukan di server saat replay SHIFT_CLOSE".to_owned()),
        ));
    };
    if status != "OPEN" {
        return Ok((
            Some(p.shift_id),
            "APPLIED_WITH_CONFLICT",
            Some("Shift kasir sudah berstatus CLOSED di server".to_owned()),
        ));
    }

    let (cash_in,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(op.amount), 0) \
         FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         WHERE op.tenant_id=$1 AND o.cashier_shift_id=$2 \
           AND o.status <> 'VOIDED'::order_status \
           AND pm.channel_type='CASH'::payment_channel_type \
           AND op.payment_kind IN ('FULL','DEPOSIT_DP','BALANCE_SETTLEMENT') \
           AND op.verification_status IN ('AUTO_VERIFIED','VERIFIED')",
    )
    .bind(tenant_id)
    .bind(p.shift_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;
    let (cash_out,): (Decimal,) = sqlx::query_as(
        "SELECT COALESCE(SUM(op.amount), 0) \
         FROM order_payments op \
         JOIN orders o ON o.id = op.order_id AND o.tenant_id = op.tenant_id \
         JOIN payment_methods pm ON pm.id = op.payment_method_id AND pm.tenant_id = op.tenant_id \
         WHERE op.tenant_id=$1 AND o.cashier_shift_id=$2 \
           AND pm.channel_type='CASH'::payment_channel_type \
           AND op.payment_kind='REFUND'",
    )
    .bind(tenant_id)
    .bind(p.shift_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db_err)?;

    let expected = round_scale4(opening_cash + cash_in - cash_out);
    let variance = round_scale4(actual - expected);
    if variance != Decimal::ZERO && reason.is_none() {
        return Err(AppError::validation(
            "variance_reason",
            "Selisih uang fisik (variance != 0) wajib disertai alasan (SP-08)",
        ));
    }

    sqlx::query(
        "UPDATE cashier_shifts \
         SET closed_at=$3, expected_cash=$4, actual_counted_cash=$5, cash_variance=$6, \
             variance_reason=$7, status='CLOSED'::cashier_shift_status, updated_at=NOW() \
         WHERE id=$1 AND tenant_id=$2",
    )
    .bind(p.shift_id)
    .bind(tenant_id)
    .bind(p.closed_at.unwrap_or_else(Utc::now))
    .bind(expected)
    .bind(actual)
    .bind(variance)
    .bind(&reason)
    .execute(&mut **tx)
    .await
    .map_err(map_db_err)?;

    Ok((Some(p.shift_id), "APPLIED", None))
}
