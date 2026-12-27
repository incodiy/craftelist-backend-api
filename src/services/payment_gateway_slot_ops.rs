use craftelist_core::{default_channel_rules, validate_provider_key_prefix};
use rust_decimal::Decimal;
use serde::Deserialize;
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::security::crypto::encrypt_secret;
use crate::services::payment_gateway_service::{
    generate_webhook_token_pair, insert_gateway_audit, map_gateway_db_err, mask_secret_hint,
    parse_fee_bearer, parse_fee_mode, parse_nonneg_dec, validate_checkout_mode,
    validate_gateway_secret,
};

#[derive(Debug, Deserialize)]
pub struct ChannelRuleInput {
    pub channel_code: String,
    pub is_enabled: bool,
    pub fee_mode: String,
    pub flat_fee_amount: String,
    pub percent_fee_rate: String,
    pub include_ppn: bool,
    #[serde(default)]
    pub payment_method_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct SaveGatewaySlotRequest {
    pub is_enabled: bool,
    #[serde(default)]
    pub set_as_primary: Option<bool>,
    #[serde(default)]
    pub checkout_mode: Option<String>,
    #[serde(default)]
    pub merchant_id: Option<String>,
    #[serde(default)]
    pub public_client_key: Option<String>,
    /// Write-only secrets: leave None/empty to preserve existing ciphertext (anti-silent-reset).
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub webhook_secret: Option<String>,
    #[serde(default)]
    pub signature_key: Option<String>,
    #[serde(default)]
    pub callback_password: Option<String>,
    #[serde(default)]
    pub fee_bearer: Option<String>,
    #[serde(default)]
    pub fee_split_merchant_pct: Option<String>,
    #[serde(default)]
    pub fee_tax_rate_percent: Option<String>,
    #[serde(default)]
    pub expiry_minutes: Option<i32>,
    #[serde(default)]
    pub auto_confirm_order: Option<bool>,
    #[serde(default)]
    pub channels: Option<Vec<ChannelRuleInput>>,
}

fn clean_opt_secret(
    raw: &Option<String>,
    field: &'static str,
    provider: &str,
    env: &str,
    check_prefix: bool,
) -> AppResult<Option<String>> {
    let Some(val) = raw.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if check_prefix {
        validate_provider_key_prefix(provider, env, field, val)
            .map_err(|msg| AppError::validation(field, msg))?;
    }
    Ok(Some(validate_gateway_secret(field, val)?))
}

#[allow(clippy::too_many_arguments)]
pub async fn save_gateway_slot_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    enc_key: &[u8; 32],
    tenant_id: Uuid,
    actor_id: Uuid,
    provider: &str,
    environment: &str,
    req: &SaveGatewaySlotRequest,
) -> AppResult<(Uuid, Option<String>, i32)> {
    if let Some(ref ck) = req.public_client_key {
        validate_provider_key_prefix(provider, environment, "client_key", ck)
            .map_err(|msg| AppError::validation("public_client_key", msg))?;
    }
    let clean_api = clean_opt_secret(&req.api_key, "api_key", provider, environment, true)?;
    let clean_wh = clean_opt_secret(&req.webhook_secret, "webhook_secret", provider, environment, false)?;
    let clean_sig = clean_opt_secret(&req.signature_key, "signature_key", provider, environment, false)?;
    let clean_cb = clean_opt_secret(&req.callback_password, "callback_password", provider, environment, false)?;

    // For Midtrans native SHA-512 verification without exposing encrypted_api_key to webhook role.
    let effective_wh = match (provider, &clean_wh, &clean_api) {
        ("MIDTRANS", None, Some(sk)) => Some(sk.clone()),
        _ => clean_wh,
    };

    let checkout_mode = match req.checkout_mode.as_deref() {
        Some(m) if !m.trim().is_empty() => Some(validate_checkout_mode(m)?),
        _ => None,
    };
    let fee_bearer = match req.fee_bearer.as_deref() {
        Some(b) if !b.trim().is_empty() => Some(parse_fee_bearer(b)?.0),
        _ => None,
    };
    let split_pct = req
        .fee_split_merchant_pct
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| parse_nonneg_dec("fee_split_merchant_pct", s))
        .transpose()?;
    if let Some(sp) = split_pct {
        if sp > Decimal::from(100) {
            return Err(AppError::validation("fee_split_merchant_pct", "Persentase split maksimal 100%"));
        }
    }
    let tax_pct = req
        .fee_tax_rate_percent
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| parse_nonneg_dec("fee_tax_rate_percent", s))
        .transpose()?;
    if let Some(tp) = tax_pct {
        if tp > Decimal::from(50) {
            return Err(AppError::validation("fee_tax_rate_percent", "Tarif pajak fee maksimal 50%"));
        }
    }
    if let Some(exp) = req.expiry_minutes {
        if !(15..=10080).contains(&exp) {
            return Err(AppError::validation("expiry_minutes", "Kedaluwarsa wajib 15–10.080 menit (7 hari)"));
        }
    }

    let existing: Option<(Uuid, i32)> = sqlx::query_as(
        "SELECT id, key_version FROM tenant_payment_gateway_configs
         WHERE tenant_id = $1 AND provider = $2::payment_gateway_provider
           AND environment = $3::gateway_environment
         FOR UPDATE",
    )
    .bind(tenant_id)
    .bind(provider)
    .bind(environment)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_gateway_db_err)?;

    let enc = |opt: &Option<String>| {
        opt.as_deref()
            .map(|s| encrypt_secret(enc_key, s).map(String::into_bytes))
            .transpose()
    };
    let enc_api = enc(&clean_api)?;
    let enc_wh = enc(&effective_wh)?;
    let enc_sig = enc(&clean_sig)?;
    let enc_cb = enc(&clean_cb)?;

    let api_hint = clean_api.as_deref().map(mask_secret_hint);
    let wh_hint = effective_wh.as_deref().map(mask_secret_hint);
    let sig_hint = clean_sig.as_deref().map(mask_secret_hint);
    let cb_hint = clean_cb.as_deref().map(mask_secret_hint);

    let merchant_id = req.merchant_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let public_client_key = req.public_client_key.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);

    let set_primary = req.set_as_primary.unwrap_or(false) && req.is_enabled;
    if set_primary {
        sqlx::query(
            "UPDATE tenant_payment_gateway_configs SET is_active_primary = FALSE, updated_at = NOW()
             WHERE tenant_id = $1 AND is_active_primary = TRUE",
        )
        .bind(tenant_id)
        .execute(&mut **tx)
        .await
        .map_err(map_gateway_db_err)?;
    }

    let (cfg_id, plain_token_once, key_version) = if let Some((eid, _)) = existing {
        let (nkv,): (i32,) = sqlx::query_as(
            "UPDATE tenant_payment_gateway_configs SET
                is_enabled = $2,
                is_active_primary = CASE WHEN $3::boolean THEN TRUE WHEN $2 = FALSE THEN FALSE ELSE is_active_primary END,
                checkout_mode = COALESCE($4::gateway_checkout_mode, checkout_mode),
                merchant_id = COALESCE($5, merchant_id),
                public_client_key = COALESCE($6, public_client_key),
                encrypted_api_key = COALESCE($7, encrypted_api_key),
                encrypted_webhook_secret = COALESCE($8, encrypted_webhook_secret),
                encrypted_signature_key = COALESCE($9, encrypted_signature_key),
                encrypted_callback_password = COALESCE($10, encrypted_callback_password),
                api_key_hint = COALESCE($11, api_key_hint),
                webhook_secret_hint = COALESCE($12, webhook_secret_hint),
                signature_key_hint = COALESCE($13, signature_key_hint),
                callback_password_hint = COALESCE($14, callback_password_hint),
                fee_bearer = COALESCE($15::gateway_fee_bearer, fee_bearer),
                fee_split_merchant_pct = COALESCE($16, fee_split_merchant_pct),
                fee_tax_rate_percent = COALESCE($17, fee_tax_rate_percent),
                expiry_minutes = COALESCE($18, expiry_minutes),
                auto_confirm_order = COALESCE($19, auto_confirm_order),
                key_version = CASE WHEN ($7 IS NOT NULL OR $8 IS NOT NULL OR $9 IS NOT NULL OR $10 IS NOT NULL) THEN key_version + 1 ELSE key_version END,
                deleted_at = NULL,
                updated_at = NOW()
             WHERE id = $1 AND tenant_id = $20
             RETURNING key_version",
        )
        .bind(eid).bind(req.is_enabled).bind(set_primary).bind(&checkout_mode)
        .bind(&merchant_id).bind(&public_client_key).bind(&enc_api).bind(&enc_wh)
        .bind(&enc_sig).bind(&enc_cb).bind(&api_hint).bind(&wh_hint)
        .bind(&sig_hint).bind(&cb_hint).bind(&fee_bearer).bind(split_pct)
        .bind(tax_pct).bind(req.expiry_minutes).bind(req.auto_confirm_order)
        .bind(tenant_id)
        .fetch_one(&mut **tx).await.map_err(map_gateway_db_err)?;
        (eid, None, nkv)
    } else {
        let new_id = Uuid::now_v7();
        let (plain, token_hash) = generate_webhook_token_pair();
        sqlx::query(
            "INSERT INTO tenant_payment_gateway_configs
               (id, tenant_id, provider, environment, is_enabled, is_active_primary, webhook_token_hash,
                checkout_mode, merchant_id, public_client_key,
                encrypted_api_key, encrypted_webhook_secret, encrypted_signature_key, encrypted_callback_password,
                api_key_hint, webhook_secret_hint, signature_key_hint, callback_password_hint,
                fee_bearer, fee_split_merchant_pct, fee_tax_rate_percent, expiry_minutes, auto_confirm_order,
                key_nonce, key_version)
             VALUES ($1, $2, $3::payment_gateway_provider, $4::gateway_environment, $5, $6, $7,
                     COALESCE($8::gateway_checkout_mode, 'HOSTED'::gateway_checkout_mode), $9, $10,
                     $11, $12, $13, $14, $15, $16, $17, $18,
                     COALESCE($19::gateway_fee_bearer, 'CUSTOMER'::gateway_fee_bearer),
                     COALESCE($20, 50.00), COALESCE($21, 11.00), COALESCE($22, 1440), COALESCE($23, FALSE),
                     $24, 1)",
        )
        .bind(new_id).bind(tenant_id).bind(provider).bind(environment)
        .bind(req.is_enabled).bind(set_primary).bind(&token_hash)
        .bind(&checkout_mode).bind(&merchant_id).bind(&public_client_key)
        .bind(&enc_api).bind(&enc_wh).bind(&enc_sig).bind(&enc_cb)
        .bind(&api_hint).bind(&wh_hint).bind(&sig_hint).bind(&cb_hint)
        .bind(&fee_bearer).bind(split_pct).bind(tax_pct).bind(req.expiry_minutes)
        .bind(req.auto_confirm_order).bind(b"embedded_v1".as_slice())
        .execute(&mut **tx).await.map_err(map_gateway_db_err)?;
        (new_id, Some(plain), 1)
    };

    if let Some(ref channels) = req.channels {
        upsert_channels_in_tx(tx, tenant_id, cfg_id, provider, channels).await?;
    }

    insert_gateway_audit(
        tx,
        tenant_id,
        actor_id,
        "GATEWAY_SLOT_UPSERT",
        cfg_id,
        serde_json::json!({
            "provider": provider,
            "environment": environment,
            "is_enabled": req.is_enabled,
            "is_active_primary": set_primary,
            "key_version": key_version,
        }),
    )
    .await?;

    Ok((cfg_id, plain_token_once, key_version))
}

async fn upsert_channels_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    cfg_id: Uuid,
    provider: &str,
    channels: &[ChannelRuleInput],
) -> AppResult<()> {
    let defaults = default_channel_rules(provider);
    for ch in channels {
        let code = ch.channel_code.trim().to_ascii_uppercase();
        let Some(def) = defaults.iter().find(|d| d.channel_code == code) else {
            return Err(AppError::validation(
                "channels",
                format!("Kanal '{code}' tidak dikenali untuk provider {provider}"),
            ));
        };
        let (mode_str, _) = parse_fee_mode(&ch.fee_mode)?;
        let flat = parse_nonneg_dec("flat_fee_amount", &ch.flat_fee_amount)?;
        let pct = parse_nonneg_dec("percent_fee_rate", &ch.percent_fee_rate)?;
        if pct >= Decimal::from(50) {
            return Err(AppError::validation("percent_fee_rate", "Persentase biaya maksimal < 50%"));
        }
        sqlx::query(
            "INSERT INTO tenant_gateway_channel_configs
               (id, tenant_id, gateway_config_id, channel_code, label, category, is_enabled,
                fee_mode, flat_fee_amount, percent_fee_rate, include_ppn, payment_method_id, sort_order)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::gateway_fee_calc_mode, $9, $10, $11, $12, $13)
             ON CONFLICT (gateway_config_id, channel_code) DO UPDATE SET
                is_enabled = EXCLUDED.is_enabled,
                fee_mode = EXCLUDED.fee_mode,
                flat_fee_amount = EXCLUDED.flat_fee_amount,
                percent_fee_rate = EXCLUDED.percent_fee_rate,
                include_ppn = EXCLUDED.include_ppn,
                payment_method_id = COALESCE(EXCLUDED.payment_method_id, tenant_gateway_channel_configs.payment_method_id),
                updated_at = NOW()",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(cfg_id).bind(&code)
        .bind(&def.label).bind(&def.category).bind(ch.is_enabled).bind(&mode_str)
        .bind(flat).bind(pct).bind(ch.include_ppn).bind(ch.payment_method_id).bind(def.sort_order)
        .execute(&mut **tx).await.map_err(map_gateway_db_err)?;
    }
    Ok(())
}

pub async fn reset_slot_fees_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    tenant_id: Uuid,
    cfg_id: Uuid,
    provider: &str,
) -> AppResult<()> {
    for def in default_channel_rules(provider) {
        let mode_str = match def.fee_mode {
            craftelist_core::FeeCalcMode::Flat => "FLAT",
            craftelist_core::FeeCalcMode::Percent => "PERCENT",
            craftelist_core::FeeCalcMode::Mixed => "MIXED",
        };
        sqlx::query(
            "INSERT INTO tenant_gateway_channel_configs
               (id, tenant_id, gateway_config_id, channel_code, label, category, is_enabled,
                fee_mode, flat_fee_amount, percent_fee_rate, include_ppn, sort_order)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::gateway_fee_calc_mode, $9, $10, $11, $12)
             ON CONFLICT (gateway_config_id, channel_code) DO UPDATE SET
                fee_mode = EXCLUDED.fee_mode,
                flat_fee_amount = EXCLUDED.flat_fee_amount,
                percent_fee_rate = EXCLUDED.percent_fee_rate,
                include_ppn = EXCLUDED.include_ppn,
                updated_at = NOW()",
        )
        .bind(Uuid::now_v7()).bind(tenant_id).bind(cfg_id).bind(&def.channel_code)
        .bind(&def.label).bind(&def.category).bind(def.default_enabled).bind(mode_str)
        .bind(def.flat_fee_amount).bind(def.percent_fee_rate).bind(def.include_ppn).bind(def.sort_order)
        .execute(&mut **tx).await.map_err(map_gateway_db_err)?;
    }
    Ok(())
}
