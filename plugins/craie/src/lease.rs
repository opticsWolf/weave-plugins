// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Code-database lease lifecycle for loaded Craie projects (§10.2, §10.5).
//!
//! When a repository enables `[okfgraph]` in `.coderadar.toml` and an `okf
//! serve` owner is running for that code database, Craie acquires a lease
//! (`POST /leases`), renews it every 20 s (`POST /leases/{id}/renew`) while
//! the project stays loaded, and releases it explicitly
//! (`DELETE /leases/{id}`) on project eviction or shutdown.
//!
//! When `[okfgraph]` is disabled or no live owner responds, acquiring a lease
//! is a clean no-op so offline and non-OKF repositories work unchanged.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use core_indexer::graph::OkfgraphConfig;
use serde_json::{json, Value as Json};

/// Default lease renewal interval (§10.2: renew every 20 s).
pub const DEFAULT_LEASE_RENEW: Duration = Duration::from_secs(20);

/// Floor for computed renewal intervals (allows fast stub tests with short TTL).
const MIN_LEASE_RENEW: Duration = Duration::from_millis(20);

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const TOKEN_ENV: &str = "OKFGRAPH_TOKEN";

/// A held lease against a repository's `okf serve` code database.
///
/// Dropping or calling [`CodeDbLease::release`] stops the renewal thread and
/// sends `DELETE /leases/{id}` synchronously.
pub struct CodeDbLease {
    id: String,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl CodeDbLease {
    /// Try to acquire a lease for *root*'s configured OKFgraph code database.
    ///
    /// Returns `None` without error when `[okfgraph]` is disabled, no live
    /// owner is discoverable/reachable, or the owner does not support leases.
    pub fn acquire(root: &Path, renew_cap: Duration) -> Option<Self> {
        let loaded = core_indexer::config_activation::load_root_config(root).ok()?;
        let config = &loaded.config.okfgraph;
        if !config.enabled {
            return None;
        }
        Self::acquire_for_config(root, config, renew_cap)
    }

    fn acquire_for_config(root: &Path, config: &OkfgraphConfig, renew_cap: Duration) -> Option<Self> {
        let db_path = resolve_db_path(root, config);
        let (base_url, token) = discover_owner(root, &db_path, config)?;
        let client = LeaseClient::new(base_url, token)?;

        let body = json!({
            "client": "craie",
            "pid": std::process::id(),
        });
        let (status, data) = client.request("POST", "/leases", Some(&body)).ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        let id = data.get("lease_id").and_then(Json::as_str)?.to_string();
        let ttl = data.get("ttl").and_then(Json::as_f64).unwrap_or(60.0);
        let every = renew_interval(ttl, renew_cap);

        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let renew_id = id.clone();
        let thread = std::thread::Builder::new()
            .name("craie-lease".to_string())
            .spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = stop_rx.recv_timeout(every) {
                    let path = format!("/leases/{renew_id}/renew");
                    match client.request("POST", &path, None) {
                        Ok((404, _)) => {
                            // Server restarted or lease expired; stop hammering the dead id.
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => {}
                    }
                }
                let path = format!("/leases/{renew_id}");
                let _ = client.request("DELETE", &path, None);
            })
            .ok()?;

        Some(CodeDbLease { id, stop: Some(stop_tx), thread: Some(thread) })
    }

    /// The active lease id returned by `okf serve`.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Stop renewing and release the lease explicitly.
    pub fn release(mut self) {
        self.stop_and_release();
    }

    fn stop_and_release(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for CodeDbLease {
    fn drop(&mut self) {
        self.stop_and_release();
    }
}

fn renew_interval(ttl_secs: f64, cap: Duration) -> Duration {
    let cap = cap.max(MIN_LEASE_RENEW);
    if ttl_secs.is_finite() && ttl_secs > 0.0 {
        Duration::from_secs_f64(ttl_secs / 3.0).clamp(MIN_LEASE_RENEW, cap)
    } else {
        cap
    }
}

fn resolve_db_path(root: &Path, config: &OkfgraphConfig) -> PathBuf {
    let configured = config.db_path.trim();
    let name = if configured.is_empty() { "okfgraph.db" } else { configured };
    let path = Path::new(name);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let name = db_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    db_path.with_file_name(format!("{name}{suffix}"))
}

fn read_non_empty(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|text| text.trim().to_string()).filter(|text| !text.is_empty())
}

fn env_token() -> Option<String> {
    std::env::var(TOKEN_ENV).ok().map(|text| text.trim().to_string()).filter(|text| !text.is_empty())
}

fn resolve_token(
    root: &Path,
    db_path: &Path,
    config: &OkfgraphConfig,
    record: Option<&Json>,
) -> Option<String> {
    if let Some(raw) = config.token_file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let path = Path::new(raw);
        let full = if path.is_absolute() { path.to_path_buf() } else { root.join(path) };
        if let Some(token) = read_non_empty(&full) {
            return Some(token);
        }
    }
    if record.and_then(|r| r.get("auth")).and_then(Json::as_bool) == Some(false) {
        return None;
    }
    let record_token = record
        .and_then(|r| r.get("token_file"))
        .and_then(Json::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| sidecar_path(db_path, ".serve.token"));
    read_non_empty(&record_token).or_else(env_token)
}

fn same_db_path(served: &str, expected: &Path) -> bool {
    let key = |path: &Path| {
        let abs = std::fs::canonicalize(path)
            .unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
        core_indexer::engine::root_key(&abs)
    };
    key(Path::new(served)) == key(expected)
}

fn discover_owner(root: &Path, db_path: &Path, config: &OkfgraphConfig) -> Option<(String, Option<String>)> {
    if let Some(url) = config.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let token = resolve_token(root, db_path, config, None);
        let client = LeaseClient::new(url.to_string(), token.clone())?;
        let (status, _) = client.request("GET", "/health", None).ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        return Some((url.to_string(), token));
    }

    let raw = std::fs::read_to_string(sidecar_path(db_path, ".serve.json")).ok()?;
    let record: Json = serde_json::from_str(&raw).ok()?;
    // Matches okfgraph::client::record_url: require pid so half-written records are ignored.
    record.get("pid")?.as_u64()?;
    let url = record.get("url")?.as_str()?.trim().to_string();
    if url.is_empty() {
        return None;
    }
    let token = resolve_token(root, db_path, config, Some(&record));
    let client = LeaseClient::new(url.clone(), token.clone())?;
    let (status, health) = client.request("GET", "/health", None).ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let served = health.get("db_path").and_then(Json::as_str)?;
    if !same_db_path(served, db_path) {
        return None;
    }
    Some((url, token))
}

struct LeaseClient {
    authority: String,
    base_path: String,
    token: Option<String>,
}

impl LeaseClient {
    fn new(url: String, token: Option<String>) -> Option<Self> {
        let rest = url.trim().strip_prefix("http://")?;
        let (authority, base_path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], rest[idx..].trim_end_matches('/')),
            None => (rest, ""),
        };
        if authority.is_empty() {
            return None;
        }
        Some(LeaseClient { authority: authority.to_string(), base_path: base_path.to_string(), token })
    }

    fn request(&self, method: &str, path: &str, body: Option<&Json>) -> Result<(u16, Json), String> {
        let addrs = plugin_common::http::resolve_authority(&self.authority, CONNECT_TIMEOUT)?;
        let mut last_err = None;
        let mut stream = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
                Ok(connected) => {
                    stream = Some(connected);
                    break;
                }
                Err(err) => last_err = Some(err.to_string()),
            }
        }
        let mut stream = stream
            .ok_or_else(|| last_err.unwrap_or_else(|| format!("cannot connect to {}", self.authority)))?;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

        let payload = body
            .map(|value| serde_json::to_vec(value).map_err(|err| err.to_string()))
            .transpose()?
            .unwrap_or_default();
        let full_path = format!("{}{}", self.base_path, path);
        let mut req =
            format!("{method} {full_path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n", self.authority);
        if let Some(token) = &self.token {
            req.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        if body.is_some() {
            req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len()));
        }
        req.push_str("\r\n");

        stream.write_all(req.as_bytes()).map_err(|err| err.to_string())?;
        if !payload.is_empty() {
            stream.write_all(&payload).map_err(|err| err.to_string())?;
        }
        stream.flush().map_err(|err| err.to_string())?;

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(|err| err.to_string())?;
        parse_envelope_response(&raw)
    }
}

fn parse_envelope_response(raw: &[u8]) -> Result<(u16, Json), String> {
    let split =
        raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| "truncated HTTP response".to_string())?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or_else(|| "missing HTTP status line".to_string())?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {status_line:?}"))?;
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let body_bytes = &raw[split + 4..];
    let body_text = if chunked {
        plugin_common::http::dechunk(body_bytes)?
    } else {
        String::from_utf8_lossy(body_bytes).into_owned()
    };
    let envelope: Json = serde_json::from_str(&body_text).map_err(|err| err.to_string())?;
    if envelope.get("ok") == Some(&Json::Bool(true)) {
        Ok((status, envelope.get("data").cloned().unwrap_or(Json::Null)))
    } else {
        Ok((status, envelope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renew_interval_caps_at_twenty_seconds_and_respects_ttl() {
        assert_eq!(renew_interval(60.0, DEFAULT_LEASE_RENEW), Duration::from_secs(20));
        assert_eq!(renew_interval(90.0, DEFAULT_LEASE_RENEW), Duration::from_secs(20));
        assert_eq!(renew_interval(9.0, DEFAULT_LEASE_RENEW), Duration::from_secs(3));
        assert_eq!(renew_interval(0.15, Duration::from_millis(500)), Duration::from_millis(50));
        assert_eq!(renew_interval(0.0, DEFAULT_LEASE_RENEW), DEFAULT_LEASE_RENEW);
    }

    #[test]
    fn parses_chunked_and_content_length_envelopes() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 42\r\n\r\n{\"ok\":true,\"data\":{\"lease_id\":\"l1\",\"ttl\":60}}";
        let (status, data) = parse_envelope_response(plain).unwrap();
        assert_eq!(status, 200);
        assert_eq!(data["lease_id"], "l1");

        let payload = br#"{"ok":true,"data":{"ttl":30.0}}"#;
        let chunked = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            payload.len(),
            std::str::from_utf8(payload).unwrap()
        );
        let (status, data) = parse_envelope_response(chunked.as_bytes()).unwrap();
        assert_eq!(status, 200);
        assert_eq!(data["ttl"], 30.0);
    }
}
