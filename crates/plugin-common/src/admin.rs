// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared loopback/admin HTTP guards for the plugin hosts (Decision #1).
//!
//! Every plugin HTTP host exposes admin routes (`/admin/...`) and model or
//! graph routes on a loopback port by default. A loopback bind answers only
//! loopback `Host` names (DNS-rebinding guard), while a bind chosen on purpose
//! is served as asked. A non-loopback bind must be token-guarded.

use std::net::SocketAddr;

use axum::extract::Request;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

/// Whether a `Host` header names this machine's loopback (`localhost`,
/// `127.x.x.x`, `[::1]`, with or without a port).
///
/// A bracketed IPv6 literal is read as exactly that: the `]` closes the name,
/// and only a port may follow it. `[::1]evil.com` is another host's name with
/// an IPv6 address glued to the front — the shape a DNS-rebinding page wants —
/// so it is not this machine.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    let name = if let Some(rest) = host.strip_prefix('[') {
        let Some((literal, after)) = rest.split_once(']') else {
            return false;
        };
        let port_only = after
            .strip_prefix(':')
            .is_some_and(|port| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()));
        if !after.is_empty() && !port_only {
            return false;
        }
        literal
    } else {
        host.rsplit_once(':').map(|(name, _)| name).unwrap_or(host)
    };
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost" || name.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

/// The token of an `Authorization` header value, or `None` for another scheme.
///
/// RFC 7235 makes the auth scheme case-insensitive (`Bearer`, `bearer`,
/// `BEARER`), so the comparison is too; the token after it is not, and is
/// compared byte for byte by the caller.
pub fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Compare two secrets without stopping at the first differing byte (`==` on
/// slices does, and an attacker who can time the answer learns the prefix).
pub fn constant_time_eq(presented: &[u8], expected: &[u8]) -> bool {
    if presented.len() != expected.len() {
        return false;
    }
    let mut differing = 0u8;
    for (left, right) in presented.iter().zip(expected) {
        differing |= left ^ right;
    }
    differing == 0
}

/// One line from stdin, trimmed. A manager hands it the token it generated so
/// the secret never reaches a command line (where every process can read it).
pub fn read_token_stdin() -> Result<String, String> {
    use std::io::BufRead;
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line).map_err(|err| format!("--token-stdin: {err}"))?;
    if read == 0 {
        return Err("--token-stdin: stdin closed before a token line".to_string());
    }
    let token = line.trim().to_string();
    if token.is_empty() {
        return Err("--token-stdin: the token line is empty".to_string());
    }
    Ok(token)
}

/// Refuse a request whose `Host` is not loopback with 421, as okfgraph's
/// `okf serve` does.
pub async fn loopback_host_only(request: Request, next: axum::middleware::Next) -> Response {
    let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if !is_loopback_host(host) {
        return misdirected(host);
    }
    next.run(request).await
}

/// The 421 answer for a non-loopback `Host` header.
pub fn misdirected(host: &str) -> Response {
    (
        StatusCode::MISDIRECTED_REQUEST,
        Json(json!({"error": {
            "message": format!("Host {host:?} is not a loopback name"),
            "type": "host_refused",
        }})),
    )
        .into_response()
}

/// The admin routes' answer to a missing or wrong token.
pub fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(json!({"error": {"message": "valid bearer token required", "type": "auth_required"}})),
    )
        .into_response()
}

/// Whether a loopback admin route still demands the configured bearer token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopbackAdmin {
    /// Decision #1: loopback admin routes are open to local clients (the
    /// `Host` guard still applies), so Silk, Brocart and Craie share one host
    /// without split-brain tokens.
    Open,
    /// Legacy behaviour (`bobine`): a token, when configured, guards loopback
    /// admin routes too.
    TokenWhenConfigured,
}

/// Guard an admin request: a loopback `Host` when bound to loopback, and the
/// bearer token when one is configured and required for this bind.
///
/// Returns `Err(response)` with the refusal to send, or `Ok(())` to proceed.
pub fn check_admin(
    bound: SocketAddr,
    token: Option<&str>,
    headers: &HeaderMap,
    loopback: LoopbackAdmin,
) -> Result<(), Response> {
    let loopback_bind = bound.ip().is_loopback();
    if loopback_bind {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
        if !is_loopback_host(host) {
            return Err(misdirected(host));
        }
    }
    if !loopback_bind && token.is_none() {
        // A non-loopback bind without a configured token has no way to keep
        // remote callers out; refuse rather than serving open admin routes.
        return Err(unauthorized());
    }
    let needs_token = match token {
        Some(_) if loopback_bind => loopback == LoopbackAdmin::TokenWhenConfigured,
        Some(_) => true,
        None => false,
    };
    if needs_token {
        let token = token.unwrap_or_default();
        let header = headers.get(header::AUTHORIZATION).and_then(|h| h.to_str().ok()).unwrap_or("");
        let presented = bearer_token(header).unwrap_or("");
        if !constant_time_eq(presented.as_bytes(), token.as_bytes()) {
            return Err(unauthorized());
        }
    }
    Ok(())
}

/// Middleware helper wrapping [`check_admin`].
pub async fn guard(
    bound: SocketAddr,
    token: Option<&str>,
    loopback: LoopbackAdmin,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    if let Err(refused) = check_admin(bound, token, request.headers(), loopback) {
        return refused;
    }
    next.run(request).await
}

/// Shared `POST /admin/shutdown` response: refuses shutdown in `--weave-node`
/// service mode (403), otherwise triggers *on_shutdown* and answers 200.
pub fn shutdown(binary: &str, service_mode: bool, on_shutdown: impl FnOnce()) -> Response {
    if service_mode {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "/admin/shutdown is refused in --weave-node service mode: Weave owns the process lifetime"
            })),
        )
            .into_response();
    }
    on_shutdown();
    eprintln!("{binary}: shutdown requested on /admin/shutdown");
    (StatusCode::OK, Json(json!({"ok": true, "shutting_down": true}))).into_response()
}

/// Call *on_eof* when this process's stdin reaches end-of-file.
///
/// A manager hands the token over on stdin with `--token-stdin` and then keeps
/// the write end open for as long as it lives, so EOF means the parent closed
/// the pipe — or died and let the OS close it. Runs on a plain thread because
/// `std::io::Stdin` blocks.
pub fn watch_stdin(binary: &'static str, on_eof: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        use std::io::Read;
        let mut stdin = std::io::stdin();
        let mut sink = [0u8; 256];
        loop {
            match stdin.read(&mut sink) {
                Ok(0) => break,
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => {
                    eprintln!("{binary}: cannot read stdin: {err}");
                    break;
                }
            }
        }
        eprintln!("{binary}: the parent closed stdin; stopping");
        on_eof();
    });
}

/// A non-loopback bind's exposure warning, or `None` for loopback.
///
/// `consequence` names what a caller that can reach the port can do. A
/// loopback bind is the default; an address chosen on purpose is served as
/// asked, with this warning on stderr at startup and in `/health`.
pub fn exposure_warning(address: &SocketAddr, consequence: &str) -> Option<String> {
    if address.ip().is_loopback() {
        return None;
    }
    Some(format!(
        "bound {address}, which is not loopback: {consequence} Bind 127.0.0.1 (the default) unless \
         that exposure is intended."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (key, value) in pairs {
            map.insert(
                axum::http::HeaderName::from_bytes(key.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn loopback_host_accepts_only_this_machine() {
        for name in ["localhost", "localhost:1", "127.0.0.1", "127.0.0.2:9", "[::1]", "[::1]:9", "LOCALHOST."]
        {
            assert!(is_loopback_host(name), "{name} is loopback");
        }
        for name in ["attacker.example:8080", "[::1]evil.com", "127.0.0.1.evil.com", "10.0.0.1:80", ""] {
            assert!(!is_loopback_host(name), "{name} is not loopback");
        }
    }

    #[test]
    fn bearer_scheme_is_case_insensitive_and_the_token_is_not() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc"));
        assert_eq!(bearer_token("bearer abc"), Some("abc"));
        assert_eq!(bearer_token("BEARER abc"), Some("abc"));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("abc"), None);
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"ab", b"abc"));
    }

    #[test]
    fn loopback_admin_is_open_when_requested_and_keeps_the_host_guard() {
        let loopback: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        let ok = headers(&[("host", "127.0.0.1:8080")]);
        assert!(check_admin(loopback, Some("secret"), &ok, LoopbackAdmin::Open).is_ok());
        assert!(check_admin(loopback, Some("secret"), &ok, LoopbackAdmin::TokenWhenConfigured).is_err());
        let with_token = headers(&[("host", "127.0.0.1:8080"), ("authorization", "Bearer secret")]);
        assert!(
            check_admin(loopback, Some("secret"), &with_token, LoopbackAdmin::TokenWhenConfigured).is_ok()
        );
        let attacker = headers(&[("host", "attacker.example")]);
        let refused = check_admin(loopback, None, &attacker, LoopbackAdmin::Open).unwrap_err();
        assert_eq!(refused.status(), StatusCode::MISDIRECTED_REQUEST);
    }

    #[test]
    fn non_loopback_admin_requires_the_bearer_token() {
        let all: SocketAddr = "0.0.0.0:8080".parse().unwrap();
        let no_token = headers(&[]);
        assert_eq!(
            check_admin(all, Some("secret"), &no_token, LoopbackAdmin::Open).unwrap_err().status(),
            StatusCode::UNAUTHORIZED
        );
        let wrong = headers(&[("authorization", "Bearer nope")]);
        assert_eq!(
            check_admin(all, Some("secret"), &wrong, LoopbackAdmin::Open).unwrap_err().status(),
            StatusCode::UNAUTHORIZED
        );
        let right = headers(&[("authorization", "Bearer secret")]);
        assert!(check_admin(all, Some("secret"), &right, LoopbackAdmin::Open).is_ok());
        // No token configured is never open on a non-loopback bind.
        assert_eq!(
            check_admin(all, None, &headers(&[]), LoopbackAdmin::Open).unwrap_err().status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn non_loopback_legacy_mode_still_requires_a_configured_token() {
        let all: SocketAddr = "0.0.0.0:8080".parse().unwrap();
        let right = headers(&[("authorization", "Bearer secret")]);
        assert!(check_admin(all, Some("secret"), &right, LoopbackAdmin::TokenWhenConfigured).is_ok());
        assert_eq!(
            check_admin(all, Some("secret"), &headers(&[]), LoopbackAdmin::TokenWhenConfigured)
                .unwrap_err()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn shutdown_refuses_service_mode_and_triggers_standalone() {
        let mut called = false;
        let refused = shutdown("test", true, || called = true);
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        assert!(!called);

        let ok = shutdown("test", false, || called = true);
        assert_eq!(ok.status(), StatusCode::OK);
        assert!(called);
    }

    #[test]
    fn exposure_warning_is_only_for_non_loopback_binds() {
        let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let wildcard: SocketAddr = "0.0.0.0:0".parse().unwrap();
        assert!(exposure_warning(&loopback, "/v1/convert").is_none());
        let warning = exposure_warning(&wildcard, "anything can call /v1/convert.").expect("warning");
        assert!(warning.contains("not loopback"), "{warning}");
        assert!(warning.contains("/v1/convert"), "{warning}");
    }
}
