use axum::http::HeaderMap;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use md5::{Digest, Md5};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Convert days since 1970-01-01 into (year, month, day). Howard Hinnant's civil_from_days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn iso_from_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, mo, d) = civil_from_days(days);
    let h = rem / 3600;
    let mi = (rem % 3600) / 60;
    let s = rem % 60;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, mo, d, h, mi, s)
}

pub fn iso_now() -> String {
    iso_from_secs(now_secs())
}

fn sanitize_host(host: &str) -> Option<String> {
    let h = host.trim();
    if h.is_empty() || h.len() > 255 {
        return None;
    }
    if h.bytes().any(|b| {
        !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']' | b'_'))
    }) {
        return None;
    }
    Some(h.to_string())
}

fn sanitize_proto(proto: &str) -> &'static str {
    if proto.trim().eq_ignore_ascii_case("https") {
        "https"
    } else {
        "http"
    }
}

/// Derive the externally visible origin (scheme + host, optional path prefix) from proxy headers.
pub fn browser_base_from_headers(headers: &HeaderMap, public_url: Option<&str>) -> String {
    if let Some(u) = public_url {
        return u.trim_end_matches('/').to_string();
    }
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').next().unwrap_or(v).trim().to_string())
        .map(|v| sanitize_proto(&v))
        .unwrap_or("http");
    let host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(sanitize_host)
        .or_else(|| headers.get("host").and_then(|v| v.to_str().ok()).and_then(sanitize_host))
        .unwrap_or_else(|| "localhost".to_string());
    let prefix = headers
        .get("x-forwarded-prefix")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|p| p.starts_with('/') && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.')))
        .unwrap_or_default();
    format!("{}://{}{}", proto, host, prefix)
}

/// Same signature algorithm as OnlyOffice's nginx `secure_link_md5 "$expires$uri$secret"`.
/// The result is URL-safe base64 without padding (matching ONLYOFFICE storage-base getSignedUrl).
pub fn sign_cache_path(expires: i64, uri: &str, secret: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(expires.to_string().as_bytes());
    hasher.update(uri.as_bytes());
    hasher.update(secret.as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

pub fn verify_cache_signature(expires: i64, uri: &str, md5: &str, secret: &str) -> bool {
    let expected = sign_cache_path(expires, uri, secret);
    // constant-ish time compare on equal-length strings
    if expected.len() != md5.len() {
        return false;
    }
    expected
        .bytes()
        .zip(md5.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// Build a signed URL for /cache/files/{key}/{rel}.
pub fn signed_cache_url(base: &str, key: &str, rel: &str, ttl_secs: i64, secret: &str) -> String {
    let expires = now_secs() + ttl_secs;
    let rel_clean = rel.trim_start_matches('/');
    let uri = format!("/cache/files/{}/{}", key, rel_clean);
    let md5 = sign_cache_path(expires, &uri, secret);
    format!(
        "{}{}?md5={}&expires={}",
        base.trim_end_matches('/'),
        uri,
        md5,
        expires
    )
}

pub fn validate_doc_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 240
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'='))
}

pub fn sanitize_export_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && c != '\t' && c != '\n' && c != '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

pub fn doc_type_for(ext: &str) -> Option<&'static str> {
    match ext {
        "docx" | "doc" | "odt" | "rtf" | "txt" | "docm" | "dotx" | "dot" => Some("word"),
        "xlsx" | "xls" | "ods" | "csv" | "xlsm" | "xltx" => Some("cell"),
        "pptx" | "ppt" | "odp" | "pptm" | "potx" => Some("slide"),
        _ => None,
    }
}

/// Editor canvas format for the embedded Editor.bin (0x2001 word, 0x2002 cell, 0x2003 slide).
pub fn canvas_format(doc_type: &str) -> Option<i64> {
    match doc_type {
        "word" => Some(8193),
        "cell" => Some(8194),
        "slide" => Some(8195),
        _ => None,
    }
}

/// OnlyOffice format ids for OOXML/ODF/text formats (from server/Common/sources/constants.js).
pub fn office_format_code(ext: &str) -> Option<i64> {
    match ext {
        "docx" => Some(65),
        "doc" => Some(66),
        "odt" => Some(67),
        "rtf" => Some(68),
        "txt" => Some(69),
        "xlsx" => Some(257),
        "xls" => Some(258),
        "ods" => Some(259),
        "csv" => Some(260),
        "pptx" => Some(129),
        "ppt" => Some(130),
        "odp" => Some(131),
        _ => None,
    }
}

pub fn editable_ext(ext: &str) -> bool {
    matches!(
        ext,
        "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "rtf" | "csv" | "docm" | "xlsm" | "pptm"
    )
}

/// Extract a filename-safe title without path separators / control chars.
pub fn sanitize_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c })
        .collect();
    let t = cleaned.trim();
    if t.is_empty() {
        "document".to_string()
    } else {
        t.chars().take(200).collect()
    }
}

/// Strip a leading path prefix (used by signed cache download `filename` query).
pub fn file_name_from_rel(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// Parse a positive integer with a limit, for query strings.
pub fn parse_i64(s: &str) -> Option<i64> {
    s.trim().parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_format_is_utc() {
        assert_eq!(iso_from_secs(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_from_secs(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn signature_roundtrip() {
        let uri = "/cache/files/abc/Editor.bin";
        let sig = sign_cache_path(1234567890, uri, "secret");
        assert!(verify_cache_signature(1234567890, uri, &sig, "secret"));
        assert!(!verify_cache_signature(1234567890, "/cache/files/abc/other", &sig, "secret"));
        assert!(!verify_cache_signature(1234567891, uri, &sig, "secret"));
    }
}
