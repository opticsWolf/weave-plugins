// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Brocart's standalone HTTP host: `GET /health`, `GET /graphs`,
//! `POST /graphs/ensure`, `POST /rpc` and the loopback-guarded
//! `POST /admin/shutdown`.
//!
//! The `brocart.*` RPC table is the same one the weave-node service loop
//! serves, so the two transports cannot drift.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::graphs::{self, GraphOptions};
use crate::rpc;
use crate::version;

/// Largest request body accepted, in bytes.
const MAX_BODY: usize = 32 * 1024 * 1024;

/// Everything the HTTP handlers share.
pub struct App {
    /// The address actually bound: `/health` says whether serving it exposes
    /// an unauthenticated host.
    pub bound: SocketAddr,
    /// Flips to `true` on `POST /admin/shutdown`, which the server hands to
    /// `axum::serve` as its graceful-shutdown signal.
    pub shutdown: tokio::sync::watch::Sender<bool>,
}

/// A refusal in the shape the other plugin hosts use: `{"error": "<message>"}`.
#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    NotFound(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            ApiError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            ApiError::NotFound(message) => (StatusCode::NOT_FOUND, message),
        };
        (status, Json(json!({"error": message}))).into_response()
    }
}

/// Whether a `Host` header names this machine's loopback.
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

/// Refuse a request whose `Host` is not loopback with 421, as okfgraph's
/// `okf serve` does (DNS rebinding).
pub async fn loopback_host_only(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    if !is_loopback_host(host) {
        return (
            StatusCode::MISDIRECTED_REQUEST,
            Json(json!({"error": {
                "message": format!("Host {host:?} is not a loopback name"),
                "type": "host_refused",
            }})),
        )
            .into_response();
    }
    next.run(request).await
}

/// Why a bind outside loopback is dangerous, or `None` for a loopback bind.
pub fn exposure_warning(address: &SocketAddr) -> Option<String> {
    if address.ip().is_loopback() {
        return None;
    }
    Some(format!(
        "bound {address}, which is not loopback, and this host has no authentication: anything that \
         can reach {address} can open graphs and call every brocart.* method. Bind 127.0.0.1 (the \
         default) unless that exposure is intended."
    ))
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/graphs", get(list_graphs))
        .route("/graphs/ensure", post(ensure_graph))
        .route("/rpc", post(call_rpc))
        .route("/admin/shutdown", post(admin_shutdown))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .fallback(not_found)
        .with_state(app)
}

async fn not_found(uri: axum::http::Uri) -> ApiError {
    ApiError::NotFound(format!("no route {}", uri.path()))
}

async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    let graphs = graphs::manager().list().iter().map(|handle| handle.to_value()).collect::<Vec<_>>();
    Json(json!({
        "ok": true,
        "status": "ok",
        "engine": "brocart",
        "engine_version": version::OKFGRAPH_VERSION,
        "crate_version": version::CRATE_VERSION,
        "okfgraph_version": version::OKFGRAPH_VERSION,
        "embroider_version": version::EMBROIDER_VERSION,
        "graphs": graphs,
        "exposed": !app.bound.ip().is_loopback(),
        "warning": exposure_warning(&app.bound),
        "auth": "none",
    }))
}

async fn list_graphs() -> Json<Value> {
    let graphs = graphs::manager().list().iter().map(|handle| handle.to_value()).collect::<Vec<_>>();
    Json(json!({"graphs": graphs}))
}

async fn ensure_graph(body: Result<Json<Value>, JsonRejection>) -> Result<Json<Value>, ApiError> {
    let body = body_value(body)?;
    let db_path = body
        .get("db_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| ApiError::BadRequest("missing field 'db_path'".to_string()))?
        .to_string();
    let mut options = GraphOptions::new(db_path);
    if let Some(root) = body.get("bundle_root").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        options = options.bundle_root(Some(root.trim().to_string()));
    }
    if let Some(model) = body.get("model_id").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        options = options.model_id(model.trim());
    }
    if let Some(dim) = body
        .get("embedding_dim")
        .and_then(|value| value.as_i64().or_else(|| value.as_str().and_then(|text| text.trim().parse().ok())))
    {
        options = options.embedding_dim(dim);
    }
    let handle = tokio::task::spawn_blocking(move || graphs::manager().ensure(options, true))
        .await
        .map_err(|err| ApiError::BadRequest(format!("ensure task failed: {err}")))?
        .map_err(ApiError::BadRequest)?;
    Ok(Json(handle.to_value()))
}

async fn call_rpc(body: Result<Json<Value>, JsonRejection>) -> Response {
    let body = match body_value(body) {
        Ok(body) => body,
        Err(err) => return err.into_response(),
    };
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = body.get("method").and_then(Value::as_str).map(str::to_string) else {
        return jsonrpc_error(id, rpc::error(-32600, "missing 'method'", None));
    };
    let params = body.get("params").cloned().unwrap_or_else(|| json!({}));
    let answer = tokio::task::spawn_blocking(move || rpc::handle(&method, &params)).await;
    match answer {
        Ok(Ok(result)) => {
            (StatusCode::OK, Json(json!({"jsonrpc": "2.0", "id": id, "result": result}))).into_response()
        }
        Ok(Err(error)) => jsonrpc_error(id, error),
        Err(err) => jsonrpc_error(id, rpc::error(-32603, format!("RPC task failed: {err}"), None)),
    }
}

fn jsonrpc_error(id: Value, error: Value) -> Response {
    (StatusCode::OK, Json(json!({"jsonrpc": "2.0", "id": id, "error": error}))).into_response()
}

async fn admin_shutdown(State(app): State<Arc<App>>) -> Json<Value> {
    let _ = app.shutdown.send(true);
    eprintln!("brocart: shutdown requested on /admin/shutdown");
    Json(json!({"ok": true, "shutting_down": true}))
}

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
        assert!(warning.contains("graphs"), "{warning}");
    }
}
