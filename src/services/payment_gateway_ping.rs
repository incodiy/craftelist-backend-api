use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::Utc;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::AppResult;

#[derive(Debug, Clone, Serialize)]
pub struct ConnectionPingResult {
    pub success: bool,
    pub status: &'static str,
    pub http_status: i32,
    pub latency_ms: i32,
    pub message: String,
    pub endpoint_checked: String,
}

/// Executes an allowlisted, zero-SSRF outbound health ping against official provider endpoints.
pub async fn ping_provider_credentials(
    provider: &str,
    environment: &str,
    merchant_id: Option<&str>,
    api_key: Option<&str>,
    signature_key: Option<&str>,
) -> AppResult<ConnectionPingResult> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("CraftelistGatewayProbe/1.0")
        .build()
        .map_err(|e| crate::error::AppError::Internal(format!("ping client init error: {e}")))?;

    let is_prod = environment.eq_ignore_ascii_case("PRODUCTION");
    let start = Instant::now();

    let (endpoint, res) = match provider {
        "MIDTRANS" => {
            let Some(sk) = api_key.filter(|s| !s.trim().is_empty()) else {
                return Ok(ConnectionPingResult {
                    success: false,
                    status: "MISSING_KEY",
                    http_status: 0,
                    latency_ms: 0,
                    message: "Server Key Midtrans belum tersimpan pada slot ini.".to_owned(),
                    endpoint_checked: String::new(),
                });
            };
            let base = if is_prod {
                "https://api.midtrans.com/v2"
            } else {
                "https://api.sandbox.midtrans.com/v2"
            };
            let url = format!("{base}/CRAFTELIST-PING-{}/status", Utc::now().timestamp());
            let auth = STANDARD.encode(format!("{sk}:"));
            let r = client
                .get(&url)
                .header("Authorization", format!("Basic {auth}"))
                .header("Accept", "application/json")
                .send()
                .await;
            (url, r)
        }
        "XENDIT" => {
            let Some(sk) = api_key.filter(|s| !s.trim().is_empty()) else {
                return Ok(ConnectionPingResult {
                    success: false,
                    status: "MISSING_KEY",
                    http_status: 0,
                    latency_ms: 0,
                    message: "Secret API Key Xendit belum tersimpan pada slot ini.".to_owned(),
                    endpoint_checked: String::new(),
                });
            };
            let url = "https://api.xendit.co/v2/invoices?limit=1".to_owned();
            let auth = STANDARD.encode(format!("{sk}:"));
            let r = client
                .get(&url)
                .header("Authorization", format!("Basic {auth}"))
                .header("Accept", "application/json")
                .send()
                .await;
            (url, r)
        }
        "ESPAY" => {
            let Some(comm) = merchant_id.filter(|s| !s.trim().is_empty()) else {
                return Ok(ConnectionPingResult {
                    success: false,
                    status: "MISSING_KEY",
                    http_status: 0,
                    latency_ms: 0,
                    message: "Merchant Code (comm_code) Espay belum tersimpan pada slot ini.".to_owned(),
                    endpoint_checked: String::new(),
                });
            };
            let Some(sig_k) = signature_key.filter(|s| !s.trim().is_empty()) else {
                return Ok(ConnectionPingResult {
                    success: false,
                    status: "MISSING_KEY",
                    http_status: 0,
                    latency_ms: 0,
                    message: "Signature Key Espay belum tersimpan pada slot ini.".to_owned(),
                    endpoint_checked: String::new(),
                });
            };
            let base = if is_prod {
                "https://api.espay.id/rest/merchant/merchantinfo"
            } else {
                "https://sandbox-api.espay.id/rest/merchant/merchantinfo"
            };
            let uuid_val = uuid::Uuid::now_v7().to_string();
            let rq_dt = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
            let sig_raw = format!("##{sig_k}##{rq_dt}##{comm}##MERCHANTINFO##").to_uppercase();
            let signature = hex::encode(Sha256::digest(sig_raw.as_bytes())).to_uppercase();
            let r = client
                .post(base)
                .form(&[
                    ("key", api_key.unwrap_or("")),
                    ("uuid", &uuid_val),
                    ("rq_datetime", &rq_dt),
                    ("comm_code", comm),
                    ("signature", &signature),
                ])
                .send()
                .await;
            (base.to_owned(), r)
        }
        _ => {
            return Ok(ConnectionPingResult {
                success: false,
                status: "INVALID_PROVIDER",
                http_status: 0,
                latency_ms: 0,
                message: "Provider tidak dikenali.".to_owned(),
                endpoint_checked: String::new(),
            });
        }
    };

    let latency_ms = start.elapsed().as_millis().min(i32::MAX as u128) as i32;
    match res {
        Ok(resp) => {
            let code = resp.status().as_u16() as i32;
            let body_txt = resp.text().await.unwrap_or_default();
            let (success, status, message) = match provider {
                "MIDTRANS" => {
                    if code == 401 {
                        (false, "UNAUTHORIZED", "Server Key Midtrans ditolak (HTTP 401).".to_owned())
                    } else if code == 200 || code == 404 || body_txt.contains("404") {
                        (true, "OK", "Koneksi & autentikasi Server Key Midtrans berhasil diverifikasi.".to_owned())
                    } else {
                        (false, "FAILED", format!("Midtrans mengembalikan status HTTP {code}."))
                    }
                }
                "XENDIT" => {
                    if code == 401 {
                        (false, "UNAUTHORIZED", "Secret API Key Xendit ditolak (HTTP 401).".to_owned())
                    } else if code == 200 {
                        (true, "OK", "Koneksi & autentikasi Secret API Key Xendit berhasil diverifikasi.".to_owned())
                    } else if code == 403 {
                        (true, "LIMITED", "API Key Xendit valid, namun izin baca Invoice terbatas (HTTP 403).".to_owned())
                    } else {
                        (false, "FAILED", format!("Xendit mengembalikan status HTTP {code}."))
                    }
                }
                "ESPAY" => {
                    if code == 200 && (body_txt.contains("\"error_code\":\"0000\"") || body_txt.contains("0000")) {
                        (true, "OK", "Koneksi & signature Espay berhasil diverifikasi.".to_owned())
                    } else if code == 401 || code == 403 {
                        (false, "UNAUTHORIZED", format!("Kredensial Espay ditolak (HTTP {code})."))
                    } else {
                        (false, "FAILED", format!("Espay merespon HTTP {code}; periksa Comm Code, API Key, dan Signature Key."))
                    }
                }
                _ => (false, "FAILED", "Gagal mengecek koneksi.".to_owned()),
            };
            Ok(ConnectionPingResult {
                success,
                status,
                http_status: code,
                latency_ms,
                message,
                endpoint_checked: endpoint,
            })
        }
        Err(_) => Ok(ConnectionPingResult {
            success: false,
            status: "NETWORK_ERROR",
            http_status: 0,
            latency_ms,
            message: format!("Gagal menghubungi server {provider} (timeout / koneksi keluar dibatasi)."),
            endpoint_checked: endpoint,
        }),
    }
}
