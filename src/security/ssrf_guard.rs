use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::Url;

use crate::error::{AppError, AppResult};

pub const MAX_INGEST_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_INGEST_REDIRECTS: usize = 3;
pub const INGEST_TIMEOUT: Duration = Duration::from_secs(10);

pub const VALID_PUBLIC_MEDIA_KINDS: &[&str] = &[
    "PRODUCT_IMAGE",
    "TENANT_LOGO",
    "STATIC_QRIS",
    "STOREFRONT_BANNER",
    "BRAND_VIDEO",
    "BRAND_AUDIO",
    "BRAND_DOCUMENT",
    "VECTOR_SVG",
];

/// Shared DRY whitelist validator for public media kinds, MIME types, and extensions.
pub fn validate_public_kind_mime_ext(
    media_kind: &str,
    mime_type: &str,
    ext: &str,
) -> AppResult<(String, String, String)> {
    let kind = media_kind.trim().to_ascii_uppercase();
    if !VALID_PUBLIC_MEDIA_KINDS.contains(&kind.as_str()) {
        return Err(AppError::validation(
            "media_kind",
            "media_kind tidak valid",
        ));
    }
    let mime = mime_type.trim().to_ascii_lowercase();
    let expected_ext = match kind.as_str() {
        "PRODUCT_IMAGE" | "TENANT_LOGO" | "STATIC_QRIS" | "STOREFRONT_BANNER" => match mime.as_str() {
            "image/jpeg" | "image/jpg" => "jpg",
            "image/png" => "png",
            "image/webp" => "webp",
            _ => {
                return Err(AppError::validation(
                    "mime_type",
                    "Format gambar harus JPEG, PNG, atau WebP",
                ))
            }
        },
        "VECTOR_SVG" => match mime.as_str() {
            "image/svg+xml" => "svg",
            _ => {
                return Err(AppError::validation(
                    "mime_type",
                    "Format vektor harus SVG (image/svg+xml)",
                ))
            }
        },
        "BRAND_VIDEO" => match mime.as_str() {
            "video/mp4" => "mp4",
            "video/webm" => "webm",
            _ => {
                return Err(AppError::validation(
                    "mime_type",
                    "Format video harus MP4 atau WebM",
                ))
            }
        },
        "BRAND_AUDIO" => match mime.as_str() {
            "audio/mpeg" | "audio/mp3" => "mp3",
            "audio/wav" | "audio/x-wav" => "wav",
            "audio/ogg" => "ogg",
            _ => {
                return Err(AppError::validation(
                    "mime_type",
                    "Format audio harus MP3, WAV, atau OGG",
                ))
            }
        },
        "BRAND_DOCUMENT" => match mime.as_str() {
            "application/pdf" => "pdf",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
            _ => {
                return Err(AppError::validation(
                    "mime_type",
                    "Format dokumen harus PDF atau DOCX",
                ))
            }
        },
        _ => unreachable!(),
    };
    let clean_ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    let ext_matches = clean_ext == expected_ext || (expected_ext == "jpg" && clean_ext == "jpeg");
    if !ext_matches {
        return Err(AppError::validation(
            "ext",
            "Ekstensi file tidak sesuai dengan format media",
        ));
    }
    let normalized_mime = match mime.as_str() {
        "image/jpg" => "image/jpeg",
        "audio/mp3" => "audio/mpeg",
        "audio/x-wav" => "audio/wav",
        other => other,
    };
    Ok((kind, normalized_mime.to_owned(), expected_ext.to_owned()))
}

/// Strictly validates a remote URL before DNS resolution and outbound fetch (anti-SSRF).
pub fn parse_and_validate_remote_url(raw: &str) -> AppResult<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(AppError::validation("url", "URL tidak valid atau terlalu panjang"));
    }
    let url = Url::parse(trimmed)
        .map_err(|_| AppError::validation("url", "Format URL tidak valid"))?;

    let scheme = url.scheme();
    if scheme != "https" && scheme != "http" {
        return Err(AppError::validation(
            "url",
            "Hanya protokol http:// atau https:// yang diizinkan",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AppError::validation(
            "url",
            "URL tidak boleh mengandung kredensial user:password",
        ));
    }
    if let Some(port) = url.port() {
        if port != 80 && port != 443 {
            return Err(AppError::validation(
                "url",
                "Hanya port standar 80 atau 443 yang diizinkan",
            ));
        }
    }
    let host = url
        .host_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| AppError::validation("url", "Hostname URL kosong"))?;

    let lower = host.to_ascii_lowercase();
    let loopback_name = ["local", "host"].concat();
    if lower == loopback_name
        || lower.ends_with(&format!(".{loopback_name}"))
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower == "metadata.google.internal"
    {
        return Err(AppError::validation(
            "url",
            "Akses ke host lokal atau jaringan internal diblokir (SSRF Guard)",
        ));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if !is_public_global_ip(ip) {
            return Err(AppError::validation(
                "url",
                "Alamat IP privat, loopback, atau metadata diblokir (SSRF Guard)",
            ));
        }
    }
    Ok(url)
}

/// Returns true only when `ip` is strictly globally routable (blocks RFC1918, loopback, metadata, etc.).
pub fn is_public_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_public_ipv4(mapped);
            }
            is_public_ipv6(v6)
        }
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _d] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let segs = ip.segments();
    let is_unique_local = (segs[0] & 0xfe00) == 0xfc00;
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_site_local = (segs[0] & 0xffc0) == 0xfec0;
    let is_doc = segs[0] == 0x2001 && segs[1] == 0x0db8;
    !(is_unique_local || is_link_local || is_site_local || is_doc)
}

/// Resolves DNS and ensures EVERY returned IP is strictly public; returns first address for pinning.
pub async fn resolve_and_pin_public_addr(url: &Url) -> AppResult<(String, SocketAddr)> {
    let host = url
        .host_str()
        .ok_or_else(|| AppError::validation("url", "Hostname URL kosong"))?
        .trim_matches(['[', ']'])
        .to_owned();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| AppError::validation("url", "Port URL tidak valid"))?;

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| AppError::validation("url", "Hostname tidak dapat di-resolve"))?
        .collect();

    if addrs.is_empty() {
        return Err(AppError::validation(
            "url",
            "Hostname tidak memiliki alamat IP publik",
        ));
    }
    for addr in &addrs {
        if !is_public_global_ip(addr.ip()) {
            return Err(AppError::validation(
                "url",
                "DNS mengarah ke alamat IP privat/internal yang diblokir (SSRF Guard)",
            ));
        }
    }
    Ok((host, addrs[0]))
}

/// Verifies file contents via magic bytes (never trusts client/server Content-Type blindly).
pub fn detect_magic_mime(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some(("image/jpeg", "jpg"));
    }
    if bytes.len() >= 8 && bytes[0..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some(("image/png", "png"));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("image/webp", "webp"));
    }
    if bytes.len() >= 5 && &bytes[0..5] == b"%PDF-" {
        return Some(("application/pdf", "pdf"));
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return Some(("video/mp4", "mp4"));
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return Some(("video/webm", "webm"));
    }
    if bytes.len() >= 3
        && (&bytes[0..3] == b"ID3" || (bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0))
    {
        return Some(("audio/mpeg", "mp3"));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Some(("audio/wav", "wav"));
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"OggS" {
        return Some(("audio/ogg", "ogg"));
    }
    if bytes.len() >= 4
        && bytes[0..4] == [0x50, 0x4B, 0x03, 0x04]
        && bytes.windows(5).any(|w| w == b"word/")
    {
        return Some((
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "docx",
        ));
    }
    if looks_like_svg(bytes) {
        return Some(("image/svg+xml", "svg"));
    }
    None
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head_len = bytes.len().min(512);
    let Ok(s) = std::str::from_utf8(&bytes[..head_len]) else {
        return false;
    };
    let lower = s.trim_start_matches('\u{feff}').trim_start().to_ascii_lowercase();
    lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg"))
}

/// Strips active/XSS vectors from SVG text and rejects non-SVG or XXE payloads.
pub fn sanitize_svg_bytes(bytes: &[u8]) -> AppResult<Vec<u8>> {
    let raw = std::str::from_utf8(bytes)
        .map_err(|_| AppError::validation("file", "File SVG wajib berupa teks UTF-8 valid"))?;
    let mut clean = raw.trim_start_matches('\u{feff}').to_owned();
    let lower_orig = clean.to_ascii_lowercase();
    if lower_orig.contains("<!doctype") || lower_orig.contains("<!entity") {
        return Err(AppError::validation(
            "file",
            "File SVG dengan DOCTYPE/ENTITY tidak diizinkan (proteksi XXE)",
        ));
    }

    for tag in ["script", "foreignobject", "iframe", "object", "applet", "style"] {
        clean = strip_tag_block(&clean, tag);
    }
    for tag in [
        "embed", "meta", "link", "base", "script", "foreignobject", "iframe", "object", "applet",
        "style",
    ] {
        clean = strip_single_tag(&clean, tag);
    }
    clean = strip_dangerous_attrs(&clean);

    let lower = clean.to_ascii_lowercase();
    if !lower.contains("<svg") || (!lower.contains("</svg>") && !lower.contains("/>")) {
        return Err(AppError::validation("file", "Konten bukan dokumen SVG yang valid"));
    }
    Ok(clean.trim().as_bytes().to_vec())
}

fn strip_tag_block(input: &str, tag: &str) -> String {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut out = input.to_owned();
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(start) = lower.find(&open_pat) else {
            break;
        };
        let after = lower[start + open_pat.len()..].chars().next();
        if !matches!(after, Some('>' | ' ' | '\t' | '\n' | '\r' | '/')) {
            break;
        }
        if let Some(end_rel) = lower[start..].find(&close_pat) {
            out.replace_range(start..start + end_rel + close_pat.len(), "");
        } else if let Some(gt_rel) = lower[start..].find('>') {
            out.replace_range(start..start + gt_rel + 1, "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out
}

fn strip_single_tag(input: &str, tag: &str) -> String {
    let open_pat = format!("<{tag}");
    let mut out = input.to_owned();
    loop {
        let lower = out.to_ascii_lowercase();
        let Some(start) = lower.find(&open_pat) else {
            break;
        };
        if let Some(gt_rel) = lower[start..].find('>') {
            out.replace_range(start..start + gt_rel + 1, "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out
}

fn strip_dangerous_attrs(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after_lt = &rest[lt..];
        let Some(gt) = after_lt.find('>') else {
            out.push_str(after_lt);
            return out;
        };
        let tag = &after_lt[..=gt];
        let lower_tag = tag.to_ascii_lowercase();
        let has_risk = lower_tag.contains(" on")
            || lower_tag.contains("\ton")
            || lower_tag.contains("\non")
            || lower_tag.contains("javascript:")
            || lower_tag.contains("vbscript:")
            || lower_tag.contains("data:")
            || lower_tag.contains("expression(");
        if has_risk {
            out.push_str(&filter_tag_attributes(tag));
        } else {
            out.push_str(tag);
        }
        rest = &after_lt[gt + 1..];
    }
    out.push_str(rest);
    out
}

fn filter_tag_attributes(tag: &str) -> String {
    let trimmed = tag.trim_start_matches('<').trim_end_matches('>');
    let self_close = trimmed.ends_with('/');
    let mut parts = trimmed.trim_end_matches('/').split_whitespace();
    let Some(name) = parts.next() else {
        return String::new();
    };
    let mut rebuilt = format!("<{name}");
    for tok in parts {
        let lower = tok.to_ascii_lowercase();
        let is_bad = lower.starts_with("on")
            || lower.contains("javascript:")
            || lower.contains("vbscript:")
            || lower.contains("data:")
            || lower.contains("expression(")
            || ((lower.starts_with("href=") || lower.starts_with("xlink:href="))
                && (lower.contains("http://") || lower.contains("https://")));
        if !is_bad {
            rebuilt.push(' ');
            rebuilt.push_str(tok);
        }
    }
    rebuilt.push_str(if self_close { " />" } else { ">" });
    rebuilt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_ssrf_targets_and_allows_public_ips() {
        assert!(!is_public_global_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_public_global_ip("10.0.0.5".parse().unwrap()));
        assert!(!is_public_global_ip("172.16.0.1".parse().unwrap()));
        assert!(!is_public_global_ip("192.168.1.10".parse().unwrap()));
        assert!(!is_public_global_ip("169.254.169.254".parse().unwrap()));
        assert!(!is_public_global_ip("100.64.0.1".parse().unwrap()));
        assert!(!is_public_global_ip("::1".parse().unwrap()));
        assert!(!is_public_global_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_public_global_ip("fc00::1".parse().unwrap()));
        assert!(!is_public_global_ip("fe80::1".parse().unwrap()));
        assert!(is_public_global_ip("8.8.8.8".parse().unwrap()));
        assert!(is_public_global_ip("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn validates_remote_urls_strictly() {
        let local_host = ["local", "host"].concat();
        assert!(parse_and_validate_remote_url("file:///etc/passwd").is_err());
        assert!(parse_and_validate_remote_url(&format!("http://{local_host}:8080/a.png")).is_err());
        assert!(parse_and_validate_remote_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(parse_and_validate_remote_url("https://user:pass@example.com/a.png").is_err());
        assert!(parse_and_validate_remote_url("https://example.com:9000/a.png").is_err());
        assert!(parse_and_validate_remote_url("https://cdn.example.com/cake.webp").is_ok());
    }

    #[test]
    fn sanitizes_svg_xss_vectors() {
        let dirty = b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"><script>alert(2)</script><path d=\"M0 0\"/></svg>";
        let clean = String::from_utf8(sanitize_svg_bytes(dirty).unwrap()).unwrap();
        assert!(!clean.to_ascii_lowercase().contains("<script"));
        assert!(!clean.to_ascii_lowercase().contains("onload"));
        assert!(clean.contains("<path"));
        assert!(sanitize_svg_bytes(b"<!DOCTYPE svg><svg></svg>").is_err());
    }

    #[test]
    fn detects_magic_mime_bytes() {
        assert_eq!(detect_magic_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(("image/jpeg", "jpg")));
        assert_eq!(detect_magic_mime(b"\x89PNG\r\n\x1a\nxxxx"), Some(("image/png", "png")));
        assert_eq!(detect_magic_mime(b"%PDF-1.7"), Some(("application/pdf", "pdf")));
        assert_eq!(detect_magic_mime(b"OggS\x00\x02"), Some(("audio/ogg", "ogg")));
        assert_eq!(detect_magic_mime(b"<svg></svg>"), Some(("image/svg+xml", "svg")));
        assert_eq!(detect_magic_mime(b"not a media file"), None);
    }

    #[test]
    fn validates_wave4_kinds_and_mimes() {
        assert!(validate_public_kind_mime_ext("BRAND_VIDEO", "video/mp4", "mp4").is_ok());
        assert!(validate_public_kind_mime_ext("BRAND_AUDIO", "audio/mpeg", "mp3").is_ok());
        assert!(validate_public_kind_mime_ext("BRAND_DOCUMENT", "application/pdf", "pdf").is_ok());
        assert!(validate_public_kind_mime_ext("VECTOR_SVG", "image/svg+xml", "svg").is_ok());
        assert!(validate_public_kind_mime_ext("PRODUCT_IMAGE", "image/svg+xml", "svg").is_err());
    }
}
