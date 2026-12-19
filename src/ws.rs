use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use futures_util::SinkExt;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::interval;

use crate::jwt;
use crate::session;
use crate::state::{
    send_socket_event, send_socket_raw, AppState, Peer, Session, SessionState,
};
use crate::util::{browser_base_from_headers, now_ms, signed_cache_url};

struct ConnCtx {
    conn_id: String,
    doc_id: String,
    state: Arc<AppState>,
    tx: mpsc::UnboundedSender<String>,
    browser_base: String,
    tokens: Vec<String>,
    authed: bool,
    session: Option<Arc<Session>>,
    peer: Option<Peer>,
    explicit_close: bool,
    rejected: bool,
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    state: Arc<AppState>,
    doc_id: String,
    headers: HeaderMap,
    query: HashMap<String, String>,
) -> Response {
    let mut tokens = Vec::new();
    for key in ["token", "session", "jwt", "access_token"] {
        if let Some(v) = query.get(key) {
            if looks_like_jwt(v) {
                tokens.push(v.clone());
            }
        }
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state, doc_id, headers, tokens))
}

pub async fn ws_route(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    Path(doc_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    ws_upgrade(ws, state, doc_id, headers, query).await
}

/// Versioned socket.io URL: `/10.0.0-<tag>/doc/{docId}/c/`.
pub async fn ws_route_versioned(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    Path((_version, doc_id)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    ws_upgrade(ws, state, doc_id, headers, query).await
}

fn looks_like_jwt(s: &str) -> bool {
    s.len() >= 16 && s.split('.').count() == 3
}

async fn handle_socket(
    mut socket: WebSocket,
    state: Arc<AppState>,
    doc_id: String,
    headers: HeaderMap,
    tokens: Vec<String>,
) {
    let cfg = state.cfg.clone();
    let conn_id = uuid::Uuid::new_v4().to_string();
    let browser_base = browser_base_from_headers(&headers, cfg.public_url.as_deref());
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    // Engine.IO v4 OPEN packet.
    let sid = uuid::Uuid::new_v4().simple().to_string();
    let handshake = json!({
        "sid": sid,
        "upgrades": [],
        "pingInterval": 25000,
        "pingTimeout": 20000,
        "maxPayload": 1000000
    });
    send_socket_raw(&tx, &format!("0{}", handshake));

    let mut ctx = ConnCtx {
        conn_id: conn_id.clone(),
        doc_id: doc_id.clone(),
        state: state.clone(),
        tx: tx.clone(),
        browser_base,
        tokens,
        authed: false,
        session: None,
        peer: None,
        explicit_close: false,
        rejected: false,
    };

    let mut ping = interval(Duration::from_secs(10));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await;
    let mut last_seen = Instant::now();
    let mut connected = false;

    'outer: loop {
        tokio::select! {
            biased;
            outgoing = rx.recv() => {
                match outgoing {
                    Some(msg) => {
                        if socket.send(Message::Text(msg.into())).await.is_err() {
                            break 'outer;
                        }
                    }
                    None => break 'outer,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        last_seen = Instant::now();
                        let text_str = text.as_str();
                        let keep = on_text(&mut ctx, text_str, &mut connected).await;
                        if ctx.rejected {
                            // Flush queued rejection events (auth result=0 + disconnectReason)
                            // before closing so the client sees why authentication failed.
                            while let Ok(msg) = rx.try_recv() {
                                let _ = socket.send(Message::Text(msg.into())).await;
                            }
                            break 'outer;
                        }
                        if !keep || ctx.explicit_close {
                            break 'outer;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        last_seen = Instant::now();
                        if let Ok(text) = std::str::from_utf8(&bin) {
                            let keep = on_text(&mut ctx, text, &mut connected).await;
                            if ctx.rejected {
                                while let Ok(msg) = rx.try_recv() {
                                    let _ = socket.send(Message::Text(msg.into())).await;
                                }
                                break 'outer;
                            }
                            if !keep || ctx.explicit_close {
                                break 'outer;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        last_seen = Instant::now();
                        let _ = socket.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_seen = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | None => break 'outer,
                    Some(Err(_)) => break 'outer,
                }
            }
            _ = ping.tick() => {
                if last_seen.elapsed() > Duration::from_secs(60) {
                    break 'outer;
                }
                let _ = tx.send("2".to_string());
            }
        }
    }
    let _ = connected;

    // Cleanup: detach peer and finalize when the last connection is gone.
    let _ = socket.close().await;
    if let Some(session) = ctx.session.take() {
        let peer = ctx.peer.take();
        let mut became_empty = false;
        let mut scheduled = false;
        let mut finalize_now = false;
        let mut participants = Vec::new();
        let mut other_txs = Vec::new();
        {
            let mut st = session.state.lock().await;
            if let Some(p) = peer {
                if st.peers.remove(&p.conn_id).is_some() {
                    let uid = p.user_id_unique.clone();
                    st.locks.retain(|_, l| l["user"].as_str() != Some(uid.as_str()));
                }
            }
            if st.peers.is_empty() {
                became_empty = true;
                if ctx.explicit_close {
                    if !st.finalizing && !st.finalized {
                        finalize_now = true;
                    }
                } else if !st.finalize_scheduled && !st.finalizing && !st.finalized {
                    st.finalize_scheduled = true;
                    scheduled = true;
                }
            } else {
                participants = st.participants();
                other_txs = st.peers.values().map(|p| p.tx.clone()).collect();
            }
        }
        if became_empty {
            if finalize_now {
                session::spawn_finalize_now(state.clone(), session.clone(), doc_id.clone());
            } else if scheduled {
                session::schedule_finalize(
                    state.clone(),
                    session.clone(),
                    doc_id.clone(),
                    cfg.close_grace,
                );
            }
        } else if !other_txs.is_empty() {
            let payload = json!({
                "type": "connectState",
                "participantsTimestamp": now_ms(),
                "participants": participants,
                "waitAuth": false
            });
            for tx in other_txs {
                send_socket_event(&tx, &payload);
            }
        }
    }
}

fn collect_tokens(v: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 8 {
        return;
    }
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                if matches!(k.as_str(), "token" | "jwtOpen" | "jwtSession" | "session") {
                    if let Some(s) = val.as_str() {
                        if looks_like_jwt(s) && !out.iter().any(|x| x == s) {
                            out.push(s.to_string());
                        }
                    }
                } else {
                    collect_tokens(val, out, depth + 1);
                }
            }
        }
        Value::Array(arr) => {
            for val in arr {
                collect_tokens(val, out, depth + 1);
            }
        }
        _ => {}
    }
}

async fn on_text(ctx: &mut ConnCtx, text: &str, connected: &mut bool) -> bool {
    // Engine.IO ping/pong
    if text == "3" {
        return true;
    }
    if text == "2" {
        send_socket_raw(&ctx.tx, "3");
        return true;
    }
    if text.starts_with("40") {
        // Socket.IO CONNECT packet (may carry auth payload).
        let payload = if text.len() > 2 {
            serde_json::from_str::<Value>(&text[2..]).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        collect_tokens(&payload, &mut ctx.tokens, 0);
        let first_connect = !*connected;
        *connected = true;
        // Socket.IO v4 CONNECT ack. The official frontend waits for the server's
        // license push before it invokes asc_LoadDocument() and sends the auth
        // command (`42["message", {"type":"auth",...}]`), so push it right away.
        send_socket_raw(
            &ctx.tx,
            &format!("40{{\"sid\":\"{}\"}}", ctx.conn_id),
        );
        if first_connect {
            send_license_push(ctx);
        }
        return true;
    }
    if text.starts_with("42") {
        let parsed = serde_json::from_str::<Value>(&text[2..]);
        let arr = match parsed {
            Ok(Value::Array(a)) => a,
            _ => return true,
        };
        if arr.first().and_then(|v| v.as_str()) == Some("message") {
            if let Some(data) = arr.get(1).and_then(|v| v.as_object()) {
                let value = Value::Object(data.clone());
                match handle_app_message(ctx, &value).await {
                    Ok(keep) => return keep,
                    Err(e) => {
                        eprintln!("[onlyoffice-lite] message error docid={}: {e}", ctx.doc_id);
                    }
                }
            }
        }
        return true;
    }
    if text.starts_with("41") {
        // Socket.IO client-initiated DISCONNECT: the editor tab is going away, so run
        // the final save now rather than waiting for the reconnect grace period.
        ctx.explicit_close = true;
        return false;
    }
    true
}

fn asset_build_version(version: &str) -> String {
    let base = version.split('-').next().unwrap_or(version);
    let parts: Vec<&str> = base.split('.').collect();
    if parts.len() >= 3
        && parts[..3]
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        format!("{}.{}.{}", parts[0], parts[1], parts[2])
    } else {
        "10.0.0".to_string()
    }
}

/// The official ONLYOFFICE frontend does not send `auth` on Socket.IO connect.
/// It first expects a server-side `license` message; receiving it triggers
/// `onEditorPermissions` which calls `asc_LoadDocument()` and only then sends auth.
fn send_license_push(ctx: &ConnCtx) {
    let build_version = asset_build_version(&ctx.state.cfg.version);
    let license = json!({
        "type": 3,                    // Asc.c_oLicenseResult.Success
        "branding": false,
        "customization": false,
        "light": false,
        "mode": 0,                    // Asc.c_oLicenseMode.None
        "rights": 1,                  // Asc.c_oRights.Edit
        "buildVersion": build_version,
        "buildNumber": "169",
        "liveViewerSupport": false,
        "protectionSupport": true,
        "isAnonymousSupport": true
    });
    send_socket_event(
        &ctx.tx,
        &json!({
            "type": "license",
            "license": license,
            "aiPluginSettings": false,
            "aiPluginSettingsAllowBrowserProxy": false
        }),
    );
}

fn reject_auth(ctx: &mut ConnCtx, reason: &str) {
    let description = if reason.to_ascii_lowercase().contains("jwt") || reason.to_ascii_lowercase().contains("token") {
        "JWT error"
    } else {
        reason
    };
    send_socket_event(&ctx.tx, &json!({ "type": "auth", "result": 0 }));
    send_socket_event(
        &ctx.tx,
        &json!({ "type": "disconnectReason", "code": 4006, "description": description }),
    );
    ctx.rejected = true;
}

async fn process_auth(ctx: &mut ConnCtx, data: &Value) -> Result<(), String> {
    if ctx.authed {
        return Ok(());
    }
    let cfg = ctx.state.cfg.clone();
    let mut candidates: Vec<String> = Vec::new();
    collect_tokens(data, &mut candidates, 0);
    for t in &ctx.tokens {
        if looks_like_jwt(t) && !candidates.iter().any(|x| x == t) {
            candidates.push(t.clone());
        }
    }

    let mut verified: Option<(String, Value, String)> = None;
    let mut last_err = String::new();
    for token in &candidates {
        match jwt::decode_token_any(&cfg.jwt_secrets, token) {
            Ok((claims, matched_secret)) => {
                let key_matches = claims
                    .get("document")
                    .and_then(|d| d.get("key"))
                    .and_then(|v| v.as_str())
                    .map(|k| k == ctx.doc_id)
                    .unwrap_or(false);
                let has_url = claims
                    .get("document")
                    .and_then(|d| d.get("url"))
                    .and_then(|v| v.as_str())
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);
                let has_editor = claims.get("editorConfig").map(|v| v.is_object()).unwrap_or(false);
                if key_matches && has_url && has_editor {
                    verified = Some((token.clone(), claims, matched_secret));
                    break;
                } else {
                    last_err = "token claims do not match document".to_string();
                }
            }
            Err(e) => last_err = e,
        }
    }
    let (token_used, claims, token_secret) = match verified {
        Some(v) => v,
        None => return Err(if last_err.is_empty() { "missing token".to_string() } else { last_err }),
    };

    let session_jwt = jwt::sign_token(&token_secret, &claims).unwrap_or(token_used);
    let meta = session::meta_from_claims(
        &cfg,
        &claims,
        &ctx.doc_id,
        Some(data),
        &ctx.browser_base,
        &session_jwt,
        &token_secret,
    )?;

    // Find or create the in-memory session.
    let mut session_opt: Option<Arc<Session>> = {
        let existing = { ctx.state.sessions.lock().await.get(&ctx.doc_id).cloned() };
        match existing {
            Some(s) => {
                let usable = {
                    let st = s.state.lock().await;
                    !st.finalized && !st.finalizing && st.meta.is_some()
                };
                if usable {
                    Some(s)
                } else {
                    None
                }
            }
            None => None,
        }
    };
    if session_opt.is_none() {
        // Drop stale entry if any, check capacity, then insert fresh session.
        let new_session = Arc::new(Session {
            doc_id: ctx.doc_id.clone(),
            state: tokio::sync::Mutex::new(SessionState::new()),
        });
        let mut map = ctx.state.sessions.lock().await;
        if let Some(existing) = map.get(&ctx.doc_id) {
            // Inspect under a short lock; only replace finalized/finalizing entries.
            let can_reuse = match existing.state.try_lock() {
                Ok(st) => !st.finalized && !st.finalizing && st.meta.is_some(),
                Err(_) => true,
            };
            if can_reuse {
                session_opt = Some(existing.clone());
            } else {
                map.insert(ctx.doc_id.clone(), new_session.clone());
                session_opt = Some(new_session);
            }
        } else {
            if map.len() >= cfg.max_sessions {
                return Err("too many active document sessions".to_string());
            }
            map.insert(ctx.doc_id.clone(), new_session.clone());
            session_opt = Some(new_session);
        }
    }
    let session = session_opt.unwrap();

    let auth_session_id = data.get("sessionId").and_then(|v| v.as_str()).map(|s| s.to_string());
    let existing_peer_for_same_conn = {
        let st = session.state.lock().await;
        st.peers.contains_key(&ctx.conn_id)
    };
    if existing_peer_for_same_conn {
        return Ok(());
    }

    let (response, open_payload, participants, other_txs, should_start_open, meta_for_open) = {
        let mut st = session.state.lock().await;
        if st.finalized || st.finalizing {
            return Err("session closing".to_string());
        }
        if st.meta.is_none() {
            st.meta = Some(meta.clone());
        }
        st.last_activity = Instant::now();
        let known_reconnect = auth_session_id
            .as_deref()
            .map(|id| st.known_conn_ids.iter().any(|k| k == id))
            .unwrap_or(false)
            || st
                .peers
                .values()
                .any(|p| p.user_id_original == meta.user_id_original && st.opened && auth_session_id.is_some());
        let session_meta = st.meta.clone().unwrap();
        // Match the official server: the first participant gets indexUser 1 and the
        // unique id `<id><indexUser>` (e.g. `alex@example.com1`).
        let user_id_unique = format!("{}{}", meta.user_id_original, 1);
        let peer = Peer {
            conn_id: ctx.conn_id.clone(),
            tx: ctx.tx.clone(),
            user_id_original: meta.user_id_original.clone(),
            user_id_unique,
            username: meta.username.clone(),
            index_user: 1,
            view: !meta.edit,
            base_url: ctx.browser_base.clone(),
        };
        st.peers.insert(ctx.conn_id.clone(), peer);
        if st.known_conn_ids.len() >= 64 {
            st.known_conn_ids.remove(0);
        }
        st.known_conn_ids.push(ctx.conn_id.clone());
        let already_open = st.opened;
        // If a previous open attempt was aborted because all peers dropped, allow this
        // (re)connected peer to retry instead of leaving the session stuck.
        let should_start_open = !st.opened && !st.opening;
        if should_start_open {
            st.opening = true;
            st.open_failed = false;
        }
        let response = session::auth_response(&ctx.conn_id, &st, &session_meta, &session_jwt);
        let open_payload = if already_open && !known_reconnect {
            Some(session::document_open_ok(&st, &ctx.browser_base, &cfg))
        } else {
            None
        };
        let participants = st.participants();
        let other_txs: Vec<_> = st
            .peers
            .values()
            .filter(|p| p.conn_id != ctx.conn_id)
            .map(|p| p.tx.clone())
            .collect();
        let meta_for_open = st.meta.clone().unwrap_or_else(|| meta.clone());
        (
            response,
            open_payload,
            participants,
            other_txs,
            should_start_open,
            meta_for_open,
        )
    };

    send_socket_event(&ctx.tx, &response);
    if let Some(payload) = open_payload {
        send_socket_event(&ctx.tx, &payload);
    }
    if !other_txs.is_empty() {
        let payload = json!({
            "type": "connectState",
            "participantsTimestamp": now_ms(),
            "participants": participants,
            "waitAuth": false
        });
        for tx in other_txs {
            send_socket_event(&tx, &payload);
        }
    }

    ctx.authed = true;
    ctx.session = Some(session.clone());
    {
        let st = session.state.lock().await;
        if let Some(p) = st.peers.get(&ctx.conn_id) {
            // Peer snapshot without tx usage.
            ctx.peer = Some(Peer {
                conn_id: p.conn_id.clone(),
                tx: p.tx.clone(),
                user_id_original: p.user_id_original.clone(),
                user_id_unique: p.user_id_unique.clone(),
                username: p.username.clone(),
                index_user: p.index_user,
                view: p.view,
                base_url: p.base_url.clone(),
            });
        }
    }
    if should_start_open {
        session::spawn_open(ctx.state.clone(), session, ctx.doc_id.clone(), meta_for_open);
    }
    Ok(())
}

fn peer_view(peer: &Peer) -> bool {
    peer.view
}

async fn handle_app_message(ctx: &mut ConnCtx, data: &Value) -> Result<bool, String> {
    if !ctx.authed {
        if data.get("type").and_then(|v| v.as_str()) == Some("auth") {
            if let Err(e) = process_auth(ctx, data).await {
                eprintln!("[onlyoffice-lite] auth rejected docid={}: {e}", ctx.doc_id);
                reject_auth(ctx, &e);
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let session = match ctx.session.clone() {
        Some(s) => s,
        None => return Ok(true),
    };
    let peer = match ctx.peer.clone() {
        Some(p) => p,
        None => return Ok(true),
    };
    let ty = data.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "auth" => { /* duplicate auth after connect; ignore */ }
        "isSaveLock" => {
            let mut st = session.state.lock().await;
            st.last_activity = Instant::now();
            drop(st);
            send_socket_event(&peer.tx, &json!({ "type": "saveLock", "saveLock": false }));
        }
        "saveChanges" => {
            handle_save_changes(&ctx.state, &session, &peer, data).await?;
        }
        "unSaveLock" => {
            let mut st = session.state.lock().await;
            st.last_activity = Instant::now();
            st.force_saving = false;
            drop(st);
            send_socket_event(
                &peer.tx,
                &json!({ "type": "unSaveLock", "index": -1, "time": -1, "syncChangesIndex": -1 }),
            );
        }
        "getLock" => {
            if let Err(e) = handle_get_lock(&session, &peer, data).await {
                eprintln!("[onlyoffice-lite] getLock error: {e}");
            }
        }
        "unLockDocument" => {
            let mut st = session.state.lock().await;
            st.last_activity = Instant::now();
            if let Some(di) = data.get("deleteIndex").and_then(|v| v.as_i64()) {
                if di >= 0 && (di as usize) < st.changes.len() {
                    st.changes.truncate(di as usize);
                    st.changes_bytes = st.truncated_changes_bytes(di as usize);
                }
            }
        }
        "forceSaveStart" => {
            if !peer_view(&peer) {
                session::handle_force_save(ctx.state.clone(), session.clone(), peer.clone()).await;
            } else {
                send_socket_event(
                    &peer.tx,
                    &json!({ "type": "forceSaveStart", "messages": { "code": 3 } }),
                );
            }
        }
        "rpc" => {
            handle_rpc(ctx, &session, &peer, data).await;
        }
        "close" => {
            ctx.explicit_close = true;
            return Ok(false);
        }
        "openDocument" => {
            // Document opening is initiated by the authenticated connection on the server side.
            // If the document is already open, answer a peer that has not received it yet.
            tracing_open_ignore();
        }
        "extendSession" | "cursor" | "authChangesAck" | "clientLog" | "message" | "chat" | "meta" => {
            if ty == "extendSession" {
                let mut st = session.state.lock().await;
                st.last_activity = Instant::now();
            }
        }
        _ => {}
    }
    Ok(true)
}

fn tracing_open_ignore() {}

async fn handle_save_changes(
    state: &Arc<AppState>,
    session: &Arc<Session>,
    peer: &Peer,
    data: &Value,
) -> Result<(), String> {
    let cfg = &state.cfg;
    let mut st = session.state.lock().await;
    st.last_activity = Instant::now();
    let start_save = data.get("startSaveChanges").and_then(|v| v.as_bool()).unwrap_or(false);
    let end_save = data.get("endSaveChanges").and_then(|v| v.as_bool()).unwrap_or(false);
    let raw_delete = data.get("deleteIndex").and_then(|v| v.as_i64());
    let delete_eff = if start_save { raw_delete.unwrap_or(-1) } else { -1 };
    if start_save {
        if let Some(di) = raw_delete {
            if di >= 0 && (di as usize) <= st.changes.len() {
                st.changes.truncate(di as usize);
                st.changes_bytes = st.truncated_changes_bytes(di as usize);
            }
        }
    }
    let start_index = st.changes.len() as i64;
    let items: Vec<Value> = match data.get("changes") {
        Some(Value::String(s)) => serde_json::from_str::<Vec<Value>>(s).map_err(|e| format!("bad changes: {e}"))?,
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    let added_bytes: usize = items
        .iter()
        .map(|v| serde_json::to_string(v).map(|s| s.len()).unwrap_or(0))
        .sum();
    if st.changes_bytes.saturating_add(added_bytes) > cfg.max_total_changes_bytes {
        drop(st);
        return Err("in-memory changes limit exceeded".to_string());
    }
    st.changes.extend(items);
    st.changes_bytes += added_bytes;
    if data.get("releaseLocks").and_then(|v| v.as_bool()).unwrap_or(false) {
        let uid = peer.user_id_unique.clone();
        st.locks.retain(|_, l| l["user"].as_str() != Some(uid.as_str()));
    }
    let sync_index = st.changes.len() as i64;
    let changes_index = if delete_eff == -1 && start_save { start_index } else { -1 };
    let time = now_ms();
    drop(st);

    if end_save {
        send_socket_event(
            &peer.tx,
            &json!({
                "type": "unSaveLock",
                "index": changes_index,
                "time": time,
                "syncChangesIndex": sync_index
            }),
        );
    } else {
        send_socket_event(
            &peer.tx,
            &json!({
                "type": "savePartChanges",
                "changesIndex": changes_index,
                "syncChangesIndex": sync_index
            }),
        );
    }
    Ok(())
}

async fn handle_get_lock(session: &Arc<Session>, peer: &Peer, data: &Value) -> Result<(), String> {
    let blocks = data
        .get("block")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut st = session.state.lock().await;
    st.last_activity = Instant::now();
    let doc_type = st
        .meta
        .as_ref()
        .map(|m| m.doc_type.clone())
        .unwrap_or_else(|| "word".to_string());
    for b in blocks {
        let guid = b
            .get("guid")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                if let Some(s) = b.as_str() {
                    Some(s.to_string())
                } else if let Some(n) = b.as_i64() {
                    Some(n.to_string())
                } else {
                    None
                }
            });
        if let Some(guid) = guid {
            let lock = json!({
                "time": now_ms(),
                "user": peer.user_id_unique,
                "block": b
            });
            st.locks.insert(guid, lock);
        }
    }
    let locks = st.locks_for_client(&doc_type);
    let other_txs: Vec<_> = st
        .peers
        .values()
        .filter(|p| p.conn_id != peer.conn_id)
        .map(|p| p.tx.clone())
        .collect();
    drop(st);
    send_socket_event(&peer.tx, &json!({ "type": "getLock", "locks": locks }));
    for tx in other_txs {
        send_socket_event(&tx, &json!({ "type": "getLock", "locks": locks }));
    }
    Ok(())
}

async fn handle_rpc(ctx: &ConnCtx, session: &Arc<Session>, peer: &Peer, data: &Value) {
    let response_key = data.get("responseKey").cloned().unwrap_or(Value::Null);
    let inner = data.get("data").cloned().unwrap_or(Value::Null);
    let rpc_type = inner.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let response = if rpc_type == "pathurls" {
        let cfg = &ctx.state.cfg;
        let paths = inner
            .get("data")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut urls = Vec::new();
        let st = session.state.lock().await;
        let doc_id = st
            .meta
            .as_ref()
            .map(|m| m.doc_id.clone())
            .unwrap_or_else(|| ctx.doc_id.clone());
        drop(st);
        for p in paths {
            let rel = p.as_str().unwrap_or("").trim_start_matches('/').to_string();
            let url = signed_cache_url(
                &peer.base_url,
                &doc_id,
                &rel,
                session::SESSION_URL_TTL_SECS,
                &cfg.cache_secret,
            );
            urls.push(Value::String(url));
        }
        json!({
            "type": "rpc",
            "responseKey": response_key,
            "data": {
                "type": "pathurls",
                "status": "ok",
                "data": urls
            }
        })
    } else {
        json!({
            "type": "rpc",
            "responseKey": response_key,
            "data": {
                "type": rpc_type,
                "status": "err",
                "data": -1
            }
        })
    };
    send_socket_event(&peer.tx, &response);
}
