use std::env;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Config {
    pub bind: String,
    pub port: u16,

    /// Primary secret for HS256 JWTs (same value as the integrator's Document Server JWT secret).
    pub jwt_secret: String,
    /// All accepted HS256 JWT secrets, primary first. Allows one shared instance to serve
    /// multiple integrators that each use their own secret.
    pub jwt_secrets: Vec<String>,
    /// Secret used for nginx-compatible `secure_link` signatures on /cache/files URLs.
    pub cache_secret: String,

    /// Root directory holding web-apps, sdkjs, fonts, dictionaries and document-formats.
    pub assets_dir: PathBuf,
    pub web_apps_dir: PathBuf,
    pub sdkjs_dir: PathBuf,
    pub fonts_dir: PathBuf,
    pub dictionaries_dir: PathBuf,
    pub formats_file: PathBuf,

    /// Directory containing the x2t binary and its shared libraries/data files.
    pub x2t_dir: PathBuf,
    pub x2t_bin: PathBuf,
    /// Directory with server-side TrueType fonts (passed to x2t as m_sFontDir).
    pub font_dir: PathBuf,
    /// Directory with presentation themes (passed to x2t as m_sThemeDir).
    pub theme_dir: PathBuf,

    /// URL where users can obtain the Corresponding Source of this service (AGPL-3.0 §13).
    /// Shown on the `/about` page; strongly recommended in any network deployment.
    pub source_url: Option<String>,
    /// Directory with license/notice files included in the image.
    pub licenses_dir: PathBuf,

    /// URL the browser uses to load this service. Derived from request headers when unset.
    pub public_url: Option<String>,
    /// URL other containers use to reach this service in signed cache URLs.
    /// Defaults to public_url, then the browser-derived origin.
    pub internal_url: Option<String>,

    /// Cache-busting prefix for versioned static asset URLs (e.g. `10.0.0-lite`).
    pub version: String,

    /// SSRF controls for fetching the source document and pushing callbacks.
    pub allow_private_ip: bool,
    /// Explicit extra host allow-list (case-insensitive), e.g. `["webmaila"]`.
    pub allow_fetch_hosts: Vec<String>,

    pub max_doc_bytes: usize,
    pub max_upload_bytes: usize,
    pub max_total_changes_bytes: usize,
    pub max_sessions: usize,
    pub x2t_timeout: Duration,
    pub fetch_timeout: Duration,
    pub callback_timeout: Duration,
    pub export_ttl: Duration,
    pub session_idle_ttl: Duration,
    pub callback_retries: usize,
    /// Grace period for reconnects after the last WebSocket drops before finalizing a session.
    pub close_grace: Duration,
}

fn env_str(name: &str) -> Option<String> {
    env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn env_usize(name: &str, default: usize) -> usize {
    env_str(name).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn env_bool(name: &str, default: bool) -> bool {
    match env_str(name).map(|v| v.to_ascii_lowercase()) {
        Some(v) => matches!(v.as_str(), "1" | "true" | "yes" | "on" | "y"),
        None => default,
    }
}

fn env_url(name: &str) -> Option<String> {
    env_str(name).map(|v| v.trim_end_matches('/').to_string())
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        // Accept one or more comma-separated secrets so a shared instance can serve
        // integrators that each use a different JWT secret. The first secret is the
        // primary one (used as fallback signing key / cache secret default).
        let mut jwt_secrets: Vec<String> = Vec::new();
        for name in ["OO_LITE_JWT_SECRET", "JWT_SECRET", "OO_LITE_JWT_SECRETS"] {
            if let Some(v) = env_str(name) {
                for s in v.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    if !jwt_secrets.iter().any(|x| x == s) {
                        jwt_secrets.push(s.to_string());
                    }
                }
            }
        }
        let jwt_secret = jwt_secrets.first().cloned().ok_or_else(|| {
            "missing JWT secret (set OO_LITE_JWT_SECRET or OO_LITE_JWT_SECRETS)".to_string()
        })?;
        let cache_secret = env_str("OO_LITE_CACHE_SECRET")
            .or_else(|| env_str("CACHE_SECRET"))
            .unwrap_or_else(|| jwt_secret.clone());

        let assets_dir = PathBuf::from(env_str("OO_LITE_ASSETS_DIR").unwrap_or_else(|| "/opt/onlyoffice".into()));
        let x2t_dir = PathBuf::from(
            env_str("OO_LITE_X2T_DIR")
                .unwrap_or_else(|| "/opt/onlyoffice/server/FileConverter/bin".into()),
        );
        let x2t_bin = env_str("OO_LITE_X2T_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| x2t_dir.join("x2t"));
        let font_dir = PathBuf::from(env_str("OO_LITE_FONT_DIR").unwrap_or_else(|| "/usr/share/fonts".into()));
        let theme_dir = PathBuf::from(
            env_str("OO_LITE_THEME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| assets_dir.join("sdkjs").join("slide").join("themes")),
        );

        let allow_fetch_hosts = env_str("OO_LITE_ALLOW_FETCH_HOSTS")
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let bind = env_str("OO_LITE_BIND").unwrap_or_else(|| "0.0.0.0".into());
        let port = env_str("OO_LITE_PORT")
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(80);

        Ok(Self {
            bind,
            port,
            jwt_secret,
            jwt_secrets,
            cache_secret,
            web_apps_dir: assets_dir.join("web-apps"),
            sdkjs_dir: assets_dir.join("sdkjs"),
            fonts_dir: assets_dir.join("fonts"),
            dictionaries_dir: assets_dir.join("dictionaries"),
            licenses_dir: assets_dir.join("licenses"),
            formats_file: assets_dir
                .join("document-formats")
                .join("onlyoffice-docs-formats.json"),
            x2t_bin,
            x2t_dir,
            font_dir,
            theme_dir,
            public_url: env_url("OO_LITE_PUBLIC_URL"),
            source_url: env_url("OO_LITE_SOURCE_URL"),
            internal_url: env_url("OO_LITE_INTERNAL_URL"),
            version: env_str("OO_LITE_VERSION").unwrap_or_else(|| "10.0.0-lite".into()),
            assets_dir,
            allow_private_ip: env_bool("OO_LITE_ALLOW_PRIVATE_IP", false),
            allow_fetch_hosts,
            max_doc_bytes: env_usize("OO_LITE_MAX_DOC_BYTES", 128 * 1024 * 1024),
            max_upload_bytes: env_usize("OO_LITE_MAX_UPLOAD_BYTES", 25 * 1024 * 1024),
            max_total_changes_bytes: env_usize("OO_LITE_MAX_CHANGES_BYTES", 150 * 1024 * 1024),
            max_sessions: env_usize("OO_LITE_MAX_SESSIONS", 32),
            x2t_timeout: Duration::from_secs(env_usize("OO_LITE_X2T_TIMEOUT_SECS", 60) as u64),
            fetch_timeout: Duration::from_secs(env_usize("OO_LITE_FETCH_TIMEOUT_SECS", 30) as u64),
            callback_timeout: Duration::from_secs(env_usize("OO_LITE_CALLBACK_TIMEOUT_SECS", 20) as u64),
            export_ttl: Duration::from_secs(env_usize("OO_LITE_EXPORT_TTL_SECS", 600) as u64),
            session_idle_ttl: Duration::from_secs(env_usize("OO_LITE_SESSION_IDLE_TTL_SECS", 900) as u64),
            callback_retries: env_usize("OO_LITE_CALLBACK_RETRIES", 3),
            // Must comfortably exceed the client's reconnect delay (2s) + handshake so a
            // brief network drop can re-attach to the same in-memory session instead of
            // racing with finalization.
            close_grace: Duration::from_millis(env_usize("OO_LITE_CLOSE_GRACE_MS", 30_000) as u64),
        })
    }
}
