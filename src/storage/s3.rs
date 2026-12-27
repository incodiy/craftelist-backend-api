use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{AppConfig, MAX_SIGNED_URL_TTL_SECONDS};
use crate::error::{AppError, AppResult};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct S3Signer {
    endpoint: String,
    public_endpoint: String,
    region: String,
    access_key: String,
    secret_key: String,
    pub public_media_bucket: String,
    pub private_bucket: String,
    pub signed_url_ttl_seconds: u64,
}

impl S3Signer {
    pub fn from_config(config: &AppConfig) -> Self {
        Self {
            endpoint: config.s3_endpoint.trim_end_matches('/').to_owned(),
            public_endpoint: config.s3_public_endpoint.trim_end_matches('/').to_owned(),
            region: config.s3_region.clone(),
            access_key: config.s3_access_key.clone(),
            secret_key: config.s3_secret_key.clone(),
            public_media_bucket: config.s3_public_media_bucket.clone(),
            private_bucket: config.s3_private_bucket.clone(),
            signed_url_ttl_seconds: config
                .s3_signed_url_ttl_seconds
                .min(MAX_SIGNED_URL_TTL_SECONDS),
        }
    }

    pub fn build_public_media_key(tenant_id: Uuid, asset_id: Uuid, ext: &str) -> AppResult<String> {
        let clean_ext = sanitize_ext(ext)?;
        Ok(format!("public/{tenant_id}/{asset_id}.{clean_ext}"))
    }

    pub fn build_private_asset_key(
        tenant_id: Uuid,
        kind: &str,
        asset_id: Uuid,
        ext: &str,
    ) -> AppResult<String> {
        let clean_kind = sanitize_segment(kind)?;
        let clean_ext = sanitize_ext(ext)?;
        Ok(format!(
            "private/{tenant_id}/{clean_kind}/{asset_id}.{clean_ext}"
        ))
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn public_endpoint(&self) -> &str {
        &self.public_endpoint
    }

    pub fn presign_put(
        &self,
        bucket: &str,
        object_key: &str,
        ttl_seconds: u64,
        now: DateTime<Utc>,
    ) -> AppResult<String> {
        self.presign("PUT", bucket, object_key, ttl_seconds, now)
    }

    pub fn presign_get(
        &self,
        bucket: &str,
        object_key: &str,
        ttl_seconds: u64,
        now: DateTime<Utc>,
    ) -> AppResult<String> {
        self.presign("GET", bucket, object_key, ttl_seconds, now)
    }

    /// Uploads raw bytes server-side to internal S3/MinIO endpoint via AWS SigV4.
    pub async fn put_object_bytes(
        &self,
        bucket: &str,
        object_key: &str,
        content_type: &str,
        body: &[u8],
    ) -> AppResult<()> {
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let credential_scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let host = extract_host(&self.endpoint)?;
        let canonical_uri = format!("/{bucket}/{}", object_key.trim_start_matches('/'));
        let payload_hash = hex::encode(Sha256::digest(body));

        let canonical_headers =
            format!("content-type:{content_type}\nhost:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
        let signed_headers = "content-type;host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "PUT\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let req_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{req_hash}");
        let signing_key = derive_signing_key(&self.secret_key, &date_stamp, &self.region)?;
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);
        let auth_header = format!(
            "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.access_key
        );

        let url = format!("{}{canonical_uri}", self.endpoint);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|e| AppError::Internal(format!("s3 client init failed: {e}")))?;
        let resp = client
            .put(&url)
            .header("content-type", content_type)
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", amz_date)
            .header("authorization", auth_header)
            .body(body.to_vec())
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("s3 upload failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::Internal(format!(
                "s3 upload rejected with status {}",
                resp.status()
            )));
        }
        Ok(())
    }

    fn presign(
        &self,
        method: &str,
        bucket: &str,
        object_key: &str,
        ttl_seconds: u64,
        now: DateTime<Utc>,
    ) -> AppResult<String> {
        let ttl = ttl_seconds.clamp(1, MAX_SIGNED_URL_TTL_SECONDS);
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let credential_scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
        let credential = format!("{}/{credential_scope}", self.access_key);
        let host = extract_host(&self.public_endpoint)?;
        let canonical_uri = format!("/{bucket}/{}", object_key.trim_start_matches('/'));

        let canonical_query = [
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
            ("X-Amz-Credential", pct_encode(&credential)),
            ("X-Amz-Date", amz_date.clone()),
            ("X-Amz-Expires", ttl.to_string()),
            ("X-Amz-SignedHeaders", "host".to_owned()),
        ]
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD"
        );
        let req_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{req_hash}");

        let signing_key = derive_signing_key(&self.secret_key, &date_stamp, &self.region)?;
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);

        Ok(format!(
            "{}{canonical_uri}?{canonical_query}&X-Amz-Signature={signature}",
            self.public_endpoint
        ))
    }
}

fn derive_signing_key(secret: &str, date_stamp: &str, region: &str) -> AppResult<Vec<u8>> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date_stamp.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, b"s3")?;
    hmac_sha256(&k_service, b"aws4_request")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> AppResult<Vec<u8>> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|e| AppError::Internal(format!("hmac init error: {e}")))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn extract_host(endpoint: &str) -> AppResult<String> {
    let without_scheme = endpoint
        .strip_prefix("https://")
        .or_else(|| endpoint.strip_prefix("http://"))
        .unwrap_or(endpoint);
    let host = without_scheme
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Internal("invalid S3_ENDPOINT host".to_owned()))?;
    Ok(host.to_owned())
}

fn sanitize_ext(ext: &str) -> AppResult<String> {
    let clean = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if clean.is_empty() || clean.len() > 10 || !clean.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(AppError::validation("ext", "Ekstensi file tidak valid"));
    }
    Ok(clean)
}

fn sanitize_segment(seg: &str) -> AppResult<String> {
    let clean = seg.trim().to_ascii_lowercase();
    if clean.is_empty()
        || clean.len() > 40
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AppError::validation("kind", "Kategori dokumen tidak valid"));
    }
    Ok(clean)
}

fn pct_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}
