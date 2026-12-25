use std::collections::HashMap;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{TimeZone, Utc};
use craftelist_api::config::AppConfig;
use craftelist_api::security::crypto::{decrypt_secret, encrypt_secret};
use craftelist_api::security::password::{hash_password, verify_password};
use craftelist_api::security::sanitize::sanitize_html;
use craftelist_api::storage::s3::S3Signer;
use uuid::Uuid;

fn valid_env_map() -> HashMap<&'static str, String> {
    let mut m = HashMap::new();
    m.insert("APP_HOST", "127.0.0.1".to_owned());
    m.insert("APP_PORT", "8080".to_owned());
    m.insert(
        "DATABASE_URL",
        "postgres://user:pass@localhost:5432/craftelist_test".to_owned(),
    );
    m.insert("REDIS_URL", "redis://:pass@localhost:6379/0".to_owned());
    m.insert(
        "JWT_SECRET",
        "this_is_a_valid_test_secret_with_more_than_32_bytes".to_owned(),
    );
    m.insert(
        "WEBHOOK_SIGNATURE_SECRET",
        "this_is_a_valid_webhook_secret_with_more_than_32_bytes".to_owned(),
    );
    m.insert("DATA_ENCRYPTION_KEY_BASE64", STANDARD.encode([42u8; 32]));
    m.insert(
        "CORS_ALLOWED_ORIGINS",
        "https://app.craftelist.id".to_owned(),
    );
    m.insert("S3_ENDPOINT", "http://localhost:9010".to_owned());
    m.insert("S3_REGION", "us-east-1".to_owned());
    m.insert("S3_ACCESS_KEY", "test_access_key".to_owned());
    m.insert("S3_SECRET_KEY", "test_secret_key".to_owned());
    m.insert(
        "S3_PUBLIC_MEDIA_BUCKET",
        "craftelist-public-media".to_owned(),
    );
    m.insert("S3_PRIVATE_BUCKET", "craftelist-private-assets".to_owned());
    m.insert("S3_SIGNED_URL_TTL_SECONDS", "300".to_owned());
    m
}

// T01: Fail-fast config loader rejects missing vars, wildcard CORS '*', and TTL > 300s.
#[test]
fn t01_config_fail_fast_and_cors_wildcard_rejection() {
    let ok_map = valid_env_map();
    let cfg = AppConfig::from_lookup(|k| ok_map.get(k).cloned()).expect("valid config");
    assert_eq!(cfg.app_port, 8080);
    assert_eq!(cfg.s3_signed_url_ttl_seconds, 300);

    let mut missing = valid_env_map();
    missing.remove("JWT_SECRET");
    assert!(AppConfig::from_lookup(|k| missing.get(k).cloned()).is_err());

    let mut wildcard_cors = valid_env_map();
    wildcard_cors.insert("CORS_ALLOWED_ORIGINS", "*".to_owned());
    assert!(AppConfig::from_lookup(|k| wildcard_cors.get(k).cloned()).is_err());

    let mut ttl_too_high = valid_env_map();
    ttl_too_high.insert("S3_SIGNED_URL_TTL_SECONDS", "301".to_owned());
    assert!(AppConfig::from_lookup(|k| ttl_too_high.get(k).cloned()).is_err());
}

// T02: ammonia HTML sanitizer strips XSS payloads while keeping safe formatting.
#[test]
fn t02_ammonia_anti_xss() {
    let dirty = r#"<p onclick="alert(1)">Roti <strong>Hangat</strong></p><script>evil()</script><a href="javascript:alert(2)">klik</a>"#;
    let clean = sanitize_html(dirty);
    assert!(!clean.contains("<script"));
    assert!(!clean.contains("onclick"));
    assert!(!clean.contains("javascript:"));
    assert!(clean.contains("<strong>Hangat</strong>"));
}

// T03: Argon2id password hashing + AES-256-GCM roundtrip and tamper rejection.
#[test]
fn t03_argon2id_and_aes_gcm_roundtrip_and_tamper() {
    let hash = hash_password("SecurePass!2026").expect("hash");
    assert!(verify_password("SecurePass!2026", &hash).expect("verify ok"));
    assert!(!verify_password("WrongPass!2026", &hash).expect("verify false"));

    let key = [7u8; 32];
    let enc = encrypt_secret(&key, "xnd_live_secret_token").expect("encrypt");
    let dec = decrypt_secret(&key, &enc).expect("decrypt");
    assert_eq!(dec, "xnd_live_secret_token");

    let mut raw = STANDARD.decode(&enc).expect("b64");
    let last = raw.len() - 1;
    raw[last] ^= 0xFF;
    let tampered = STANDARD.encode(raw);
    assert!(decrypt_secret(&key, &tampered).is_err());
}

// T08: SigV4 presigned URL format + immutable UUID object keys.
#[test]
fn t08_sigv4_presigned_url_and_immutable_keys() {
    let env_map = valid_env_map();
    let cfg = AppConfig::from_lookup(|k| env_map.get(k).cloned()).expect("cfg");
    let signer = S3Signer::from_config(&cfg);
    let tenant_id = Uuid::new_v4();
    let asset_id = Uuid::new_v4();

    let pub_key = S3Signer::build_public_media_key(tenant_id, asset_id, "WebP").expect("pub key");
    assert_eq!(pub_key, format!("public/{tenant_id}/{asset_id}.webp"));

    let priv_key = S3Signer::build_private_asset_key(tenant_id, "payment_proof", asset_id, "png")
        .expect("priv key");
    assert_eq!(
        priv_key,
        format!("private/{tenant_id}/payment_proof/{asset_id}.png")
    );

    let now = Utc
        .with_ymd_and_hms(2026, 12, 19, 8, 0, 0)
        .single()
        .expect("ts");
    let put_url = signer
        .presign_put(&signer.public_media_bucket, &pub_key, 300, now)
        .expect("put url");
    assert!(put_url.starts_with("http://localhost:9010/craftelist-public-media/public/"));
    assert!(put_url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
    assert!(put_url.contains("X-Amz-Expires=300"));
    assert!(put_url.contains("X-Amz-Signature="));

    let get_url = signer
        .presign_get(&signer.private_bucket, &priv_key, 300, now)
        .expect("get url");
    assert!(get_url.starts_with("http://localhost:9010/craftelist-private-assets/private/"));
    assert!(get_url.contains("X-Amz-Signature="));
}

#[test]
fn t09_s3_public_endpoint_and_media_validation() {
    let mut env_map = valid_env_map();
    env_map.insert("S3_ENDPOINT".to_owned(), "http://minio:9000".to_owned());
    env_map.insert(
        "S3_PUBLIC_ENDPOINT".to_owned(),
        "http://localhost:9010".to_owned(),
    );
    let cfg = AppConfig::from_lookup(|k| env_map.get(k).cloned()).expect("cfg");
    let signer = S3Signer::from_config(&cfg);
    assert_eq!(signer.endpoint(), "http://minio:9000");
    assert_eq!(signer.public_endpoint(), "http://localhost:9010");

    let now = Utc
        .with_ymd_and_hms(2026, 12, 26, 1, 0, 0)
        .single()
        .expect("ts");
    let put_url = signer
        .presign_put(&signer.public_media_bucket, "public/a/b.webp", 300, now)
        .expect("put");
    assert!(put_url.starts_with("http://localhost:9010/craftelist-public-media/public/a/b.webp?"));

    let (kind, mime, ext) = craftelist_api::routes::media::validate_public_media_request(
        "product_image",
        "image/jpeg",
        "jpeg",
        Some(1024),
    )
    .expect("valid jpeg");
    assert_eq!(kind, "PRODUCT_IMAGE");
    assert_eq!(mime, "image/jpeg");
    assert_eq!(ext, "jpg");

    assert!(craftelist_api::routes::media::validate_public_media_request(
        "UNKNOWN",
        "image/png",
        "png",
        Some(1024),
    )
    .is_err());
    assert!(craftelist_api::routes::media::validate_public_media_request(
        "PRODUCT_IMAGE",
        "image/svg+xml",
        "svg",
        Some(1024),
    )
    .is_err());
    assert!(craftelist_api::routes::media::validate_public_media_request(
        "PRODUCT_IMAGE",
        "image/png",
        "jpg",
        Some(1024),
    )
    .is_err());
    assert!(craftelist_api::routes::media::validate_public_media_request(
        "PRODUCT_IMAGE",
        "image/png",
        "png",
        Some(6 * 1024 * 1024),
    )
    .is_err());
}
