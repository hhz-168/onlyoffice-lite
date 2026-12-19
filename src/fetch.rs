use std::net::IpAddr;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::redirect::Policy;
use reqwest::Url;

use crate::config::Config;

#[derive(Clone)]
pub struct FetchClient {
    client: reqwest::Client,
}

#[derive(Debug)]
pub enum FetchError {
    InvalidUrl(String),
    Blocked(String),
    Http(String),
    TooLarge(usize),
    Io(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::InvalidUrl(e) => write!(f, "invalid url: {e}"),
            FetchError::Blocked(e) => write!(f, "blocked url: {e}"),
            FetchError::Http(e) => write!(f, "http error: {e}"),
            FetchError::TooLarge(n) => write!(f, "document too large (limit {n} bytes)"),
            FetchError::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for FetchError {}

impl FetchClient {
    pub fn new(cfg: &Config) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .user_agent("onlyoffice-lite/0.1")
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(cfg.fetch_timeout.max(Duration::from_secs(60)))
            .pool_max_idle_per_host(8)
            .build()
            .map_err(|e| format!("build http client: {e}"))?;
        Ok(Self { client })
    }

    /// Validate scheme, host allow-list and resolved IP ranges (SSRF protection).
    pub async fn validate_url(&self, cfg: &Config, raw: &str) -> Result<Url, FetchError> {
        let url = Url::parse(raw).map_err(|e| FetchError::InvalidUrl(e.to_string()))?;
        let scheme = url.scheme().to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(FetchError::InvalidUrl(format!("unsupported scheme {scheme}")));
        }
        let host = url
            .host_str()
            .ok_or_else(|| FetchError::InvalidUrl("missing host".into()))?
            .trim_matches(|c| c == '[' || c == ']')
            .to_ascii_lowercase();
        if host.is_empty() {
            return Err(FetchError::InvalidUrl("empty host".into()));
        }

        // Explicit trusted host allow-list (Docker service names, integrator host, ...).
        if cfg.allow_fetch_hosts.iter().any(|h| h == &host) {
            return Ok(url);
        }

        let port = url.port_or_known_default().unwrap_or(if scheme == "https" { 443 } else { 80 });

        let ips: Vec<IpAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![ip]
        } else {
            let addrs = tokio::net::lookup_host((host.as_str(), port))
                .await
                .map_err(|e| FetchError::Blocked(format!("dns resolve {host}: {e}")))?;
            addrs.map(|a| a.ip()).collect()
        };
        if ips.is_empty() {
            return Err(FetchError::Blocked(format!("host {host} did not resolve")));
        }
        for ip in ips {
            if is_blocked_ip(ip, cfg.allow_private_ip) {
                return Err(FetchError::Blocked(format!(
                    "host {host} resolves to disallowed address {ip} (set OO_LITE_ALLOW_PRIVATE_IP / OO_LITE_ALLOW_FETCH_HOSTS if intentional)"
                )));
            }
        }
        Ok(url)
    }

    /// Download the source document with a hard byte limit.
    pub async fn fetch_bytes(
        &self,
        cfg: &Config,
        url: &Url,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FetchError> {
        let resp = self
            .client
            .get(url.clone())
            .timeout(cfg.fetch_timeout)
            .send()
            .await
            .map_err(|e| FetchError::Http(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(FetchError::Http(format!("GET {url} returned {status}")));
        }
        if let Some(len) = resp.content_length() {
            if len as usize > max_bytes {
                return Err(FetchError::TooLarge(max_bytes));
            }
        }
        let mut out: Vec<u8> = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| FetchError::Http(e.to_string()))?;
            if out.len() + chunk.len() > max_bytes {
                return Err(FetchError::TooLarge(max_bytes));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// POST a JSON callback with a Bearer JWT and bounded retries. Returns parsed JSON body.
    pub async fn post_callback(
        &self,
        cfg: &Config,
        url: &Url,
        token: &str,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value, FetchError> {
        let attempts = cfg.callback_retries.max(1);
        let mut last_err = String::new();
        for attempt in 0..attempts {
            let resp = self
                .client
                .post(url.clone())
                .timeout(cfg.callback_timeout)
                .header("Authorization", format!("Bearer {token}"))
                .header("Content-Type", "application/json")
                .json(payload)
                .send()
                .await;
            match resp {
                Ok(r) => {
                    let status = r.status();
                    let text = r.text().await.unwrap_or_default();
                    if status.is_success() {
                        match serde_json::from_str::<serde_json::Value>(&text) {
                            Ok(v) => {
                                if let Some(err) = v.get("error").and_then(|e| e.as_i64()) {
                                    if err != 0 {
                                        last_err = format!("callback application error={err}: {text}");
                                    } else {
                                        return Ok(v);
                                    }
                                } else {
                                    return Ok(v);
                                }
                            }
                            Err(_) => {
                                // Non-JSON 2xx reply (some integrators return plain text/empty).
                                return Ok(serde_json::json!({ "error": 0, "raw": text }));
                            }
                        }
                    } else if status.as_u16() == 408 || status.as_u16() == 429 || status.is_server_error() {
                        last_err = format!("callback HTTP {status}: {text}");
                    } else {
                        // Client errors (e.g. 403 bad token) will not succeed on retry.
                        return Err(FetchError::Http(format!("callback HTTP {status}: {text}")));
                    }
                }
                Err(e) => {
                    last_err = format!("callback request failed: {e}");
                }
            }
            if attempt + 1 < attempts {
                tokio::time::sleep(Duration::from_millis(400 * (attempt as u64 + 1))).await;
            }
        }
        Err(FetchError::Http(last_err))
    }
}

fn is_blocked_ip(ip: IpAddr, allow_private: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            if v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
            {
                return true;
            }
            // 0.0.0.0/8 "this network"
            if o[0] == 0 {
                return true;
            }
            // Carrier-grade NAT 100.64.0.0/10 treated as private
            let cgn = o[0] == 100 && (o[1] & 0xC0) == 64;
            if cgn && !allow_private {
                return true;
            }
            if v4.is_private() && !allow_private {
                return true;
            }
            false
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
            {
                return true;
            }
            let seg = v6.segments();
            // link-local fe80::/10
            if (seg[0] & 0xffc0) == 0xfe80 {
                return true;
            }
            // unique local fc00::/7
            if (seg[0] & 0xfe00) == 0xfc00 && !allow_private {
                return true;
            }
            // IPv4-mapped ::ffff:a.b.c.d
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(v4), allow_private);
            }
            // IPv4-compatible ::a.b.c.d (deprecated)
            if seg[0..6].iter().all(|s| *s == 0) && (seg[6] != 0 || seg[7] != 0) {
                let o = [
                    (seg[6] >> 8) as u8,
                    (seg[6] & 0xff) as u8,
                    (seg[7] >> 8) as u8,
                    (seg[7] & 0xff) as u8,
                ];
                return is_blocked_ip(IpAddr::V4(std::net::Ipv4Addr::from(o)), allow_private);
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn blocks_loopback_and_metadata() {
        assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), true));
        assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), true));
        assert!(is_blocked_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), false));
        assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), true));
        assert!(!is_blocked_ip(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), false));
        assert!(is_blocked_ip(IpAddr::V6(Ipv6Addr::LOCALHOST), true));
        assert!(is_blocked_ip(
            IpAddr::V6("::ffff:127.0.0.1".parse::<Ipv6Addr>().unwrap()),
            true
        ));
    }
}
