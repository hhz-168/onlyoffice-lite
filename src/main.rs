mod cache;
mod config;
mod fetch;
mod jwt;
mod session;
mod state;
mod static_files;
mod util;
mod ws;
mod x2t;

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{header, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;

use crate::config::Config;
use crate::fetch::FetchClient;
use crate::state::AppState;

/// Mirrors the official nginx catch-all rule for versioned URLs:
/// `/10.0.0-<tag>/doc/...`, `/10.0.0-<tag>/upload/...`, `/10.0.0-<tag>/web-apps/...`
/// are rewritten to their unversioned counterparts. The sdkjs client derives the
/// socket.io path from the iframe URL, which includes this version segment.
fn strip_version_prefix_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix('/')?;
    let (first, tail) = rest.split_once('/')?;
    let looks_like_version = first.len() > 5
        && first.as_bytes()[0].is_ascii_digit()
        && first.matches('.').count() >= 2
        && first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if looks_like_version {
        Some(format!("/{tail}"))
    } else {
        None
    }
}

async fn versioned_prefix_middleware(mut req: Request, next: Next) -> Response {
    if let Some(stripped) = strip_version_prefix_path(req.uri().path()) {
        let pq = match req.uri().query() {
            Some(q) => format!("{stripped}?{q}"),
            None => stripped,
        };
        if let Ok(pq) = pq.parse::<axum::http::uri::PathAndQuery>() {
            let mut parts = req.uri().clone().into_parts();
            parts.path_and_query = Some(pq);
            if let Ok(uri) = Uri::from_parts(parts) {
                *req.uri_mut() = uri;
            }
        }
    }
    next.run(req).await
}

async fn healthcheck() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "true",
    )
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("[onlyoffice-lite] fatal: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let cfg = Arc::new(Config::from_env()?);
    let http = FetchClient::new(&cfg)?;
    let state = Arc::new(AppState {
        cfg: cfg.clone(),
        http,
        sessions: tokio::sync::Mutex::new(HashMap::new()),
        exports: tokio::sync::Mutex::new(HashMap::new()),
    });

    tokio::spawn(session::reap_loop(state.clone()));

    let upload_cap = (cfg.max_upload_bytes + 1024).max(2 * 1024 * 1024);
    let app = Router::new()
        .route("/healthcheck", get(healthcheck))
        .route("/healthcheck/", get(healthcheck))
        .route("/meta/formats", get(static_files::meta_formats))
        .route(
            "/cache/files/{key}/{*rel}",
            get(cache::cache_file),
        )
        .route("/upload/{*rest}", post(cache::upload_image))
        .route("/{version}/upload/{*rest}", post(cache::upload_image_versioned))
        .route("/doc/{doc_id}/c", get(ws::ws_route))
        .route("/doc/{doc_id}/c/", get(ws::ws_route))
        .route("/{version}/doc/{doc_id}/c", get(ws::ws_route_versioned))
        .route("/{version}/doc/{doc_id}/c/", get(ws::ws_route_versioned))
        .route(
            "/document_editor_service_worker.js",
            get(static_files::service_worker),
        )
        .route("/about", get(static_files::about_page))
        .route("/license", get(static_files::license_text))
        .route("/3rd-party", get(static_files::third_party_notices))
        .route("/", get(static_files::root_info))
        .fallback(static_files::static_fallback)
        .layer(middleware::from_fn(versioned_prefix_middleware))
        .layer(DefaultBodyLimit::max(upload_cap))
        .with_state(state);

    let addr = format!("{}:{}", cfg.bind, cfg.port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    println!(
        "[onlyoffice-lite] listening on {addr} assets={} x2t={} version={}",
        cfg.assets_dir.display(),
        cfg.x2t_bin.display(),
        cfg.version
    );
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("server error: {e}"))?;
    Ok(())
}
