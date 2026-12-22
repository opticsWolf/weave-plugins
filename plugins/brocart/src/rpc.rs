// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The `brocart.*` RPC method table shared by service mode and the standalone
//! HTTP host (§10.2, §10.8). One table, two transports.

use std::sync::atomic::AtomicBool;

use serde_json::{json, Map, Value as Json};

use crate::graphs::{self, GraphOptions};

/// JSON-RPC style error object.
pub fn error(code: i64, message: impl Into<String>, data: Option<Json>) -> Json {
    let mut value = json!({"code": code, "message": message.into()});
    if let Some(data) = data {
        value["data"] = data;
    }
    value
}

fn bad_params(message: impl Into<String>) -> Json {
    error(-32602, message, None)
}

fn failed(message: impl Into<String>) -> Json {
    error(-32000, message, None)
}

/// Session-plane ops belong to Silk/Canette, never Brocart (D12, §10.8).
fn is_session_only_op(op: &str) -> bool {
    ["transcript_", "plan_", "task_", "history_", "session_"].iter().any(|prefix| op.starts_with(prefix))
}

/// Handle one `brocart.*` method.
pub fn handle(method: &str, params: &Json) -> Result<Json, Json> {
    handle_with_cancel(method, params, None)
}

/// Service-loop entry point: receives the call's cancellation flag.
pub fn handle_cancellable(method: &str, params: &Json, cancel: &AtomicBool) -> Result<Json, Json> {
    handle_with_cancel(method, params, Some(cancel))
}

fn handle_with_cancel(method: &str, params: &Json, cancel: Option<&AtomicBool>) -> Result<Json, Json> {
    match method {
        "brocart.graphs" => Ok(Json::Array(graphs::manager().list().iter().map(|h| h.to_value()).collect())),
        "brocart.ensure" => {
            let options = options_from(params, true)?;
            let handle = graphs::manager().ensure(options, true).map_err(failed)?;
            Ok(handle.to_value())
        }
        "brocart.status" => status(params),
        "brocart.close" => {
            let db = db_path(params)?;
            graphs::manager().shutdown_graph(&db).map_err(failed)?;
            Ok(json!({"ok": true, "closed": db}))
        }
        "brocart.op" => {
            let (options, rest) = split_params(params)?;
            let op = rest
                .get("op")
                .and_then(Json::as_str)
                .ok_or_else(|| bad_params("brocart.op needs 'op'"))?
                .to_string();
            if is_session_only_op(&op) {
                return Err(bad_params(format!(
                    "op '{op}' is a session-only op and out of scope for Brocart (D12/§10.8)"
                )));
            }
            let op_params = match rest.get("params") {
                Some(Json::Object(map)) => map.clone(),
                None | Some(Json::Null) => Map::new(),
                Some(_) => return Err(bad_params("brocart.op 'params' must be an object")),
            };
            graphs::manager().call_op_cancellable(options, &op, &op_params, false, cancel).map_err(failed)
        }
        "brocart.search" => call("search", params, cancel),
        "brocart.ingest" => call("ingest", params, cancel),
        "brocart.import" => {
            let (options, mut rest) = split_params(params)?;
            let op = if rest.contains_key("paths") {
                "import_files"
            } else {
                if !rest.contains_key("file_path") {
                    if let Some(path) = rest.remove("path") {
                        rest.insert("file_path".into(), path);
                    }
                }
                "import_file"
            };
            graphs::manager().call_op_cancellable(options, op, &rest, false, cancel).map_err(failed)
        }
        "brocart.read" => call("read", params, cancel),
        "brocart.traverse" => call("traverse", params, cancel),
        "brocart.reembed" => call("reembed", params, cancel),
        "brocart.pin_info" => call("pin_info", params, cancel),
        "brocart.ping" => Ok(json!({"pong": true, "engine": "brocart"})),
        other => Err(error(-32601, format!("unknown brocart RPC method '{other}'"), None)),
    }
}

fn call(op: &str, params: &Json, cancel: Option<&AtomicBool>) -> Result<Json, Json> {
    let (options, rest) = split_params(params)?;
    graphs::manager().call_op_cancellable(options, op, &rest, false, cancel).map_err(failed)
}

fn status(params: &Json) -> Result<Json, Json> {
    let db = params.get("db_path").and_then(Json::as_str).map(str::trim).filter(|s| !s.is_empty());
    let Some(_db) = db else {
        return Ok(json!({
            "ok": true,
            "engine": "brocart",
            "graphs": graphs::manager().list().iter().map(|h| h.to_value()).collect::<Vec<_>>(),
        }));
    };
    let options = options_from(params, false)?;
    let handle = graphs::manager().ensure(options, false).map_err(failed)?;
    let health = graphs::health(&handle).map_err(failed)?;
    Ok(json!({"ok": true, "engine": "brocart", "graph": handle.to_value(), "health": health}))
}

fn options_from(params: &Json, require_db: bool) -> Result<GraphOptions, Json> {
    let db = db_path(params)?;
    if db.is_empty() && require_db {
        return Err(bad_params("missing 'db_path'"));
    }
    let mut options = GraphOptions::new(db);
    if let Some(root) = params.get("bundle_root").and_then(Json::as_str).filter(|s| !s.trim().is_empty()) {
        options = options.bundle_root(Some(root.trim().to_string()));
    }
    if let Some(model) = params.get("model_id").and_then(Json::as_str).filter(|s| !s.trim().is_empty()) {
        options = options.model_id(model.trim());
    }
    if let Some(dim) = graphs::parse_embedding_dim(params.get("embedding_dim")).map_err(bad_params)? {
        options = options.embedding_dim(dim).map_err(bad_params)?;
    }
    Ok(options)
}

fn db_path(params: &Json) -> Result<String, Json> {
    match params.get("db_path") {
        None | Some(Json::Null) => Ok(String::new()),
        Some(Json::String(text)) => Ok(text.trim().to_string()),
        Some(other) => Err(bad_params(format!("'db_path' must be text, got {other}"))),
    }
}

/// The graph options plus the remaining op params (control keys removed).
fn split_params(params: &Json) -> Result<(GraphOptions, Map<String, Json>), Json> {
    let Some(object) = params.as_object() else {
        return Err(bad_params("params must be a JSON object"));
    };
    let options = options_from(params, true)?;
    let mut rest = object.clone();
    for key in ["db_path", "bundle_root", "model_id", "embedding_dim"] {
        rest.remove(key);
    }
    Ok((options, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_methods_and_bad_params_are_structured_errors() {
        let err = handle("brocart.nope", &json!({})).unwrap_err();
        assert_eq!(err["code"], -32601);
        let err = handle("brocart.ensure", &json!({})).unwrap_err();
        assert_eq!(err["code"], -32602);
        let err = handle("brocart.search", &json!([])).unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    #[test]
    fn split_params_takes_graph_controls_out_of_op_params() {
        let (options, rest) = split_params(&json!({
            "db_path": "g.db",
            "model_id": "a/b",
            "embedding_dim": 256,
            "query": "hello",
            "limit": 3
        }))
        .unwrap();
        assert_eq!(options.db_path, "g.db");
        assert_eq!(options.model_id, "a/b");
        assert_eq!(options.embedding_dim, 256);
        assert_eq!(rest.get("query"), Some(&json!("hello")));
        assert_eq!(rest.get("limit"), Some(&json!(3)));
        assert!(!rest.contains_key("db_path"));
    }

    #[test]
    fn invalid_embedding_dim_is_a_bad_params_error() {
        for bad in [json!(17), json!("abc"), json!(512.5), json!(true), json!([]), json!({}), json!("")] {
            let err = split_params(&json!({"db_path": "g.db", "embedding_dim": bad})).unwrap_err();
            assert_eq!(err["code"], -32602, "{bad}: {err}");
            assert!(err["message"].as_str().unwrap_or_default().contains("embedding_dim"), "{bad}: {err}");
        }
        let (defaulted, _) = split_params(&json!({"db_path": "g.db", "embedding_dim": null})).unwrap();
        assert_eq!(defaulted.embedding_dim, graphs::DEFAULT_EMBEDDING_DIM);
        let (from_str, _) = split_params(&json!({"db_path": "g.db", "embedding_dim": "256"})).unwrap();
        assert_eq!(from_str.embedding_dim, 256);
    }

    #[test]
    fn session_only_ops_are_rejected_in_brocart_op() {
        for op in ["transcript_create", "plan_add", "task_status", "history_list", "session_dump"] {
            let err = handle("brocart.op", &json!({"db_path": "g.db", "op": op, "params": {}})).unwrap_err();
            assert!(err["code"] == -32602 || err["code"] == -32000, "{op}: {err}");
            assert!(err["message"].as_str().unwrap_or_default().contains("session"), "{op}: {err}");
        }
    }
}
