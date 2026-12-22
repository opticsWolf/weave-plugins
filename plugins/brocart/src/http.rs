// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! A tiny blocking HTTP/1.1 client for talking to embroider's discovery,
//! admin and model wires without adding another HTTP stack to the plugin.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::Value;

/// Maximum HTTP response size read from the embroider host (8 MiB).
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

fn read_bounded(reader: impl Read, limit: usize, url: &str) -> Result<Vec<u8>, String> {
    let mut raw = Vec::new();
    let max_read = (limit as u64).saturating_add(1);
    reader.take(max_read).read_to_end(&mut raw).map_err(|err| format!("read {url}: {err}"))?;
    if raw.len() > limit {
        return Err(format!("read {url}: response exceeds {limit} bytes"));
    }
    Ok(raw)
}

/// One HTTP answer.
#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

impl Response {
    /// The body parsed as JSON, or an error naming the status and body.
    pub fn json(&self) -> Result<Value, String> {
        serde_json::from_str(&self.body)
            .map_err(|err| format!("answer is not JSON ({err}): status {} body {}", self.status, self.body))
    }
}

/// Send one request and read the whole answer.
pub fn request(url: &str, method: &str, body: Option<&Value>, timeout: Duration) -> Result<Response, String> {
    let (authority, path) = split_http_url(url)?;
    let addrs = authority.to_socket_addrs().map_err(|err| format!("cannot resolve {authority}: {err}"))?;
    let mut last = None;
    let mut stream = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(err) => last = Some(err),
        }
    }
    let mut stream = stream.ok_or_else(|| {
        format!(
            "cannot connect to {authority}: {}",
            last.map(|err| err.to_string()).unwrap_or_else(|| "no addresses".to_string())
        )
    })?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let payload = body.map(|value| value.to_string()).unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if body.is_some() {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    } else {
        head.push_str("Content-Length: 0\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).map_err(|err| format!("write {url}: {err}"))?;
    if !payload.is_empty() {
        stream.write_all(payload.as_bytes()).map_err(|err| format!("write {url}: {err}"))?;
    }
    let raw = read_bounded(stream, MAX_RESPONSE_BYTES, url)?;
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| format!("{url}: no header terminator"))?;
    let headers = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body_bytes = &raw[split + 4..];
    let mut lines = headers.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("{url}: bad status line in {headers}"))?;
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            key.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        })
    });
    let text = if chunked {
        plugin_common::http::dechunk(body_bytes).map_err(|err| format!("{url}: {err}"))?
    } else {
        String::from_utf8_lossy(body_bytes).into_owned()
    };
    Ok(Response { status, body: text })
}

/// POST JSON *body* to *url*.
pub fn post(url: &str, body: &Value, timeout: Duration) -> Result<Response, String> {
    request(url, "POST", Some(body), timeout)
}

fn split_http_url(url: &str) -> Result<(String, String), String> {
    let rest = url.strip_prefix("http://").ok_or_else(|| format!("not an http:// URL: {url:?}"))?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err(format!("URL has no host: {url:?}"));
    }
    Ok((authority.to_string(), path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_bounded_accepts_within_limit_and_rejects_oversized() {
        let ok = read_bounded(&b"hello"[..], 5, "http://127.0.0.1/test").expect("exact limit");
        assert_eq!(ok, b"hello");
        let err = read_bounded(&b"hello!"[..], 5, "http://127.0.0.1/test").expect_err("over limit");
        assert!(err.contains("exceeds 5 bytes"), "{err}");
    }

    #[test]
    fn splits_http_urls_with_and_without_a_path() {
        assert_eq!(
            split_http_url("http://127.0.0.1:8080").unwrap(),
            ("127.0.0.1:8080".to_string(), "/".to_string())
        );
        assert_eq!(
            split_http_url("http://127.0.0.1:8080/v1/models").unwrap(),
            ("127.0.0.1:8080".to_string(), "/v1/models".to_string())
        );
        assert!(split_http_url("https://example.com").is_err());
        assert!(split_http_url("http:///nohost").is_err());
    }
}
