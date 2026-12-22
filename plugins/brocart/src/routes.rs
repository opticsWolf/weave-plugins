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
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use plugin_common::admin::{self, LoopbackAdmin};

use crate::graphs::{self, GraphOptions};
use crate::rpc;
use crate::version;

pub use plugin_common::admin::loopback_host_only;

/// Largest request body accepted, in bytes.
const MAX_BODY: usize = 32 * 1024 * 1024;

/// Everything the HTTP handlers share.
pub struct App {
    /// The address actually bound: `/health` says whether serving it exposes
    /// an unauthenticated host.
    pub bound: SocketAddr,
    /// The startup bearer token for non-loopback binds, when one was
    /// configured (`--token-stdin`).
    pub token: Option<Arc<str>>,
    /// Flips to `true` on `POST /admin/shutdown`, which the server hands to
    /// `axum::serve` as its graceful-shutdown signal.
    pub shutdown: tokio::sync::watch::Sender<bool>,
    /// True under `--weave-node`: Weave owns the process lifetime, so
    /// `/admin/shutdown` is refused and `bye`/EOF stops it.
    pub service_mode: bool,
}

/// A refusal in the shape the other plugin hosts use: `{"error": "<message>"}`.
#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    Internal(String),
    NotFound(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            ApiError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            ApiError::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, message),
            ApiError::NotFound(message) => (StatusCode::NOT_FOUND, message),
        };
        (status, Json(json!({"error": message}))).into_response()
    }
}

/// Guard every HTTP route: on a loopback bind only loopback `Host` names are
/// accepted (DNS rebinding); on a non-loopback bind the startup bearer token
/// is required (Decision #1, D12).
pub async fn admin_guard(
    State(app): State<Arc<App>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    admin::guard(app.bound, app.token.as_deref(), LoopbackAdmin::Open, request, next).await
}

/// Why a bind outside loopback is dangerous, or `None` for a loopback bind.
pub fn exposure_warning(address: &SocketAddr) -> Option<String> {
    admin::exposure_warning(
        address,
        &format!(
            "anything that can reach {address} can open graphs and call every brocart.* method \
             (non-loopback binds require --token-stdin authentication)."
        ),
    )
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/graphs", get(list_graphs))
        .route("/graphs/ensure", post(ensure_graph))
        .route("/rpc", post(call_rpc))
        .route("/admin/shutdown", post(admin_shutdown))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(axum::middleware::from_fn_with_state(Arc::clone(&app), admin_guard))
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
        "auth": if app.bound.ip().is_loopback() {
            "none"
        } else if app.token.is_some() {
            "bearer"
        } else {
            "none"
        },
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
    if let Some(dim) = graphs::parse_embedding_dim(body.get("embedding_dim")).map_err(ApiError::BadRequest)? {
        options = options.embedding_dim(dim).map_err(ApiError::BadRequest)?;
    }
    let handle = tokio::task::spawn_blocking(move || graphs::manager().ensure(options, true))
        .await
        .map_err(|err| ApiError::Internal(format!("ensure task failed: {err}")))?
        .map_err(ApiError::Internal)?;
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

async fn admin_shutdown(State(app): State<Arc<App>>) -> Response {
    admin::shutdown("brocart", app.service_mode, || {
        let _ = app.shutdown.send(true);
    })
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
    use plugin_common::admin::is_loopback_host;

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

    #[tokio::test]
    async fn ensure_graph_rejects_non_integer_embedding_dim_with_bad_request() {
        for bad in [json!("abc"), json!(512.5), json!(true), json!([]), json!({}), json!("")] {
            let body = Ok(Json(json!({"db_path": "g.db", "embedding_dim": bad})));
            let err = ensure_graph(body).await.expect_err("bogus embedding_dim refused");
            match err {
                ApiError::BadRequest(message) => {
                    assert!(message.contains("embedding_dim"), "{bad}: {message}");
                }
                other => panic!("expected BadRequest for {bad}, got {other:?}"),
            }
        }
    }

    #[test]
    fn ensure_graph_maps_start_failures_to_internal_server_error() {
        let _guard = crate::embedding::lock_host_cache_for_test();
        let dir = tempfile::tempdir().expect("tempdir");
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").expect("write blocker file");
        let db = blocker.join("graph.db").to_string_lossy().into_owned();
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("test runtime");
        let err = runtime
            .block_on(ensure_graph(Ok(Json(json!({"db_path": db})))))
            .expect_err("uncreatable path must fail ensure");
        assert_eq!(err.into_response().status(), StatusCode::INTERNAL_SERVER_ERROR);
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
