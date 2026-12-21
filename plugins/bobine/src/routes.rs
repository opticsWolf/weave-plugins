// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Bobine's HTTP routes: `GET /health`, `POST /v1/convert`, and the
//! loopback/token-guarded `POST /admin/shutdown`.
//!
//! The converter wire is Silk's `silk-onnx-serve` shape unchanged: an NDJSON
//! stream of `{"page","total"}` lines followed by the result line or
//! `{"error","path"}`. The admin guard is the same: a loopback `Host` and a
//! bearer token whenever one was configured (`--token-stdin`,
//! `BOBINE_PLUGIN_TOKEN` or `SILK_ONNX_TOKEN`).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::convert::ConverterPool;
use crate::ort::ResolvedOrt;
use crate::version;

/// Largest request body accepted, in bytes (Silk's `MAX_BODY`).
const MAX_BODY: usize = 32 * 1024 * 1024;

/// Everything the handlers share.
pub struct App {
    pub converters: Arc<ConverterPool>,
    /// The ONNX Runtime library resolved at startup (D11).
    pub ort: ResolvedOrt,
    /// The `--device` word the host was started with (`auto`, `cpu`, `cuda`).
    pub requested_device: String,
    /// The device sessions land on. `auto` is reported as `cpu` until a
    /// concrete provider is known; never publish `auto`.
    pub resolved_device: String,
    /// The address actually bound: `/health` says whether serving it exposes
    /// an unauthenticated host.
    pub bound: SocketAddr,
    /// The startup bearer token for the admin routes, when one was configured.
    /// Never printed or logged; `/health` says only that it is on.
    pub token: Option<Arc<str>>,
    /// Flips to `true` on `POST /admin/shutdown`, which the server hands to
    /// `axum::serve` as its graceful-shutdown signal.
    pub shutdown: tokio::sync::watch::Sender<bool>,
}

/// A refusal in the shape Silk's host answers: `{"error": "<message>"}`.
#[derive(Debug)]
pub enum ApiError {
    /// The request is malformed or missing a field (HTTP 400).
    BadRequest(String),
    /// No such route (HTTP 404).
    NotFound(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            ApiError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            ApiError::NotFound(message) => (StatusCode::NOT_FOUND, message),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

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
fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Refuse a request whose `Host` is not loopback with 421, as okfgraph's
/// `okf serve` does. `/v1/convert` reads and writes paths it is given, so a
/// web page that rebinds its own name to 127.0.0.1 must not reach it.
pub async fn loopback_host_only(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if !is_loopback_host(host) {
        return misdirected(host);
    }
    next.run(request).await
}

fn misdirected(host: &str) -> Response {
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
fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(json!({"error": {"message": "valid bearer token required", "type": "auth_required"}})),
    )
        .into_response()
}

/// Compare two secrets without stopping at the first differing byte (`==` on
/// slices does, and an attacker who can time the answer learns the prefix).
fn constant_time_eq(presented: &[u8], expected: &[u8]) -> bool {
    if presented.len() != expected.len() {
        return false;
    }
    let mut differing = 0u8;
    for (left, right) in presented.iter().zip(expected) {
        differing |= left ^ right;
    }
    differing == 0
}

// TODO(M4a): move the loopback/admin guard and exposure warning to
// plugin-common so bobine and Silk's host cannot drift.
/// Guard the admin routes: a loopback `Host`, and — whenever the process was
/// started with a token — `Authorization: Bearer <token>`.
pub async fn admin_guard(
    State(app): State<Arc<App>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if !is_loopback_host(host) {
        return misdirected(host);
    }
    if let Some(token) = app.token.as_deref() {
        let header = request.headers().get(header::AUTHORIZATION).and_then(|h| h.to_str().ok()).unwrap_or("");
        let presented = bearer_token(header).unwrap_or("");
        if !constant_time_eq(presented.as_bytes(), token.as_bytes()) {
            return unauthorized();
        }
    }
    next.run(request).await
}

/// Why a bind outside loopback is dangerous, or `None` for a loopback bind.
///
/// `/v1/convert` reads the file it is given and writes into the directory it
/// is given: anything that can reach the port can convert (and so read) any
/// path this user can. A loopback bind is the default; an address chosen on
/// purpose is served as asked, with this warning on stderr at startup and in
/// `/health`.
pub fn exposure_warning(address: &SocketAddr) -> Option<String> {
    if address.ip().is_loopback() {
        return None;
    }
    Some(format!(
        "bound {address}, which is not loopback, and this host has no authentication: anything that \
         can reach {address} can call /v1/convert, which reads any path and writes into any directory \
         this user can. Bind 127.0.0.1 (the default) unless that exposure is intended."
    ))
}

pub fn router(app: Arc<App>) -> Router {
    let admin = Router::new()
        .route("/admin/shutdown", post(admin_shutdown))
        .route_layer(axum::middleware::from_fn_with_state(Arc::clone(&app), admin_guard));
    Router::new()
        .route("/health", get(health))
        .route("/v1/convert", post(convert_document))
        .merge(admin)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .fallback(not_found)
        .with_state(app)
}

async fn not_found(uri: axum::http::Uri) -> ApiError {
    ApiError::NotFound(format!("no route {}", uri.path()))
}

// ---------------------------------------------------------------------------
// health
// ---------------------------------------------------------------------------

async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    // `report()` takes the pool's map lock (briefly) and `try_lock`s each
    // converter: a converter mid-conversion answers `busy: true` instead of
    // holding this request for minutes. Both probe converter state off the
    // async threads.
    let converters = Arc::clone(&app.converters);
    let warm_converters = tokio::task::spawn_blocking(move || converters.report()).await.unwrap_or_default();
    let device = app.resolved_device.clone();
    let providers = if device == "cuda" { json!(["cuda", "cpu"]) } else { json!(["cpu"]) };
    Json(json!({
        "ok": true,
        "status": "ok",
        "engine": "bobine",
        "engine_version": version::BOBINE_VERSION,
        "crate_version": version::CRATE_VERSION,
        "bobine_version": version::BOBINE_VERSION,
        "embroider_version": version::EMBROIDER_VERSION,
        // `ort` 2.0-rc exposes no version string through its public API; the
        // dylib this process would load is the honest answer instead. Both
        // bobine 0.13 and embroider 0.17.1 pin `ort =2.0.0-rc.13`, and ort's
        // own API-version check refuses a mismatched library on load.
        "ort_version": Value::Null,
        "ort_crate_version": version::ORT_CRATE_VERSION,
        "ort_dylib": app.ort.dylib.to_string_lossy(),
        "ort_dylib_exists": app.ort.dylib.is_file(),
        "ort_source": app.ort.source.as_str(),
        "providers": providers,
        "device": device,
        "requested_device": app.requested_device,
        "warm_converters": warm_converters,
        "exposed": !app.bound.ip().is_loopback(),
        "warning": exposure_warning(&app.bound),
        // The token itself is never published, only whether one guards the
        // admin routes.
        "auth": if app.token.is_some() { "bearer" } else { "none" },
    }))
}

// ---------------------------------------------------------------------------
// convert
// ---------------------------------------------------------------------------

async fn convert_document(
    State(app): State<Arc<App>>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Response, ApiError> {
    let body = body_value(body)?;
    let path = body
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("missing field 'path'".to_string()))?
        .to_string();
    let output_dir = body
        .get("output_dir")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::BadRequest("missing field 'output_dir'".to_string()))?
        .to_string();
    let settings =
        body.get("settings").filter(|value| !value.is_null()).cloned().unwrap_or_else(|| json!({}));
    let converters = Arc::clone(&app.converters);
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(64);
    tokio::task::spawn_blocking(move || {
        let send = |line: Value| {
            let _ = tx.blocking_send(format!("{line}\n"));
        };
        let entry = match converters.acquire(&settings) {
            Ok(entry) => entry,
            Err(message) => {
                send(json!({"error": message, "path": path}));
                return;
            }
        };
        let progress = tx.clone();
        let hooks = crate::convert::progress_hooks(&tx, move |page, total| {
            let _ = progress.blocking_send(format!("{{\"page\":{page},\"total\":{total}}}\n"));
        });
        let result = crate::convert::convert(
            &entry,
            std::path::Path::new(&path),
            std::path::Path::new(&output_dir),
            &hooks,
        );
        match result {
            Ok(line) => send(line),
            Err(message) => send(json!({"error": message, "path": path})),
        }
        converters.release_idle();
    });
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|line| (Ok::<String, Infallible>(line), rx))
    });
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()))
}

// ---------------------------------------------------------------------------
// admin
// ---------------------------------------------------------------------------

async fn admin_shutdown(State(app): State<Arc<App>>) -> Json<Value> {
    // A `watch` keeps the request: a client that shuts the host down never has
    // to know whether the server had polled its shutdown future yet.
    let _ = app.shutdown.send(true);
    eprintln!("bobine-plugin: shutdown requested on /admin/shutdown");
    Json(json!({"ok": true, "shutting_down": true}))
}

// ---------------------------------------------------------------------------
// plumbing
// ---------------------------------------------------------------------------

fn body_value(body: Result<Json<Value>, JsonRejection>) -> Result<Value, ApiError> {
    match body {
        Ok(Json(value)) if value.is_object() => Ok(value),
        Ok(Json(_)) => Err(ApiError::BadRequest("request body must be a JSON object".to_string())),
        Err(rejection) => Err(ApiError::BadRequest(rejection.body_text())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn exposure_warning_is_only_for_non_loopback_binds() {
        let loopback: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let wildcard: SocketAddr = "0.0.0.0:0".parse().unwrap();
        assert!(exposure_warning(&loopback).is_none());
        let warning = exposure_warning(&wildcard).expect("warning");
        assert!(warning.contains("not loopback"), "{warning}");
        assert!(warning.contains("/v1/convert"), "{warning}");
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
}
