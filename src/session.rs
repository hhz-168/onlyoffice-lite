use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::time::sleep;

use crate::config::Config;
use crate::state::{
    send_socket_event, AppState, DocMeta, Export, Peer, Session, SessionState,
};
use crate::util::{
    canvas_format, doc_type_for, editable_ext, iso_from_secs, now_ms, office_format_code,
    sanitize_title, signed_cache_url,
};
use crate::{jwt, util, x2t};

pub const SESSION_URL_TTL_SECS: i64 = 24 * 3600;
/// Report the same Document Server version the bundled upstream web-apps expect.
pub const BUILD_VERSION: &str = "10.0.0";
pub const BUILD_NUMBER: i64 = 169;

fn obj<'a>(v: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    v.get(key).and_then(|x| x.as_object())
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str()).filter(|s| !s.is_empty())
}

/// Extract document/callback/user metadata from the verified JWT claims.
pub fn meta_from_claims(
    cfg: &Config,
    claims: &Value,
    doc_id: &str,
    auth_data: Option<&Value>,
    browser_base: &str,
    session_token: &str,
    jwt_secret: &str,
) -> Result<DocMeta, String> {
    let document = claims
        .get("document")
        .and_then(|d| d.as_object())
        .ok_or_else(|| "token has no document object".to_string())?;
    let editor = claims
        .get("editorConfig")
        .and_then(|d| d.as_object())
        .ok_or_else(|| "token has no editorConfig object".to_string())?;

    let key = document
        .get("key")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "token has no document.key".to_string())?;
    if key != doc_id {
        return Err("token document.key does not match docid".to_string());
    }
    if !util::validate_doc_id(doc_id) {
        return Err("invalid docid".to_string());
    }

    let title_raw = document.get("title").and_then(|v| v.as_str()).unwrap_or("document");
    let title = sanitize_title(title_raw);
    let mut ext = document
        .get("fileType")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if ext.is_empty() {
        if let Some((_, e)) = title_raw.rsplit_once('.') {
            ext = e.trim().to_ascii_lowercase();
        }
    }
    if ext.is_empty() || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("unsupported file type: {ext}"));
    }
    let doc_type = doc_type_for(&ext)
        .map(|s| s.to_string())
        .or_else(|| {
            claims
                .get("documentType")
                .and_then(|v| v.as_str())
                .filter(|t| matches!(*t, "word" | "cell" | "slide"))
                .map(|s| s.to_string())
        })
        .ok_or_else(|| format!("unsupported document type for .{ext}"))?;
    let open_format = canvas_format(&doc_type)
        .ok_or_else(|| format!("no canvas format for {doc_type}"))?;
    let save_format = office_format_code(&ext);

    let mode = editor.get("mode").and_then(|v| v.as_str()).unwrap_or("view");
    let permissions = document.get("permissions");
    let perm_edit = permissions
        .and_then(|p| p.get("edit"))
        .and_then(|v| v.as_bool())
        .unwrap_or(mode == "edit");
    let edit = mode.eq_ignore_ascii_case("edit") && perm_edit && editable_ext(&ext);

    let source_url = document
        .get("url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "token has no document.url".to_string())?
        .to_string();
    let callback_url = editor
        .get("callbackUrl")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    let user = editor.get("user").and_then(|u| u.as_object());
    let mut user_id = user
        .and_then(|u| u.get("id"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            auth_data
                .and_then(|d| d.get("user"))
                .and_then(|u| u.get("id"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Anonymous".to_string());
    if user_id.chars().count() > 240 {
        user_id = user_id.chars().take(240).collect();
    }
    let mut username = user
        .and_then(|u| u.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            auth_data
                .and_then(|d| d.get("user"))
                .and_then(|u| u.get("username"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| user_id.clone());
    if username.chars().count() > 255 {
        username = username.chars().take(255).collect();
    }

    let lang = editor.get("lang").and_then(|v| v.as_str()).map(|s| s.to_string());

    let internal_base = cfg
        .internal_url
        .clone()
        .or_else(|| cfg.public_url.clone())
        .unwrap_or_else(|| browser_base.trim_end_matches('/').to_string());

    Ok(DocMeta {
        doc_id: doc_id.to_string(),
        title,
        ext,
        doc_type,
        edit,
        source_url,
        callback_url,
        user_id_original: user_id,
        username,
        lang,
        open_format,
        save_format,
        internal_base,
        token: session_token.to_string(),
        jwt_secret: if jwt_secret.is_empty() {
            cfg.jwt_secret.clone()
        } else {
            jwt_secret.to_string()
        },
    })
}

pub fn auth_response(
    conn_id: &str,
    st: &SessionState,
    meta: &DocMeta,
    session_jwt: &str,
) -> Value {
    // Keep these field names and value types identical to the official Node.js
    // DocService auth response. The bundled sdkjs client forwards `delay` to
    // socket.io's reconnectionDelay()/reconnectionDelayMax() unchanged, so it must be
    // a number of milliseconds (a string such as "2s" breaks backoff and reconnect).
    let settings = json!({
        "reconnection": { "attempts": 50, "delay": 2000 },
        "binaryChanges": false,
        "websocketMaxPayloadSize": 1572864,
        "maxChangesSize": 157286400,
        "limits_image_size": 26214400,
        "limits_image_types_upload": "jpg;jpeg;jpe;jfif;jif;png;gif;bmp;svg;tiff;tif;webp;heic;heif;avif"
    });
    let opened_at = if st.opened {
        Value::Number(st.opened_at.into())
    } else {
        Value::Null
    };
    json!({
        "type": "auth",
        "result": 1,
        "sessionId": conn_id,
        "sessionTimeConnect": now_ms(),
        "participants": st.participants(),
        "messages": [],
        "locks": st.locks_for_client(&meta.doc_type),
        "indexUser": 1,
        "hasForgotten": false,
        "jwt": session_jwt,
        "buildVersion": BUILD_VERSION,
        "buildNumber": BUILD_NUMBER,
        "licenseType": 3,
        "settings": settings,
        "openedAt": opened_at
    })
}

fn build_open_urls(st: &SessionState, base_url: &str, cfg: &Config) -> Map<String, Value> {
    let mut urls = Map::new();
    let mut keys: Vec<&String> = st.files.keys().collect();
    keys.sort();
    for rel in keys {
        let url = signed_cache_url(
            base_url,
            &st
                .meta
                .as_ref()
                .map(|m| m.doc_id.as_str())
                .unwrap_or_default(),
            rel,
            SESSION_URL_TTL_SECS,
            &cfg.cache_secret,
        );
        urls.insert(rel.clone(), Value::String(url));
    }
    urls
}

pub fn document_open_ok(
    st: &SessionState,
    base_url: &str,
    cfg: &Config,
) -> Value {
    let data = Value::Object(build_open_urls(st, base_url, cfg));
    json!({
        "type": "documentOpen",
        "data": {
            "type": "open",
            "status": "ok",
            "data": data,
            "openedAt": st.opened_at
        }
    })
}

pub fn document_open_err() -> Value {
    json!({
        "type": "documentOpen",
        "data": {
            "type": "open",
            "status": "err",
            "data": -1
        }
    })
}

fn compute_opened_at(_meta: &DocMeta) -> i64 {
    now_ms()
}

/// Kick off source download + x2t conversion in the background.
pub fn spawn_open(
    state: Arc<AppState>,
    session: Arc<Session>,
    doc_id: String,
    meta: DocMeta,
) {
    tokio::spawn(async move {
        let cfg = state.cfg.clone();
        let fetch_convert = async {
            let url = state
                .http
                .validate_url(&cfg, &meta.source_url)
                .await
                .map_err(|e| e.to_string())?;
            let bytes = state
                .http
                .fetch_bytes(&cfg, &url, cfg.max_doc_bytes)
                .await
                .map_err(|e| e.to_string())?;
            x2t::convert_to_canvas(&cfg, &meta.doc_id, &meta.ext, &meta.title, &bytes).await
        };
        let result = fetch_convert.await;

        let mut error_detail = String::new();
        let (should_send, peers, payloads, opened_at) = {
            let mut st = session.state.lock().await;
            st.opening = false;
            if st.finalized || st.finalizing {
                return;
            }
            if st.peers.is_empty() {
                // The client dropped while the document was still converting. Keep the
                // session through the normal reconnect grace period so a quick reconnect
                // can finish opening it, instead of finalizing immediately.
                st.open_failed = false;
                let need_schedule =
                    !st.finalize_scheduled && !st.finalizing && !st.finalized;
                if need_schedule {
                    st.finalize_scheduled = true;
                }
                drop(st);
                if need_schedule {
                    schedule_finalize(
                        state.clone(),
                        session.clone(),
                        doc_id.clone(),
                        cfg.close_grace,
                    );
                }
                return;
            }
            match result {
                Ok(files) => {
                    st.files = files
                        .into_iter()
                        .map(|(k, v)| (k, Arc::new(v)))
                        .collect();
                    st.opened = true;
                    st.open_failed = false;
                    st.opened_at = compute_opened_at(&meta);
                    let peers: Vec<Peer> = st.peers.values().cloned().collect();
                    let mut payloads = Vec::new();
                    for p in &peers {
                        payloads.push((p.tx.clone(), document_open_ok(&st, &p.base_url, &cfg)));
                    }
                    (true, peers, payloads, st.opened_at)
                }
                Err(e) => {
                    error_detail = e;
                    st.open_failed = true;
                    st.opened = false;
                    let peers: Vec<Peer> = st.peers.values().cloned().collect();
                    (false, peers, vec![], 0)
                }
            }
        };

        if should_send {
            for (tx, payload) in &payloads {
                send_socket_event(tx, payload);
            }
            // Notify the integrator that the document is ready for editing (status 1).
            let meta_for_cb = {
                let mut st = session.state.lock().await;
                if st.first_callback_sent {
                    None
                } else {
                    st.first_callback_sent = true;
                    st.meta
                        .as_ref()
                        .filter(|m| m.edit && m.callback_url.is_some())
                        .cloned()
                }
            };
            if let Some(m) = meta_for_cb {
                let state2 = state.clone();
                tokio::spawn(async move {
                    if let Err(e) = send_open_callback(&state2, &m).await {
                        eprintln!("[onlyoffice-lite] open callback failed: {e}");
                    }
                });
            }
            log_info(&format!(
                "document opened docid={} title={} peers={} opened_at={}",
                doc_id,
                meta.title,
                peers.len(),
                opened_at
            ));
        } else {
            let err_payload = document_open_err();
            for p in &peers {
                send_socket_event(&p.tx, &err_payload);
            }
            eprintln!(
                "[onlyoffice-lite] open failed docid={} title={}: {error_detail}",
                doc_id, meta.title
            );
            // Let a later request retry opening this document.
            remove_session_if_same(&state, &doc_id, &session).await;
        }
    });
}

fn log_info(msg: &str) {
    println!("[onlyoffice-lite] {msg}");
}

async fn remove_session_if_same(state: &Arc<AppState>, doc_id: &str, session: &Arc<Session>) {
    let mut map = state.sessions.lock().await;
    if let Some(existing) = map.get(doc_id) {
        if Arc::ptr_eq(existing, session) {
            map.remove(doc_id);
        }
    }
}

/// Schedule finalization after the last peer leaves (allows a short reconnect grace period).
pub fn schedule_finalize(
    state: Arc<AppState>,
    session: Arc<Session>,
    doc_id: String,
    delay: Duration,
) {
    tokio::spawn(async move {
        if !delay.is_zero() {
            sleep(delay).await;
        }
        let ready = {
            let mut st = session.state.lock().await;
            st.finalize_scheduled = false;
            st.peers.is_empty() && !st.finalizing && !st.finalized
        };
        if !ready {
            return;
        }
        do_finalize(state, session, doc_id).await;
    });
}

/// Explicit close from the client: finalize right away (no grace period).
pub fn spawn_finalize_now(state: Arc<AppState>, session: Arc<Session>, doc_id: String) {
    tokio::spawn(async move {
        do_finalize(state, session, doc_id).await;
    });
}

struct FinalizeSnapshot {
    meta: DocMeta,
    files: HashMap<String, Arc<Vec<u8>>>,
    changes: Vec<Value>,
    has_changes: bool,
}

async fn do_finalize(state: Arc<AppState>, session: Arc<Session>, doc_id: String) {
    let snapshot: Option<FinalizeSnapshot> = {
        let mut st = session.state.lock().await;
        if st.finalizing || st.finalized {
            return;
        }
        if !st.peers.is_empty() {
            return;
        }
        st.finalizing = true;
        if !st.opened || st.open_failed || st.meta.is_none() {
            st.finalized = true;
            st.files.clear();
            st.changes.clear();
            st.changes_bytes = 0;
            st.locks.clear();
            None
        } else {
            let meta = st.meta.clone().unwrap();
            let has_changes = !st.changes.is_empty();
            let files = std::mem::take(&mut st.files);
            let changes = std::mem::take(&mut st.changes);
            st.changes_bytes = 0;
            st.locks.clear();
            Some(FinalizeSnapshot {
                meta,
                files,
                changes,
                has_changes,
            })
        }
    };

    // Detach from the session map before any await so a fresh open creates a new session.
    remove_session_if_same(&state, &doc_id, &session).await;

    if let Some(snap) = snapshot {
        let meta = snap.meta;
        let has_callback = meta.callback_url.is_some();
        if meta.edit {
            if snap.has_changes && has_callback {
                let author_id = meta.user_id_original.clone();
                let author_name = meta.username.clone();
                let modified_ms = now_ms();
                let save_snap = SaveSnapshot {
                    meta: meta.clone(),
                    files: snap.files,
                    changes: snap.changes,
                    author_id,
                    author_name,
                    modified_ms,
                    force_save: false,
                };
                match save_and_callback(&state, save_snap).await {
                    Ok(_) => log_info(&format!(
                        "final save ok docid={} title={}",
                        meta.doc_id, meta.title
                    )),
                    Err(e) => eprintln!(
                        "[onlyoffice-lite] final save failed docid={} title={}: {e}",
                        meta.doc_id, meta.title
                    ),
                }
            } else if has_callback {
                // Close without modifications: notify integrator with status 4.
                let state2 = state.clone();
                let meta2 = meta.clone();
                tokio::spawn(async move {
                    if let Err(e) = send_status_only_callback(&state2, &meta2, 4, &meta2.user_id_original).await {
                        eprintln!(
                            "[onlyoffice-lite] close callback status 4 failed docid={}: {e}",
                            meta2.doc_id
                        );
                    }
                });
            }
        }
    }

    let mut st = session.state.lock().await;
    st.finalizing = false;
    st.finalized = true;
    st.files.clear();
    st.changes.clear();
    st.changes_bytes = 0;
    st.locks.clear();
}

struct SaveSnapshot {
    meta: DocMeta,
    files: HashMap<String, Arc<Vec<u8>>>,
    changes: Vec<Value>,
    author_id: String,
    author_name: String,
    modified_ms: i64,
    force_save: bool,
}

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

/// Run x2t reassembly, store the resulting file in the in-memory export table, and deliver
/// the signed callback to the integrator. Returns the signed download URL on success.
async fn save_and_callback(state: &Arc<AppState>, snap: SaveSnapshot) -> Result<String, String> {
    let cfg = &state.cfg;
    let ext = snap.meta.ext.clone();
    if snap.meta.save_format.is_none() {
        return Err(format!("unsupported save format: {ext}"));
    }
    let out_bytes = x2t::save_from_changes(
        cfg,
        &snap.meta.doc_id,
        &ext,
        &snap.meta.title,
        &snap.files,
        &snap.changes,
        &snap.author_id,
        &snap.author_name,
        snap.modified_ms,
    )
    .await?;
    let out_bytes = Arc::new(out_bytes);
    let export_key = format!("exp-{}", uuid::Uuid::new_v4().simple());
    let content_type = mime_guess::from_path(format!("output.{ext}"))
        .first_or_octet_stream()
        .essence_str()
        .to_string();
    let filename = if snap.meta.title.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
        snap.meta.title.clone()
    } else {
        format!("{}.{}", snap.meta.title, ext)
    };
    let ttl = cfg.export_ttl.as_secs() as i64;
    let rel = format!("output.{ext}");
    let mut url = signed_cache_url(&snap.meta.internal_base, &export_key, &rel, ttl, &cfg.cache_secret);
    url.push_str("&filename=");
    url.push_str(&rfc5987_encode(&filename));

    {
        let mut exports = state.exports.lock().await;
        exports.insert(
            export_key.clone(),
            Export {
                bytes: out_bytes.clone(),
                filename: filename.clone(),
                content_type,
                expires_at: Instant::now() + cfg.export_ttl.max(Duration::from_secs(60)),
            },
        );
    }

    // Compute history payload matching what x2t sees in result/changesHistory.json.
    let meta = &snap.meta;
    let mut editor_sha = String::new();
    if let Some(editor) = snap.files.get("Editor.bin") {
        let digest = Sha256::digest(editor.as_slice());
        editor_sha = hex::encode(digest);
    }
    let created = iso_from_secs(snap.modified_ms.div_euclid(1000));
    let history = json!({
        "serverVersion": BUILD_VERSION,
        "changes": [{
            "documentSha256": editor_sha,
            "created": created,
            "user": { "id": snap.author_id, "name": snap.author_name }
        }]
    });
    let action_type = if snap.force_save { 1 } else { 0 };
    let mut payload = json!({
        "key": meta.doc_id,
        "status": if snap.force_save { 6 } else { 2 },
        "users": [snap.author_id],
        "actions": [{ "type": action_type, "userid": snap.author_id }],
        "url": url.clone(),
        "history": history,
        "lastsave": created,
        "notmodified": false,
        "userdata": meta.user_id_original
    });
    if snap.force_save {
        payload["forcesavetype"] = json!(1);
    }

    let result = deliver_callback(state, meta, &payload).await;
    match result {
        Ok(_) => {
            // Integrator has fetched the file during the callback; free it shortly after.
            let mut exports = state.exports.lock().await;
            if let Some(e) = exports.get_mut(&export_key) {
                e.expires_at = Instant::now() + Duration::from_secs(10);
            }
            // best-effort cleanup of stale entries
            exports.retain(|_, e| e.expires_at > Instant::now());
            Ok(url)
        }
        Err(e) => {
            let mut exports = state.exports.lock().await;
            exports.remove(&export_key);
            Err(e)
        }
    }
}

async fn deliver_callback(
    state: &Arc<AppState>,
    meta: &DocMeta,
    payload: &Value,
) -> Result<Value, String> {
    let cb_url = meta
        .callback_url
        .as_deref()
        .ok_or_else(|| "no callbackUrl configured".to_string())?;
    let cfg = &state.cfg;
    let parsed = state
        .http
        .validate_url(cfg, cb_url)
        .await
        .map_err(|e| format!("callback url rejected: {e}"))?;
    // Sign with the integrator's own secret (may differ per consumer on a shared instance).
    let signing_secret = if meta.jwt_secret.is_empty() {
        cfg.jwt_secret.as_str()
    } else {
        meta.jwt_secret.as_str()
    };
    let token = jwt::sign_token(signing_secret, payload)?;
    let mut body = payload.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("token".to_string(), Value::String(token.clone()));
    }
    state
        .http
        .post_callback(cfg, &parsed, &token, &body)
        .await
        .map_err(|e| format!("callback delivery failed: {e}"))
}

async fn send_open_callback(state: &Arc<AppState>, meta: &DocMeta) -> Result<(), String> {
    let payload = json!({
        "key": meta.doc_id,
        "status": 1,
        "users": [meta.user_id_original],
        "actions": [{ "type": 0, "userid": meta.user_id_original }],
        "notmodified": false
    });
    deliver_callback(state, meta, &payload).await.map(|_| ())
}

async fn send_status_only_callback(
    state: &Arc<AppState>,
    meta: &DocMeta,
    status: i64,
    user_id: &str,
) -> Result<(), String> {
    let payload = json!({
        "key": meta.doc_id,
        "status": status,
        "users": [user_id],
        "actions": [{ "type": 0, "userid": user_id }],
        "lastsave": util::iso_now(),
        "notmodified": false
    });
    deliver_callback(state, meta, &payload).await.map(|_| ())
}

/// Handle `forceSaveStart`: acknowledge immediately, run x2t + callback in background,
/// then report `forceSave` to the requesting connection.
pub async fn handle_force_save(
    state: Arc<AppState>,
    session: Arc<Session>,
    peer: Peer,
) {
    enum StartResult {
        Begun {
            meta: DocMeta,
            files: HashMap<String, Arc<Vec<u8>>>,
            changes: Vec<Value>,
            time: i64,
        },
        Refused(i64),
        Silent,
    }

    let start = {
        let mut st = session.state.lock().await;
        st.last_activity = Instant::now();
        let meta = match st.meta.clone() {
            Some(m) if m.edit => m,
            Some(_) => {
                send_socket_event(
                    &peer.tx,
                    &json!({ "type": "forceSaveStart", "messages": { "code": 3 } }),
                );
                return;
            }
            None => return,
        };
        if st.force_saving {
            send_socket_event(
                &peer.tx,
                &json!({ "type": "forceSaveStart", "messages": { "code": 3 } }),
            );
            return;
        }
        if st.changes.is_empty() {
            send_socket_event(
                &peer.tx,
                &json!({ "type": "forceSaveStart", "messages": { "code": 4 } }),
            );
            return;
        }
        if meta.callback_url.is_none() {
            send_socket_event(
                &peer.tx,
                &json!({ "type": "forceSaveStart", "messages": { "code": 3 } }),
            );
            return;
        }
        st.force_saving = true;
        let time = now_ms();
        st.force_time = time;
        let files = st.files.clone();
        let changes = st.changes.clone();
        StartResult::Begun {
            meta,
            files,
            changes,
            time,
        }
    };

    let (meta, files, changes, time) = match start {
        StartResult::Begun {
            meta,
            files,
            changes,
            time,
        } => (meta, files, changes, time),
        _ => return,
    };

    // Tell the UI the force-save has started (must precede the forceSave result).
    send_socket_event(
        &peer.tx,
        &json!({ "type": "forceSaveStart", "messages": { "code": 0, "time": time } }),
    );

    let tx = peer.tx.clone();
    tokio::spawn(async move {
        let snap = SaveSnapshot {
            meta: meta.clone(),
            files,
            changes,
            author_id: meta.user_id_original.clone(),
            author_name: meta.username.clone(),
            modified_ms: time,
            force_save: true,
        };
        let result = save_and_callback(&state, snap).await;
        {
            let mut st = session.state.lock().await;
            st.force_saving = false;
        }
        let success = result.is_ok();
        match &result {
            Ok(_) => log_info(&format!(
                "force save ok docid={} title={} time={time}",
                meta.doc_id, meta.title
            )),
            Err(e) => eprintln!(
                "[onlyoffice-lite] force save failed docid={} title={}: {e}",
                meta.doc_id, meta.title
            ),
        }
        send_socket_event(
            &tx,
            &json!({
                "type": "forceSave",
                "messages": { "type": 1, "time": time, "success": success }
            }),
        );
    });
}

/// Reaper: free expired exports and finalize/clean abandoned no-peer sessions.
pub async fn reap_loop(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        {
            let mut exports = state.exports.lock().await;
            let now = Instant::now();
            exports.retain(|_, e| e.expires_at > now);
        }
        let candidates: Vec<(String, Arc<Session>)> = {
            let map = state.sessions.lock().await;
            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        for (doc_id, session) in candidates {
            let action = {
                let mut st = session.state.lock().await;
                if st.finalizing || st.finalized {
                    None
                } else if st.peers.is_empty() && st.last_activity.elapsed() > state.cfg.session_idle_ttl {
                    Some(())
                } else if !st.opened && !st.opening && st.open_failed && st.last_activity.elapsed() > Duration::from_secs(60) {
                    // failed open sitting around with no peers
                    st.finalized = true;
                    st.files.clear();
                    st.changes.clear();
                    st.changes_bytes = 0;
                    st.locks.clear();
                    None
                } else {
                    None
                }
            };
            if action.is_some() {
                // No clients remain; run the normal finalization path so any pending
                // state is released and the session is detached from the map.
                do_finalize(state.clone(), session, doc_id).await;
            }
        }
        // Drop finalized sessions that no peer references anymore.
        let finals: Vec<String> = {
            let map = state.sessions.lock().await;
            map.iter()
                .filter(|(_, s)| {
                    // sync try_lock avoids blocking; if lock busy, skip this pass
                    match s.state.try_lock() {
                        Ok(st) => st.finalized && st.peers.is_empty(),
                        Err(_) => false,
                    }
                })
                .map(|(k, _)| k.clone())
                .collect()
        };
        if !finals.is_empty() {
            let mut map = state.sessions.lock().await;
            for k in finals {
                map.remove(&k);
            }
        }
    }
}

/// Build the signed URL for an uploaded image under the doc's session cache.
pub fn upload_media_url(
    cfg: &Config,
    base_url: &str,
    doc_id: &str,
    rel: &str,
) -> String {
    signed_cache_url(base_url, doc_id, rel, SESSION_URL_TTL_SECS, &cfg.cache_secret)
}

/// Helper to extract extension from an uploaded filename/content-type.
pub fn media_extension(filename: Option<&str>, content_type: Option<&str>) -> Option<&'static str> {
    let allowed = [
        ("jpg", "jpg"),
        ("jpeg", "jpg"),
        ("jpe", "jpg"),
        ("jfif", "jpg"),
        ("jif", "jpg"),
        ("png", "png"),
        ("gif", "gif"),
        ("bmp", "bmp"),
        ("svg", "svg"),
        ("tiff", "tiff"),
        ("tif", "tiff"),
        ("webp", "webp"),
        ("heic", "heic"),
        ("heif", "heif"),
        ("avif", "avif"),
    ];
    if let Some(name) = filename {
        if let Some((_, ext)) = name.rsplit_once('.') {
            let e = ext.to_ascii_lowercase();
            for (k, v) in allowed {
                if k == e {
                    return Some(v);
                }
            }
        }
    }
    if let Some(ct) = content_type {
        let ct = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        let map = [
            ("image/jpeg", "jpg"),
            ("image/jpg", "jpg"),
            ("image/png", "png"),
            ("image/gif", "gif"),
            ("image/bmp", "bmp"),
            ("image/svg+xml", "svg"),
            ("image/tiff", "tiff"),
            ("image/webp", "webp"),
            ("image/heic", "heic"),
            ("image/heif", "heif"),
            ("image/avif", "avif"),
        ];
        for (k, v) in map {
            if ct == k {
                return Some(v);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_extension_detects() {
        assert_eq!(media_extension(Some("photo.JPG"), None), Some("jpg"));
        assert_eq!(media_extension(None, Some("image/png")), Some("png"));
        assert_eq!(media_extension(Some("x.exe"), None), None);
    }

    #[test]
    fn rfc5987_encodes_non_ascii() {
        assert_eq!(rfc5987_encode("a b.docx"), "a%20b.docx");
        assert!(rfc5987_encode("報告.docx").contains('%'));
    }
}
