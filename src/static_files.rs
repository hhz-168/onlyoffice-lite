use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

use crate::state::AppState;

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn bad_segment(rel: &str) -> bool {
    rel.is_empty()
        || rel.starts_with('/')
        || rel.ends_with('/')
        || rel.contains('\\')
        || rel.contains('\0')
        || rel.split('/').any(|s| s.is_empty() || s == "." || s == "..")
}

async fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    if bad_segment(rel) {
        return None;
    }
    let candidate = root.join(rel);
    let canon_root = tokio::fs::canonicalize(root).await.ok()?;
    let canon = tokio::fs::canonicalize(&candidate).await.ok()?;
    if canon.starts_with(&canon_root) {
        Some(canon)
    } else {
        None
    }
}

fn guess_mime(path: &str) -> String {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let base = match ext.as_str() {
        "js" | "mjs" | "cjs" => "application/javascript; charset=utf-8".to_string(),
        "css" => "text/css; charset=utf-8".to_string(),
        "html" | "htm" => "text/html; charset=utf-8".to_string(),
        "json" => "application/json; charset=utf-8".to_string(),
        "xml" => "application/xml; charset=utf-8".to_string(),
        "txt" | "md" => "text/plain; charset=utf-8".to_string(),
        "svg" => "image/svg+xml".to_string(),
        "png" => "image/png".to_string(),
        "jpg" | "jpeg" => "image/jpeg".to_string(),
        "gif" => "image/gif".to_string(),
        "ico" => "image/x-icon".to_string(),
        "webp" => "image/webp".to_string(),
        "wasm" => "application/wasm".to_string(),
        "woff" => "font/woff".to_string(),
        "woff2" => "font/woff2".to_string(),
        "ttf" => "font/ttf".to_string(),
        "otf" => "font/otf".to_string(),
        "eot" => "application/vnd.ms-fontobject".to_string(),
        "zip" => "application/zip".to_string(),
        "bin" => "application/octet-stream".to_string(),
        _ => mime_guess::from_path(path)
            .first_or_octet_stream()
            .essence_str()
            .to_string(),
    };
    base
}

async fn serve_file(path: &Path, req_path: &str, cache: &'static str) -> Response {
    match tokio::fs::read(path).await {
        Ok(bytes) => {
            let mut resp = Response::new(axum::body::Body::from(bytes));
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_str(&guess_mime(req_path))
                    .unwrap_or_else(|_| header::HeaderValue::from_static("application/octet-stream")),
            );
            h.insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static(cache),
            );
            resp
        }
        Err(_) => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn resolve(state: &AppState, rel: &str) -> Option<(&'static str, PathBuf)> {
    let cfg = &state.cfg;
    let (root, sub, cache): (&Path, &str, &'static str) = if rel == "themes.json" {
        (
            &cfg.web_apps_dir,
            "apps/common/main/resources/themes/themes.json",
            "public, max-age=3600",
        )
    } else if let Some(rest) = rel.strip_prefix("sdkjs-plugins/") {
        (&cfg.sdkjs_dir.join("plugins"), rest, "public, max-age=3600")
    } else if let Some(rest) = rel.strip_prefix("web-apps/") {
        (&cfg.web_apps_dir, rest, "public, max-age=3600")
    } else if let Some(rest) = rel.strip_prefix("sdkjs/") {
        (&cfg.sdkjs_dir, rest, "public, max-age=3600")
    } else if let Some(rest) = rel.strip_prefix("fonts/") {
        (&cfg.fonts_dir, rest, "public, max-age=86400")
    } else if let Some(rest) = rel.strip_prefix("dictionaries/") {
        (&cfg.dictionaries_dir, rest, "public, max-age=86400")
    } else if rel == "document_editor_service_worker.js" {
        (
            &cfg.sdkjs_dir,
            "common/serviceworker/document_editor_service_worker.js",
            "no-cache",
        )
    } else {
        return None;
    };
    let path = safe_join(root, sub).await?;
    Some((cache, path))
}

/// Strip an official-style version prefix (`/10.0.0-<tag>/web-apps/...`) from a static path.
fn strip_version_prefix(rel: &str) -> &str {
    let (first, rest) = match rel.split_once('/') {
        Some(v) => v,
        None => return rel,
    };
    let looks_like_version = first.len() > 5
        && first.as_bytes()[0].is_ascii_digit()
        && first.matches('.').count() >= 2
        && first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    let known_asset = rest.starts_with("web-apps/")
        || rest.starts_with("sdkjs/")
        || rest.starts_with("sdkjs-plugins/")
        || rest.starts_with("fonts/")
        || rest.starts_with("dictionaries/")
        || rest == "document_editor_service_worker.js"
        || rest == "themes.json";
    if looks_like_version && known_asset {
        rest
    } else {
        rel
    }
}

async fn serve_api_js(state: &AppState) -> Response {
    let tpl = state.cfg.web_apps_dir.join("apps/api/documents/api.js.tpl");
    match tokio::fs::read_to_string(&tpl).await {
        Ok(text) => {
            let raw_tag = state.cfg.version.trim_start_matches("10.0.0-");
            let tag: String = raw_tag
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .collect();
            let tag = if tag.is_empty() { "lite".to_string() } else { tag };
            let js = text.replace("{{HASH_POSTFIX}}", &tag);
            let mut resp = Response::new(axum::body::Body::from(js));
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/javascript; charset=utf-8"),
            );
            h.insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("no-store, no-cache, must-revalidate"),
            );
            resp
        }
        Err(e) => {
            eprintln!("[onlyoffice-lite] cannot read api.js template {}: {e}", tpl.display());
            (StatusCode::NOT_FOUND, "api.js template missing").into_response()
        }
    }
}

async fn serve_relative(state: Arc<AppState>, rel: String) -> Response {
    let rel = strip_version_prefix(&rel);
    if bad_segment(rel) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    if rel == "meta/formats" {
        return formats_response(&state).await;
    }
    if rel == "web-apps/apps/api/documents/api.js" {
        return serve_api_js(&state).await;
    }
    match resolve(&state, rel).await {
        Some((cache, path)) => serve_file(&path, rel, cache).await,
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

/// Fallback for any unmatched path: serves static assets and `/meta/formats`.
pub async fn static_fallback(State(state): State<Arc<AppState>>, uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let decoded = percent_decode(path);
    serve_relative(state, decoded).await
}

/// GET /document_editor_service_worker.js
pub async fn service_worker(State(state): State<Arc<AppState>>) -> Response {
    serve_relative(state, "document_editor_service_worker.js".to_string()).await
}

async fn formats_response(state: &AppState) -> Response {
    let path = state.cfg.formats_file.clone();
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut resp = Response::new(axum::body::Body::from(bytes));
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json; charset=utf-8"),
            );
            h.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("public, max-age=3600"));
            resp
        }
        Err(e) => {
            eprintln!("[onlyoffice-lite] cannot read formats file {}: {e}", path.display());
            (StatusCode::NOT_FOUND, "formats not available").into_response()
        }
    }
}

/// GET /meta/formats — serve the x2t formats JSON.
pub async fn meta_formats(State(state): State<Arc<AppState>>, _headers: HeaderMap) -> Response {
    formats_response(&state).await
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

async fn serve_license_file(state: &AppState, name: &str, content_type: &'static str) -> Response {
    let path = state.cfg.licenses_dir.join(name);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut resp = Response::new(axum::body::Body::from(bytes));
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, header::HeaderValue::from_static(content_type));
            h.insert(header::CACHE_CONTROL, header::HeaderValue::from_static("public, max-age=3600"));
            resp
        }
        Err(_) => (StatusCode::NOT_FOUND, "license file not available").into_response(),
    }
}

/// GET /about — Appropriate Legal Notices and Source offer required by the
/// ONLYOFFICE license (AGPL-3.0 §5/§13 and section 7 additional terms).
pub async fn about_page(State(state): State<Arc<AppState>>) -> Response {
    let cfg = &state.cfg;
    let source_html = match cfg.source_url.as_deref() {
        Some(u) if !u.is_empty() => {
            let e = html_escape(u);
            format!("<a href=\"{e}\">{e}</a>")
        }
        _ => "(set OO_LITE_SOURCE_URL to the public source repository)".to_string(),
    };
    let version = html_escape(&cfg.version);
    let html = format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>About onlyoffice-lite — license &amp; notices</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>body{{font-family:system-ui,-apple-system,'Segoe UI',sans-serif;max-width:820px;margin:2rem auto;padding:0 1rem;line-height:1.6;color:#1f2933}}code{{background:#f1f5f9;padding:.1rem .3rem;border-radius:4px}}a{{color:#0f6b52}}li{{margin:.35rem 0}}</style>
</head><body>
<h1>onlyoffice-lite</h1>
<p><strong>Original software:</strong> ONLYOFFICE Document Server, developed by Ascensio System SIA
(<a href="https://www.onlyoffice.com" rel="noopener">https://www.onlyoffice.com</a>).</p>
<p><strong>Modified version:</strong> This service is a modified version of ONLYOFFICE Document Server
components, modified since 2026-12-18; it is not an official ONLYOFFICE product and is not affiliated
with or endorsed by Ascensio System SIA. Version: <code>{version}</code>.</p>
<p><strong>License:</strong> GNU Affero General Public License v3.0 (AGPL-3.0-only), together with the
additional terms in the LICENSE file. Non-code content from ONLYOFFICE is licensed under CC BY-SA 4.0.
Third-party components retain their own licenses.</p>
<ul>
<li><a href="/license">License text (AGPL v3 + additional terms)</a></li>
<li><a href="/3rd-party">Third-party notices (3rd-Party.txt)</a></li>
<li><strong>Corresponding Source:</strong> {source_html}</li>
<li>Trademarks: "ONLYOFFICE" is a trademark of Ascensio System SIA;
see <a href="https://www.onlyoffice.com/trademark-policy" rel="noopener">Trademark Policy</a>.
No trademark rights are granted by the license.</li>
</ul>
</body></html>"#
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

/// GET /license — AGPL v3 text with the upstream additional terms.
pub async fn license_text(State(state): State<Arc<AppState>>) -> Response {
    serve_license_file(&state, "AGPL-3.0.txt", "text/plain; charset=utf-8").await
}

/// GET /3rd-party — upstream third-party notices.
pub async fn third_party_notices(State(state): State<Arc<AppState>>) -> Response {
    serve_license_file(&state, "3rd-Party.txt", "text/plain; charset=utf-8").await
}

/// `/index.html` or unknown root paths can be useful for diagnostics.
pub async fn root_info(State(state): State<Arc<AppState>>) -> Response {
    let cfg = &state.cfg;
    let body = serde_json::json!({
        "service": "onlyoffice-lite",
        "version": cfg.version,
        "status": "ok"
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        body.to_string(),
    )
        .into_response()
}
