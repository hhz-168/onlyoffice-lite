use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::jwt;
use crate::session;
use crate::state::AppState;
use crate::util::{
    browser_base_from_headers, file_name_from_rel, now_secs, parse_i64, verify_cache_signature,
};

fn rfc5987_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        let c = *b;
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_' | b'~') {
            out.push(c as char);
        } else {
            out.push('%');
            out.push_str(&format!("{c:02X}"));
        }
    }
    out
}

/// GET /cache/files/{key}/{*rel}?md5=...&expires=...&filename=...
pub async fn cache_file(
    State(state): State<Arc<AppState>>,
    Path((key, rel)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let rel = rel.trim_start_matches('/').to_string();
    if rel.is_empty() || rel.split('/').any(|s| s == ".." || s == "." || s.is_empty()) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    let expires = match query.get("expires").and_then(|v| parse_i64(v)) {
        Some(v) => v,
        None => return (StatusCode::FORBIDDEN, "missing expires").into_response(),
    };
    let md5 = match query.get("md5") {
        Some(v) => v,
        None => return (StatusCode::FORBIDDEN, "missing md5").into_response(),
    };
    let uri = format!("/cache/files/{}/{}", key, rel);
    if !verify_cache_signature(expires, &uri, md5, &state.cfg.cache_secret) {
        return (StatusCode::FORBIDDEN, "bad signature").into_response();
    }
    if expires < now_secs() {
        return (StatusCode::GONE, "expired").into_response();
    }

    let (bytes, filename) = if key.starts_with("exp-") {
        let exports = state.exports.lock().await;
        match exports.get(&key) {
            Some(e) if e.expires_at > Instant::now() => (e.bytes.clone(), e.filename.clone()),
            _ => return (StatusCode::NOT_FOUND, "export not found").into_response(),
        }
    } else {
        let session = { state.sessions.lock().await.get(&key).cloned() };
        let session = match session {
            Some(s) => s,
            None => return (StatusCode::NOT_FOUND, "session not found").into_response(),
        };
        let st = session.state.lock().await;
        match st.files.get(&rel) {
            Some(b) => (b.clone(), file_name_from_rel(&rel).to_string()),
            None => return (StatusCode::NOT_FOUND, "file not found").into_response(),
        }
    };

    let filename = query
        .get("filename")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or(filename);
    let mime = mime_guess::from_path(&rel)
        .first_or_octet_stream()
        .essence_str()
        .to_string();
    let mut resp = Response::new(axum::body::Body::from(bytes.as_ref().clone()));
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        mime.parse()
            .unwrap_or_else(|_| header::HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_LENGTH,
        bytes
            .len()
            .to_string()
            .parse()
            .unwrap_or_else(|_| header::HeaderValue::from_static("0")),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    if let Ok(v) = format!("attachment; filename*=UTF-8''{}", rfc5987_encode(&filename)).parse() {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    resp
}

fn sniff_image_ext(data: &[u8]) -> Option<&'static str> {
    if data.len() >= 8 && data[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some("png");
    }
    if data.len() >= 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF {
        return Some("jpg");
    }
    if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        return Some("gif");
    }
    if data.len() >= 2 && &data[..2] == b"BM" {
        return Some("bmp");
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some("webp");
    }
    if data.len() >= 4 && (&data[..4] == b"II*\0" || &data[..4] == b"MM\0*") {
        return Some("tiff");
    }
    if data.len() >= 12 && &data[4..8] == b"ftyp" {
        let brand = &data[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some("avif");
        }
        if matches!(brand, b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1") {
            return Some("heic");
        }
    }
    let head = &data[..data.len().min(512)];
    if let Ok(s) = std::str::from_utf8(head) {
        let trimmed = s.trim_start_matches('\u{feff}').trim_start();
        if (trimmed.starts_with("<svg") || trimmed.starts_with("<?xml"))
            && s.to_ascii_lowercase().contains("<svg")
        {
            return Some("svg");
        }
    }
    None
}

/// POST /upload/{doc_id}[/...]  (official route is `/upload/:docid*`)
pub async fn upload_image(
    State(state): State<Arc<AppState>>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let doc_id = rest.split('/').next().unwrap_or("").to_string();
    upload_image_inner(state, doc_id, headers, body).await
}

/// POST /{version}/upload/{doc_id}[/...]
pub async fn upload_image_versioned(
    State(state): State<Arc<AppState>>,
    Path((_version, rest)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let doc_id = rest.split('/').next().unwrap_or("").to_string();
    upload_image_inner(state, doc_id, headers, body).await
}

/// Raw image body with `Authorization: Bearer <jwt>`.
async fn upload_image_inner(
    state: Arc<AppState>,
    doc_id: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let cfg = state.cfg.clone();
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let t = v.trim();
            if t.len() > 7 && t[..7].eq_ignore_ascii_case("bearer ") {
                Some(t[7..].trim().to_string())
            } else {
                None
            }
        });
    let token = match token {
        Some(t) if !t.is_empty() => t,
        _ => return (StatusCode::FORBIDDEN, "missing bearer token").into_response(),
    };
    let claims = match jwt::decode_token_any(&cfg.jwt_secrets, &token) {
        Ok((c, _)) => c,
        Err(e) => return (StatusCode::FORBIDDEN, format!("bad token: {e}")).into_response(),
    };
    let key = claims
        .get("document")
        .and_then(|d| d.get("key"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if key != doc_id {
        return (StatusCode::FORBIDDEN, "token does not match docid").into_response();
    }
    if body.len() > cfg.max_upload_bytes {
        return (StatusCode::PAYLOAD_TOO_LARGE, "image too large").into_response();
    }
    if body.is_empty() {
        return (StatusCode::BAD_REQUEST, "empty image").into_response();
    }
    let ext = match sniff_image_ext(&body) {
        Some(e) => e,
        None => {
            return (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported image format").into_response()
        }
    };

    let session = { state.sessions.lock().await.get(&doc_id).cloned() };
    let session = match session {
        Some(s) => s,
        None => return (StatusCode::NOT_FOUND, "document session not found").into_response(),
    };
    let name = uuid::Uuid::new_v4().simple().to_string();
    let rel = format!("media/{name}.{ext}");
    {
        let mut st = session.state.lock().await;
        if st.finalized || st.finalizing {
            return (StatusCode::GONE, "session closed").into_response();
        }
        st.files.insert(rel.clone(), Arc::new(body.to_vec()));
        st.last_activity = Instant::now();
    }
    let base = browser_base_from_headers(&headers, cfg.public_url.as_deref());
    let url = session::upload_media_url(&cfg, &base, &doc_id, &rel);
    let mut out = serde_json::Map::new();
    out.insert(rel, serde_json::Value::String(url));
    let body = serde_json::to_string(&serde_json::Value::Object(out)).unwrap_or_else(|_| "{}".into());
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}
