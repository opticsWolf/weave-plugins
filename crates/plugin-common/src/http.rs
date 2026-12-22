// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Small HTTP helpers shared by the plugin hosts.

use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::mpsc;
use std::time::Duration;

/// Resolve an HTTP `host:port` authority, fast-pathing literal IPv4/IPv6
/// socket addresses without invoking blocking DNS, and bounding hostname
/// lookups by *timeout*.
pub fn resolve_authority(authority: &str, timeout: Duration) -> Result<Vec<SocketAddr>, String> {
    if let Ok(addr) = authority.parse::<SocketAddr>() {
        return Ok(vec![addr]);
    }
    let host = authority.to_string();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("plugin-dns-resolve".to_string())
        .spawn(move || {
            let result = host
                .to_socket_addrs()
                .map(|addrs| addrs.collect::<Vec<_>>())
                .map_err(|err| format!("cannot resolve {host}: {err}"));
            let _ = tx.send(result);
        })
        .map_err(|err| format!("cannot start DNS lookup for {authority}: {err}"))?;
    wait_dns_result(authority, rx, timeout)
}

fn wait_dns_result(
    authority: &str,
    rx: mpsc::Receiver<Result<Vec<SocketAddr>, String>>,
    timeout: Duration,
) -> Result<Vec<SocketAddr>, String> {
    match rx.recv_timeout(timeout) {
        Ok(Ok(addrs)) if addrs.is_empty() => Err(format!("cannot resolve {authority}: no addresses")),
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(format!("cannot resolve {authority}: DNS lookup timed out after {timeout:?}"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(format!("cannot resolve {authority}: DNS lookup ended unexpectedly"))
        }
    }
}

/// Decode a chunked transfer body. Malformed chunk sizes and truncated chunks
/// are errors instead of being silently accepted as a partial answer.
pub fn dechunk(mut raw: &[u8]) -> Result<String, String> {
    let mut out = Vec::new();
    loop {
        let Some(end) = raw.windows(2).position(|window| window == b"\r\n") else {
            if raw.is_empty() {
                break;
            }
            return Err("truncated chunked body: missing chunk size line".to_string());
        };
        let size_line = String::from_utf8_lossy(&raw[..end]).into_owned();
        let size_text = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("malformed chunk size {size_text:?}"))?;
        raw = &raw[end + 2..];
        if size == 0 {
            break;
        }
        if raw.len() < size {
            return Err(format!("truncated chunk: wanted {size} bytes, got {}", raw.len()));
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size..];
        if raw.starts_with(b"\r\n") {
            raw = &raw[2..];
        } else {
            return Err("malformed chunk: missing CRLF after chunk data".to_string());
        }
    }
    String::from_utf8(out).map_err(|err| format!("chunked body is not UTF-8: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_authority_fast_paths_ip_literals_and_times_out_dns() {
        let v4 = resolve_authority("127.0.0.1:8080", Duration::from_millis(1)).expect("ipv4 literal");
        assert_eq!(v4, vec!["127.0.0.1:8080".parse().unwrap()]);
        let v6 = resolve_authority("[::1]:9090", Duration::from_millis(1)).expect("ipv6 literal");
        assert_eq!(v6, vec!["[::1]:9090".parse().unwrap()]);

        let (_tx, rx) = mpsc::channel::<Result<Vec<SocketAddr>, String>>();
        let err = wait_dns_result("slow.example:80", rx, Duration::from_millis(20))
            .expect_err("stuck DNS lookup must time out");
        assert!(err.contains("timed out"), "{err}");

        assert!(resolve_authority("missing-port", Duration::from_secs(1)).is_err());
    }

    #[test]
    fn decodes_a_chunked_body() {
        let raw = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(dechunk(raw).unwrap(), "Wikipedia");
    }

    #[test]
    fn refuses_malformed_chunk_sizes_and_truncated_chunks() {
        assert!(dechunk(b"zz\r\nWiki\r\n0\r\n\r\n").is_err());
        assert!(dechunk(b"9\r\nshort\r\n").is_err());
        assert!(dechunk(b"4\r\nWiki").is_err());
    }
}
