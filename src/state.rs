use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};

use crate::config::Config;
use crate::fetch::FetchClient;

pub struct AppState {
    pub cfg: Arc<Config>,
    pub http: FetchClient,
    pub sessions: Mutex<HashMap<String, Arc<Session>>>,
    pub exports: Mutex<HashMap<String, Export>>,
}

pub struct Export {
    pub bytes: Arc<Vec<u8>>,
    pub filename: String,
    pub content_type: String,
    /// None until sent to the integrator; set to expiry after callback acknowledgement.
    pub expires_at: Instant,
}

#[derive(Clone, Debug)]
pub struct DocMeta {
    pub doc_id: String,
    pub title: String,
    pub ext: String,
    pub doc_type: String,
    pub edit: bool,
    pub source_url: String,
    pub callback_url: Option<String>,
    pub user_id_original: String,
    pub username: String,
    pub lang: Option<String>,
    /// Editor canvas code (8193/8194/8195).
    pub open_format: i64,
    /// Original format code used when reassembling the edited document.
    pub save_format: Option<i64>,
    /// Base URL reachable from this service / the integrator for callback result URLs.
    pub internal_base: String,
    pub token: String,
    /// JWT secret that verified this document's session. Callbacks and session tokens
    /// are signed with it so a shared instance can serve integrators with distinct secrets.
    pub jwt_secret: String,
}

#[derive(Clone)]
pub struct Peer {
    pub conn_id: String,
    pub tx: mpsc::UnboundedSender<String>,
    pub user_id_original: String,
    pub user_id_unique: String,
    pub username: String,
    pub index_user: i64,
    pub view: bool,
    pub base_url: String,
}

pub struct Session {
    pub doc_id: String,
    pub state: Mutex<SessionState>,
}

pub struct SessionState {
    pub meta: Option<DocMeta>,
    pub peers: HashMap<String, Peer>,
    pub opened: bool,
    pub opening: bool,
    pub open_failed: bool,
    pub files: HashMap<String, Arc<Vec<u8>>>,
    pub changes: Vec<Value>,
    pub changes_bytes: usize,
    pub locks: HashMap<String, Value>,
    pub created_at: Instant,
    pub last_activity: Instant,
    pub opened_at: i64,
    pub finalizing: bool,
    pub finalized: bool,
    pub finalize_scheduled: bool,
    pub force_saving: bool,
    pub force_time: i64,
    pub first_callback_sent: bool,
    /// Connection ids issued for this session, used to recognize reconnects.
    pub known_conn_ids: Vec<String>,
}

impl SessionState {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            meta: None,
            peers: HashMap::new(),
            opened: false,
            opening: false,
            open_failed: false,
            files: HashMap::new(),
            changes: Vec::new(),
            changes_bytes: 0,
            locks: HashMap::new(),
            created_at: now,
            last_activity: now,
            opened_at: 0,
            finalizing: false,
            finalized: false,
            finalize_scheduled: false,
            force_saving: false,
            force_time: 0,
            first_callback_sent: false,
            known_conn_ids: Vec::new(),
        }
    }

    pub fn participants(&self) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .peers
            .values()
            .map(|p| {
                json!({
                    "id": p.user_id_unique,
                    "idOriginal": p.user_id_original,
                    "username": p.username,
                    "indexUser": p.index_user,
                    "view": p.view,
                    "connectionId": p.conn_id,
                    "isCloseCoAuthoring": false,
                    "isLiveViewer": false,
                    "encrypted": false
                })
            })
            .collect();
        out.sort_by(|a, b| a["connectionId"].as_str().cmp(&b["connectionId"].as_str()));
        out
    }

    /// Locks in the shape the client expects: object map for word, array for cell/slide.
    pub fn locks_for_client(&self, doc_type: &str) -> Value {
        if doc_type == "word" {
            let mut map = serde_json::Map::new();
            for (k, v) in &self.locks {
                map.insert(k.clone(), v.clone());
            }
            Value::Object(map)
        } else {
            let mut list: Vec<Value> = self.locks.values().cloned().collect();
            list.sort_by(|a, b| {
                let ka = a["block"]["guid"].as_str().or_else(|| a["block"].as_str()).unwrap_or("");
                let kb = b["block"]["guid"].as_str().or_else(|| b["block"].as_str()).unwrap_or("");
                ka.cmp(kb)
            });
            Value::Array(list)
        }
    }

    pub fn truncated_changes_bytes(&self, keep: usize) -> usize {
        self.changes
            .iter()
            .take(keep)
            .map(|v| serde_json::to_string(v).map(|s| s.len()).unwrap_or(0))
            .sum()
    }
}

/// Wrap a JSON payload as an Engine.IO/Socket.IO event packet: `42["message", {...}]`.
pub fn socket_event_packet(payload: &Value) -> String {
    let arr = Value::Array(vec![Value::String("message".to_string()), payload.clone()]);
    format!("42{}", serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into()))
}

pub fn send_socket_event(tx: &mpsc::UnboundedSender<String>, payload: &Value) {
    let _ = tx.send(socket_event_packet(payload));
}

pub fn send_socket_raw(tx: &mpsc::UnboundedSender<String>, raw: &str) {
    let _ = tx.send(raw.to_string());
}
