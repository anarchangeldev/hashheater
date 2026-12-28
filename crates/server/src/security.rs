//! Request guards for the local API.
//!
//! - **Host check** — blocks DNS-rebinding: a malicious site can't point its
//!   own hostname at 127.0.0.1 and read our API, because its Host header
//!   won't be on the allow list.
//! - **Origin check** — browsers send Origin on cross-site requests and on
//!   every WebSocket; foreign origins are refused.
//! - **Bearer token** — required for anything that changes state. Header
//!   only, never in the URL (URLs end up in logs and history).

use axum::http::{header, HeaderMap, StatusCode};
use rand::RngCore;
use std::path::Path;

#[derive(Debug)]
pub struct Guard {
    /// Lowercase host names (without port) we answer to.
    allowed_hosts: Vec<String>,
    token: String,
    /// LAN mode: also accept raw IP addresses as Host. DNS rebinding needs a
    /// host *name* the attacker controls, so IP literals are safe to allow.
    allow_ip_hosts: std::sync::atomic::AtomicBool,
}

impl Guard {
    pub fn new(mut allowed_hosts: Vec<String>, token: String) -> Self {
        for h in ["localhost", "127.0.0.1", "[::1]", "tauri.localhost"] {
            allowed_hosts.push(h.into());
        }
        let allowed_hosts = allowed_hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect();
        Self { allowed_hosts, token, allow_ip_hosts: false.into() }
    }

    /// Also answer to `<this host>.local` (only reachable once the fleet is on).
    pub fn with_host_name(mut self, host_name: &str) -> Self {
        let local = format!("{}.local", host_name.replace(' ', "-")).to_ascii_lowercase();
        self.allowed_hosts.push(local);
        self
    }

    /// Fleet on: also accept IP-literal hosts (LAN clients use the IP).
    pub fn set_lan(&self, on: bool) {
        self.allow_ip_hosts.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    fn host_ok(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        // Strip the port: "[::1]:7878" → "[::1]", "localhost:7878" → "localhost".
        let name = if host.starts_with('[') {
            host.split_inclusive(']').next().unwrap_or(&host).to_string()
        } else {
            host.split(':').next().unwrap_or(&host).to_string()
        };
        if self.allow_ip_hosts.load(std::sync::atomic::Ordering::Relaxed)
            && name.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok()
        {
            return true;
        }
        self.allowed_hosts.contains(&name)
    }

    /// Host + Origin checks, for every request.
    pub fn check_origin(&self, headers: &HeaderMap) -> Result<(), (StatusCode, &'static str)> {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
        if !self.host_ok(host) {
            return Err((StatusCode::FORBIDDEN, "unknown host"));
        }
        if let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
            let origin_host = origin.split("://").nth(1).unwrap_or("");
            if origin != "null" && !self.host_ok(origin_host) {
                return Err((StatusCode::FORBIDDEN, "foreign origin"));
            }
        }
        Ok(())
    }

    /// Token check, for state-changing requests.
    pub fn check_token(&self, headers: &HeaderMap) -> Result<(), (StatusCode, &'static str)> {
        let given = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("");
        if constant_time_eq(given.as_bytes(), self.token.as_bytes()) {
            Ok(())
        } else {
            Err((StatusCode::UNAUTHORIZED, "missing or wrong API token"))
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn generate_token() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Read the token from `path`, or create one. The file is only readable by
/// the current user on Unix.
pub fn load_or_create_token(path: &Path) -> anyhow::Result<String> {
    if let Ok(t) = std::fs::read_to_string(path) {
        let t = t.trim().to_string();
        if t.len() >= 32 {
            return Ok(t);
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let token = generate_token();
    std::fs::write(path, &token)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(k.clone(), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn hosts() {
        let g = Guard::new(vec!["my-pc.local".into()], "t".repeat(32));
        assert!(g.check_origin(&headers(&[(header::HOST, "localhost:7878")])).is_ok());
        assert!(g.check_origin(&headers(&[(header::HOST, "[::1]:7878")])).is_ok());
        assert!(g.check_origin(&headers(&[(header::HOST, "MY-PC.local:7878")])).is_ok());
        assert!(g.check_origin(&headers(&[(header::HOST, "evil.example:7878")])).is_err());
        assert!(g.check_origin(&headers(&[])).is_err());
    }

    #[test]
    fn lan_accepts_ip_literals_but_not_foreign_names() {
        let local = Guard::new(vec![], "t".repeat(32));
        assert!(local.check_origin(&headers(&[(header::HOST, "192.168.1.20:7878")])).is_err());
        let lan = Guard::new(vec![], "t".repeat(32)).with_host_name("Office PC");
        lan.set_lan(true);
        assert!(lan.check_origin(&headers(&[(header::HOST, "192.168.1.20:7878")])).is_ok());
        assert!(lan.check_origin(&headers(&[(header::HOST, "[fe80::1]:7878")])).is_ok());
        assert!(lan.check_origin(&headers(&[(header::HOST, "office-pc.local:7878")])).is_ok());
        assert!(lan.check_origin(&headers(&[(header::HOST, "evil.example:7878")])).is_err());
    }

    #[test]
    fn origins() {
        let g = Guard::new(vec![], "t".repeat(32));
        let ok = headers(&[(header::HOST, "localhost:7878"), (header::ORIGIN, "http://localhost:5173")]);
        assert!(g.check_origin(&ok).is_ok());
        let evil = headers(&[(header::HOST, "localhost:7878"), (header::ORIGIN, "https://evil.example")]);
        assert!(g.check_origin(&evil).is_err());
    }

    #[test]
    fn tokens() {
        let g = Guard::new(vec![], "a".repeat(48));
        let good = format!("Bearer {}", "a".repeat(48));
        assert!(g.check_token(&headers(&[(header::AUTHORIZATION, &good)])).is_ok());
        assert!(g.check_token(&headers(&[(header::AUTHORIZATION, "Bearer nope")])).is_err());
        assert!(g.check_token(&headers(&[])).is_err());
        assert_eq!(generate_token().len(), 48);
    }
}
