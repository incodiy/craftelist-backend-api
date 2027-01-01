use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use rust_decimal::Decimal;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::rls_tx::{with_tenant_tx, with_webhook_token_tx};
use crate::error::{AppError, AppResult};
use crate::response::ApiEnvelope;
use crate::routes::order_dto::AddOrderPaymentRequest;
use crate::security::crypto::decrypt_secret;
use crate::services::order_payment_service::{record_order_payment_in_tx, RecordPaymentParams};
use crate::services::payment_gateway_service::{
    hash_webhook_token, verify_sha256_signature_ct, verify_sha512_signature_ct, verify_token_constant_time, verify_webhook_signature,
};
use crate::services::payment_gateway_vault::{compute_channel_gateway_fee_in_tx, insert_gateway_log_in_tx};
use crate::services::recipe_hpp_types::{map_db_err, parse_pos_dec};
use crate::AppState;

pub struct WebhookSlotCreds {
    pub config_id: Uuid,
    pub tenant_id: Uuid,
    pub environment: String,
    pub webhook_secret: String,
    pub signature_key: Option<String>,
    pub callback_password: Option<String>,
}

pub async fn load_webhook_creds(
    state: &AppState,
    webhook_token: &str,
    provider: &str,
) -> AppResult<WebhookSlotCreds> {
    let token_hash = hash_webhook_token(webhook_token);
    let th_q = token_hash.clone();
    let prov_q = provider.to_owned();
    type GwCredRow = (Uuid, Uuid, String, Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>);
    let found: Option<GwCredRow> =
        with_webhook_token_tx(&state.pg, &token_hash, move |mut tx| async move {
            let r = sqlx::query_as(
                "SELECT id, tenant_id, environment::text, encrypted_webhook_secret,
                        encrypted_signature_key, encrypted_callback_password
                 FROM tenant_payment_gateway_configs
                 WHERE webhook_token_hash = $1 AND provider = $2::payment_gateway_provider
                   AND is_enabled = TRUE AND deleted_at IS NULL",
            )
            .bind(&th_q)
            .bind(&prov_q)
            .fetch_optional(&mut *tx)
            .await?;
            Ok((r, tx))
        })
        .await?;

    let (config_id, tenant_id, environment, enc_wh, enc_sig, enc_cb) = found.ok_or_else(|| {
        AppError::Unauthorized("Webhook token tidak valid atau sudah dirotasi".to_owned())
    })?;
    let key = &state.config.data_encryption_key;
    let dec_req = |b: Option<Vec<u8>>| -> AppResult<Option<String>> {
        let Some(bytes) = b else { return Ok(None) };
        let s = std::str::from_utf8(&bytes)
            .map_err(|_| AppError::Internal("encrypted webhook field corrupt".to_owned()))?;
        Ok(Some(decrypt_secret(key, s)?))
    };
    let webhook_secret = dec_req(enc_wh)?.unwrap_or_default();
    Ok(WebhookSlotCreds {
        config_id,
        tenant_id,
        environment,
        webhook_secret,
        signature_key: dec_req(enc_sig)?,
        callback_password: dec_req(enc_cb)?,
    })
}

fn map_channel_to_type(channel_code: &str) -> &'static str {
    let up = channel_code.trim().to_ascii_uppercase();
    if up.contains("QRIS") {
        "DYNAMIC_QRIS"
    } else if up.contains("VA") || up.contains("VIRTUAL") || up.contains("BILL") {
        "VIRTUAL_ACCOUNT"
    } else {
        "EWALLET"
    }
}

pub struct WebhookSettleInput<'a> {
    pub provider: &'a str,
    pub event_type: &'a str,
    pub order_no: Option<&'a str>,
    pub order_id_opt: Option<Uuid>,
    pub channel_code: Option<&'a str>,
    pub provider_ref: Option<&'a str>,
    pub supplied_amount: Option<Decimal>,
    pub idem_key: &'a str,
    pub masked_payload: serde_json::Value,
}

pub async fn settle_order_from_webhook(
    state: &AppState,
    creds: &WebhookSlotCreds,
    input: WebhookSettleInput<'_>,
) -> AppResult<()> {
    let WebhookSettleInput {
        provider,
        event_type,
        order_no,
        order_id_opt,
        channel_code,
        provider_ref,
        supplied_amount,
        idem_key,
        masked_payload,
    } = input;
    let tenant_id = creds.tenant_id;
    let cfg_id = creds.config_id;
    let env = creds.environment.clone();
    let prov = provider.to_owned();
    let evt = event_type.to_owned();
    let ono_owned = order_no.map(str::to_owned);
    let ch_owned = channel_code.map(|s| s.trim().to_ascii_uppercase());
    let pref_owned = provider_ref.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let idem_owned = idem_key.to_owned();

    with_tenant_tx(&state.pg, tenant_id, Uuid::nil(), move |mut tx| async move {
        let ord: Option<(Uuid, String, Decimal, Decimal)> = if let Some(oid) = order_id_opt {
            sqlx::query_as(
                "SELECT id, order_no, total_amount, paid_amount FROM orders
                 WHERE tenant_id=$1 AND id=$2 FOR UPDATE",
            )
            .bind(tenant_id)
            .bind(oid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?
        } else if let Some(ref ono) = ono_owned {
            sqlx::query_as(
                "SELECT id, order_no, total_amount, paid_amount FROM orders
                 WHERE tenant_id=$1 AND order_no=$2 FOR UPDATE",
            )
            .bind(tenant_id)
            .bind(ono)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?
        } else {
            None
        };

        let Some((order_id, real_ono, total, paid)) = ord else {
            insert_gateway_log_in_tx(
                &mut tx, tenant_id, Some(cfg_id), &prov, &env, "INBOUND", &evt,
                ono_owned.as_deref(), 200, None, Some(true), Some(&idem_owned),
                masked_payload, Some("Order tidak ditemukan pada tenant ini"),
            )
            .await?;
            return Ok(((), tx));
        };

        let balance = (total - paid).max(Decimal::ZERO);
        let Some(amt) = supplied_amount else {
            insert_gateway_log_in_tx(
                &mut tx, tenant_id, Some(cfg_id), &prov, &env, "INBOUND", &evt,
                Some(&real_ono), 422, None, Some(true), Some(&idem_owned),
                masked_payload, Some("Nominal amount wajib dikirim pada webhook pembayaran"),
            )
            .await?;
            return Err(AppError::validation("amount", "Nominal webhook wajib tersedia"));
        };
        if amt <= Decimal::ZERO || (balance > Decimal::ZERO && amt > balance) {
            insert_gateway_log_in_tx(
                &mut tx, tenant_id, Some(cfg_id), &prov, &env, "INBOUND", &evt,
                Some(&real_ono), 422, None, Some(true), Some(&idem_owned),
                masked_payload, Some("Nominal webhook tidak cocok dengan sisa tagihan order"),
            )
            .await?;
            return Err(AppError::validation("amount", "Nominal webhook tidak sesuai sisa tagihan"));
        }

        // Explicit channel mapping first (never blind LIMIT 1 without channel match)
        let mut pm_id: Option<Uuid> = None;
        if let Some(ref ch) = ch_owned {
            pm_id = sqlx::query_scalar(
                "SELECT payment_method_id FROM tenant_gateway_channel_configs
                 WHERE tenant_id=$1 AND gateway_config_id=$2 AND channel_code=$3
                   AND payment_method_id IS NOT NULL LIMIT 1",
            )
            .bind(tenant_id)
            .bind(cfg_id)
            .bind(ch)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db_err)?;

            if pm_id.is_none() {
                let target_type = map_channel_to_type(ch);
                pm_id = sqlx::query_scalar(
                    "SELECT id FROM payment_methods
                     WHERE tenant_id=$1 AND deleted_at IS NULL AND is_active=TRUE
                       AND channel_type::text = $2
                     ORDER BY created_at ASC LIMIT 1",
                )
                .bind(tenant_id)
                .bind(target_type)
                .fetch_optional(&mut *tx)
                .await
                .map_err(map_db_err)?;
            }
        }

        if let Some(resolved_pm) = pm_id {
            let gw_fee = match ch_owned.as_deref() {
                Some(ch) => compute_channel_gateway_fee_in_tx(&mut tx, tenant_id, cfg_id, ch, amt).await?,
                None => Decimal::ZERO,
            };
            let req = AddOrderPaymentRequest {
                payment_method_id: resolved_pm,
                payment_kind: if amt < balance { "DEPOSIT_DP".to_owned() } else { "FULL".to_owned() },
                amount: amt.to_string(),
                proof_asset_id: None, cashier_shift_id: None,
                counter_confirmed: None, complete_if_paid: None,
            };
            let _ = record_order_payment_in_tx(
                &mut tx,
                RecordPaymentParams {
                    tenant_id, user_id: Uuid::nil(), role: "WEBHOOK", order_id,
                    idem_key: &idem_owned, req: &req, amount: amt, force_auto_verified: true,
                    provider_ref: pref_owned.as_deref(), gateway_channel_code: ch_owned.as_deref(),
                    gateway_fee_amount: gw_fee,
                },
            ).await?;
            insert_gateway_log_in_tx(
                &mut tx, tenant_id, Some(cfg_id), &prov, &env, "INBOUND", &evt,
                Some(&real_ono), 200, None, Some(true), Some(&idem_owned),
                masked_payload, None,
            )
            .await?;
        } else {
            insert_gateway_log_in_tx(
                &mut tx, tenant_id, Some(cfg_id), &prov, &env, "INBOUND", &evt,
                Some(&real_ono), 422, None, Some(true), Some(&idem_owned),
                masked_payload, Some("Metode pembayaran kanal belum dipetakan di /masters"),
            )
            .await?;
        }
        Ok(((), tx))
    })
    .await
}

async fn log_rejected_webhook(state: &AppState, creds: &WebhookSlotCreds, provider: &str, event: &str, reason: &str) {
    let env = creds.environment.clone();
    let cfg_id = creds.config_id;
    let prov = provider.to_owned();
    let evt = event.to_owned();
    let rsn = reason.to_owned();
    let _ = with_tenant_tx(&state.pg, creds.tenant_id, Uuid::nil(), move |mut tx| async move {
        let _ = insert_gateway_log_in_tx(
            &mut tx, creds.tenant_id, Some(cfg_id), &prov, &env, "INBOUND", &evt,
            None, 401, None, Some(false), None, serde_json::json!({}), Some(&rsn),
        )
        .await;
        Ok(((), tx))
    })
    .await;
}

#[derive(Debug, Deserialize)]
struct MidtransPayload {
    order_id: Option<String>,
    status_code: Option<String>,
    gross_amount: Option<String>,
    signature_key: Option<String>,
    transaction_status: Option<String>,
    payment_type: Option<String>,
    transaction_id: Option<String>,
}

pub async fn handle_native_or_hmac_midtrans(
    state: &AppState,
    creds: &WebhookSlotCreds,
    headers: &HeaderMap,
    body: &Bytes,
) -> AppResult<Json<ApiEnvelope<()>>> {
    if let Some(sig) = headers.get("x-craftelist-signature").and_then(|v| v.to_str().ok()) {
        if verify_webhook_signature(&creds.webhook_secret, body, sig).is_err() {
            log_rejected_webhook(state, creds, "MIDTRANS", "HMAC_VERIFY", "Signature x-craftelist-signature tidak cocok").await;
            return Err(AppError::Unauthorized("Signature webhook tidak cocok".to_owned()));
        }
        return handle_custom_json_settlement(state, creds, "MIDTRANS", body).await;
    }

    let p: MidtransPayload = serde_json::from_slice(body)
        .map_err(|_| AppError::BadRequest("Payload Midtrans tidak valid".to_owned()))?;
    let (Some(order_no), Some(status_code), Some(gross_amount), Some(sig_key)) = (
        p.order_id.as_deref(),
        p.status_code.as_deref(),
        p.gross_amount.as_deref(),
        p.signature_key.as_deref(),
    ) else {
        log_rejected_webhook(state, creds, "MIDTRANS", "SHA512_VERIFY", "Field signature Midtrans tidak lengkap").await;
        return Err(AppError::Unauthorized("Header signature Midtrans diperlukan".to_owned()));
    };
    let raw_sig = format!("{order_no}{status_code}{gross_amount}{}", creds.webhook_secret);
    if !verify_sha512_signature_ct(&raw_sig, sig_key) {
        log_rejected_webhook(state, creds, "MIDTRANS", "SHA512_VERIFY", "signature_key Midtrans SHA-512 tidak valid").await;
        return Err(AppError::Unauthorized("Signature Midtrans tidak valid".to_owned()));
    }
    let tx_status = p.transaction_status.as_deref().unwrap_or("").to_ascii_lowercase();
    if matches!(tx_status.as_str(), "settlement" | "capture") {
        let amt = parse_pos_dec("gross_amount", gross_amount)?;
        let idem = format!("webhook:MIDTRANS:{}", p.transaction_id.as_deref().unwrap_or(order_no));
        settle_order_from_webhook(
            state, creds,
            WebhookSettleInput {
                provider: "MIDTRANS", event_type: &tx_status, order_no: Some(order_no),
                order_id_opt: None, channel_code: p.payment_type.as_deref(),
                provider_ref: p.transaction_id.as_deref().or(Some(order_no)),
                supplied_amount: Some(amt), idem_key: &idem,
                masked_payload: serde_json::json!({ "order_id": order_no, "status": tx_status, "payment_type": p.payment_type, "gross_amount": gross_amount }),
            },
        ).await?;
    }
    Ok(Json(ApiEnvelope::ok((), "Webhook Midtrans diterima")))
}

#[derive(Debug, Deserialize)]
struct XenditPayload {
    id: Option<String>,
    external_id: Option<String>,
    status: Option<String>,
    paid_amount: Option<serde_json::Value>,
    amount: Option<serde_json::Value>,
    payment_channel: Option<String>,
    payment_method: Option<String>,
}

pub async fn handle_native_or_hmac_xendit(
    state: &AppState,
    creds: &WebhookSlotCreds,
    headers: &HeaderMap,
    body: &Bytes,
) -> AppResult<Json<ApiEnvelope<()>>> {
    if let Some(sig) = headers.get("x-craftelist-signature").and_then(|v| v.to_str().ok()) {
        if verify_webhook_signature(&creds.webhook_secret, body, sig).is_err() {
            log_rejected_webhook(state, creds, "XENDIT", "HMAC_VERIFY", "Signature x-craftelist-signature tidak cocok").await;
            return Err(AppError::Unauthorized("Signature webhook tidak cocok".to_owned()));
        }
        return handle_custom_json_settlement(state, creds, "XENDIT", body).await;
    }

    let Some(cb_tok) = headers.get("x-callback-token").and_then(|v| v.to_str().ok()) else {
        log_rejected_webhook(state, creds, "XENDIT", "CALLBACK_TOKEN", "Header x-callback-token hilang").await;
        return Err(AppError::Unauthorized("Header x-callback-token Xendit diperlukan".to_owned()));
    };
    if !verify_token_constant_time(&creds.webhook_secret, cb_tok) {
        log_rejected_webhook(state, creds, "XENDIT", "CALLBACK_TOKEN", "x-callback-token tidak cocok").await;
        return Err(AppError::Unauthorized("Token callback Xendit tidak valid".to_owned()));
    }
    let p: XenditPayload = serde_json::from_slice(body)
        .map_err(|_| AppError::BadRequest("Payload Xendit tidak valid".to_owned()))?;
    let status = p.status.as_deref().unwrap_or("").to_ascii_uppercase();
    if matches!(status.as_str(), "PAID" | "SETTLED" | "SUCCEEDED") {
        let amt_str = p.paid_amount.or(p.amount).map(|v| match v {
            serde_json::Value::String(s) => s,
            other => other.to_string(),
        });
        let amt = amt_str.as_deref().map(|s| parse_pos_dec("amount", s)).transpose()?;
        let ch = p.payment_channel.as_deref().or(p.payment_method.as_deref());
        let idem = format!("webhook:XENDIT:{}", p.id.as_deref().or(p.external_id.as_deref()).unwrap_or("evt"));
        settle_order_from_webhook(
            state, creds,
            WebhookSettleInput {
                provider: "XENDIT", event_type: &status, order_no: p.external_id.as_deref(),
                order_id_opt: None, channel_code: ch,
                provider_ref: p.id.as_deref().or(p.external_id.as_deref()),
                supplied_amount: amt, idem_key: &idem,
                masked_payload: serde_json::json!({ "external_id": p.external_id, "status": status, "channel": ch, "amount": amt_str }),
            },
        ).await?;
    }
    Ok(Json(ApiEnvelope::ok((), "Webhook Xendit diterima")))
}

#[derive(Debug, Deserialize)]
struct EspayPayload {
    rq_datetime: Option<String>,
    order_id: Option<String>,
    password: Option<String>,
    signature: Option<String>,
    amount: Option<String>,
    tx_id: Option<String>,
    product_code: Option<String>,
}

pub async fn espay_webhook(
    State(state): State<AppState>,
    Path((webhook_token, event)): Path<(String, String)>,
    body: Bytes,
) -> AppResult<Json<ApiEnvelope<serde_json::Value>>> {
    let creds = load_webhook_creds(&state, &webhook_token, "ESPAY").await?;
    let evt_up = event.trim().to_ascii_uppercase();
    let mode_tag = if evt_up == "INQUIRY" { "INQUIRY" } else if evt_up == "NOTIFY" { "PAYMENTREPORT" } else {
        return Err(AppError::NotFound("Event webhook Espay tidak dikenali".to_owned()));
    };
    let p: EspayPayload = serde_json::from_slice(body.as_ref())
        .map_err(|_| AppError::BadRequest("Payload Espay JSON tidak valid".to_owned()))?;
    if let Some(ref expected_pw) = creds.callback_password {
        let provided_pw = p.password.as_deref().unwrap_or("");
        if !verify_token_constant_time(expected_pw, provided_pw) {
            log_rejected_webhook(&state, &creds, "ESPAY", mode_tag, "Callback password Espay tidak cocok").await;
            return Err(AppError::Unauthorized("Password callback Espay tidak valid".to_owned()));
        }
    }
    let Some(ref sig_key) = creds.signature_key else {
        return Err(AppError::Unauthorized("Signature Key Espay belum dikonfigurasi".to_owned()));
    };
    let (Some(rq_dt), Some(order_no), Some(sig)) = (p.rq_datetime.as_deref(), p.order_id.as_deref(), p.signature.as_deref()) else {
        log_rejected_webhook(&state, &creds, "ESPAY", mode_tag, "Field signature Espay tidak lengkap").await;
        return Err(AppError::Unauthorized("Field signature Espay wajib diisi".to_owned()));
    };
    let raw = format!("##{sig_key}##{rq_dt}##{order_no}##{mode_tag}##").to_uppercase();
    if !verify_sha256_signature_ct(&raw, sig) {
        log_rejected_webhook(&state, &creds, "ESPAY", mode_tag, "Signature Espay SHA-256 tidak cocok").await;
        return Err(AppError::Unauthorized("Signature Espay tidak valid".to_owned()));
    }
    if mode_tag == "PAYMENTREPORT" {
        let amt = p.amount.as_deref().map(|s| parse_pos_dec("amount", s)).transpose()?;
        let idem = format!("webhook:ESPAY:{}", p.tx_id.as_deref().unwrap_or(order_no));
        settle_order_from_webhook(
            &state, &creds,
            WebhookSettleInput {
                provider: "ESPAY", event_type: mode_tag, order_no: Some(order_no),
                order_id_opt: None, channel_code: p.product_code.as_deref(),
                provider_ref: p.tx_id.as_deref().or(Some(order_no)),
                supplied_amount: amt, idem_key: &idem,
                masked_payload: serde_json::json!({ "order_id": order_no, "event": mode_tag, "product_code": p.product_code, "amount": p.amount }),
            },
        ).await?;
    }
    Ok(Json(ApiEnvelope::ok(serde_json::json!({ "error_code": "0000", "order_id": order_no }), "Callback Espay diterima")))
}

#[derive(Debug, Deserialize)]
struct CustomTenantWebhookPayload {
    order_id: Option<Uuid>,
    order_no: Option<String>,
    status: String,
    amount: Option<String>,
    channel_code: Option<String>,
    provider_ref: Option<String>,
    event_id: Option<String>,
}

pub async fn handle_custom_json_settlement(
    state: &AppState,
    creds: &WebhookSlotCreds,
    provider: &str,
    body: &Bytes,
) -> AppResult<Json<ApiEnvelope<()>>> {
    if let Ok(p) = serde_json::from_slice::<CustomTenantWebhookPayload>(body) {
        if matches!(p.status.trim().to_ascii_uppercase().as_str(), "PAID" | "SETTLED" | "CAPTURED") {
            let amt = p.amount.as_deref().map(|a| parse_pos_dec("amount", a)).transpose()?;
            let idem_ref = p.event_id.or(p.provider_ref.clone()).unwrap_or_else(|| hash_webhook_token(&String::from_utf8_lossy(body)));
            let idem_key = format!("webhook:{provider}:{idem_ref}");
            settle_order_from_webhook(
                state,
                creds,
                WebhookSettleInput {
                    provider,
                    event_type: &p.status,
                    order_no: p.order_no.as_deref(),
                    order_id_opt: p.order_id,
                    channel_code: p.channel_code.as_deref(),
                    provider_ref: p.provider_ref.as_deref().or(Some(&idem_ref)),
                    supplied_amount: amt,
                    idem_key: &idem_key,
                    masked_payload: serde_json::json!({ "order_no": p.order_no, "status": p.status, "channel_code": p.channel_code, "amount": p.amount }),
                },
            )
            .await?;
        }
    }
    Ok(Json(ApiEnvelope::ok((), "Tenant webhook diterima")))
}
