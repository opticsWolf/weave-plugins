// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for the `brocart.*` node kinds: declaration loading,
//! reading ports and controls, resolving a graph handle, and status lines.

use std::path::{Path, PathBuf};

use serde_json::{json, Value as Json};
use weave_node::{Inputs, Value};

use crate::graphs::{self, GraphOptions, DEFAULT_MODEL_ID, LADDER_DIMS};

/// Parse an embedded `weave-declaration-2` JSON file, set its module and
/// compute its state signature.
pub fn declaration(text: &str) -> Json {
    let mut decl: Json = serde_json::from_str(text).expect("a brocart declaration is valid JSON");
    decl["module"] = Json::String(env!("CARGO_PKG_NAME").to_string());
    weave_node::finalize_declaration(decl)
}

/// A control/input as text: a wired non-empty input port wins over the saved
/// parameter, then *default*.
pub fn text_control(inputs: &Inputs, name: &str, default: &str) -> Result<String, String> {
    let wired = match inputs.get(name) {
        Value::None => None,
        Value::Text(text) => Some(text.clone()),
        Value::Json(Json::String(text)) => Some(text.clone()),
        Value::Json(Json::Null) => None,
        other => return Err(format!("input '{name}' must be text, got {}", other.to_json())),
    };
    if let Some(text) = wired.filter(|text| !text.trim().is_empty()) {
        return Ok(text);
    }
    param_text(inputs, name, default)
}

/// A saved parameter as text, or *default*.
pub fn param_text(inputs: &Inputs, name: &str, default: &str) -> Result<String, String> {
    match inputs.params.get(name) {
        None | Some(Json::Null) => Ok(default.to_string()),
        Some(Json::String(text)) => Ok(text.clone()),
        Some(Json::Number(number)) => Ok(number.to_string()),
        Some(Json::Bool(flag)) => Ok(flag.to_string()),
        Some(other) => Err(format!("parameter '{name}' must be text, got {other}")),
    }
}

/// An optional parameter as trimmed text (`None` when absent or empty).
pub fn param_text_opt(inputs: &Inputs, name: &str) -> Result<Option<String>, String> {
    let text = param_text(inputs, name, "")?;
    let text = text.trim().to_string();
    Ok((!text.is_empty()).then_some(text))
}

/// A control/input as an integer.
pub fn int_control(inputs: &Inputs, name: &str, default: i64) -> Result<i64, String> {
    let wired = match inputs.get(name) {
        Value::None => None,
        Value::Int(value) => Some(*value),
        Value::Float(value) if value.fract() == 0.0 => Some(*value as i64),
        Value::Text(text) => text.trim().parse::<i64>().ok(),
        Value::Json(Json::Number(number)) => number.as_i64(),
        Value::Json(Json::String(text)) => text.trim().parse::<i64>().ok(),
        _ => None,
    };
    if let Some(value) = wired {
        return Ok(value);
    }
    match inputs.params.get(name) {
        None | Some(Json::Null) => Ok(default),
        Some(Json::Number(number)) => {
            number.as_i64().ok_or_else(|| format!("parameter '{name}' must be an integer, got {number}"))
        }
        Some(Json::String(text)) => text
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("parameter '{name}' must be an integer, got {text:?}")),
        Some(other) => Err(format!("parameter '{name}' must be an integer, got {other}")),
    }
}

/// A control/input as a flag.
pub fn bool_control(inputs: &Inputs, name: &str, default: bool) -> Result<bool, String> {
    let wired = match inputs.get(name) {
        Value::None => None,
        Value::Bool(flag) => Some(*flag),
        Value::Int(value) => Some(*value != 0),
        Value::Json(Json::Bool(flag)) => Some(*flag),
        _ => None,
    };
    if let Some(flag) = wired {
        return Ok(flag);
    }
    match inputs.params.get(name) {
        None | Some(Json::Null) => Ok(default),
        Some(Json::Bool(flag)) => Ok(*flag),
        Some(other) => Err(format!("parameter '{name}' must be a flag, got {other}")),
    }
}

/// A port value as JSON (`None` becomes `null`).
pub fn port_json(inputs: &Inputs, name: &str) -> Json {
    inputs.get(name).to_json()
}

/// The `knowledge_graph` handle's options, or the `db_path` control's
/// defaults, or `None` when neither names a graph.
pub fn graph_options(inputs: &Inputs) -> Result<Option<GraphOptions>, String> {
    if let Some(handle) = handle_value(inputs)? {
        let db = handle.get("db_path").and_then(Json::as_str).unwrap_or_default().trim().to_string();
        if !db.is_empty() {
            let mut options = GraphOptions::new(db);
            if let Some(root) =
                handle.get("bundle_root").and_then(Json::as_str).filter(|root| !root.trim().is_empty())
            {
                options = options.bundle_root(Some(root.to_string()));
            }
            if let Some(model) = handle.get("model_id").and_then(Json::as_str) {
                options = options.model_id(model);
            }
            if let Some(dim) = handle.get("embedding_dim").and_then(Json::as_i64) {
                options = options.embedding_dim(dim)?;
            }
            return Ok(Some(options));
        }
    }
    let db = text_control(inputs, "db_path", "")?;
    let db = db.trim();
    if db.is_empty() {
        return Ok(None);
    }
    let mut options = GraphOptions::new(db);
    if let Some(model) = param_text_opt(inputs, "model_id")? {
        options = options.model_id(model);
    }
    let dim = param_text(inputs, "embedding_dim", "")?;
    if !dim.trim().is_empty() {
        let dim = dim
            .trim()
            .parse::<i64>()
            .map_err(|_| format!("embedding_dim must be an integer, got {dim:?}"))?;
        options = options.embedding_dim(dim)?;
    }
    Ok(Some(options))
}

/// The `knowledge_graph` input parsed as a JSON object, when one is wired.
pub fn handle_value(inputs: &Inputs) -> Result<Option<Json>, String> {
    let value = match inputs.get("knowledge_graph") {
        Value::None => return Ok(None),
        Value::Text(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            serde_json::from_str::<Json>(trimmed)
                .map_err(|err| format!("'knowledge_graph' is not a knowledge graph handle: {err}"))?
        }
        Value::Json(value) => value.clone(),
        other => {
            return Err(format!("'knowledge_graph' is not a knowledge graph handle: {}", other.to_json()))
        }
    };
    match &value {
        Json::Null => Ok(None),
        Json::Object(map) if map.is_empty() => Ok(None),
        Json::Object(map) => {
            if !map.contains_key("db_path") {
                return Err("'knowledge_graph' is not a knowledge graph handle: no db_path".to_string());
            }
            Ok(Some(value))
        }
        _ => Err("'knowledge_graph' is not a knowledge graph handle: expected an object".to_string()),
    }
}

/// Parse a ladder width; invalid or non-ladder values are refused instead of
/// being silently clamped to 512.
pub fn parse_dim(text: &str) -> Result<i64, String> {
    let trimmed = text.trim();
    let dim: i64 = trimmed.parse().map_err(|_| {
        format!(
            "embedding_dim {trimmed:?} is not an integer; choose one of {}",
            LADDER_DIMS.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
        )
    })?;
    if LADDER_DIMS.contains(&dim) {
        Ok(dim)
    } else {
        Err(format!(
            "embedding_dim {dim} is not one of the ladder widths {}",
            LADDER_DIMS.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
        ))
    }
}

/// The model id a graph uses when its control is empty.
pub fn model_or_default(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        DEFAULT_MODEL_ID.to_string()
    } else {
        text.to_string()
    }
}

/// `roots` as a list of directory strings.
pub fn roots_of(value: &Json) -> Vec<String> {
    match value {
        Json::Array(items) => items
            .iter()
            .filter_map(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Json::String(text) => {
            text.split(['\n', ',']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
        }
        _ => Vec::new(),
    }
}

/// Every graph database under *roots*, first root first: `<root>/okfgraph.db`
/// and any `*.db` in `<root>/.okfgraph/`.
pub fn find_databases(roots: &[String]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for root in roots {
        let base = PathBuf::from(graphs::expand_home(root));
        let mut candidates = vec![base.join("okfgraph.db")];
        if let Ok(entries) = std::fs::read_dir(base.join(".okfgraph")) {
            let mut graphs: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "db"))
                .collect();
            graphs.sort();
            candidates.extend(graphs);
        }
        for candidate in candidates {
            if candidate.exists() && !found.contains(&candidate) {
                found.push(candidate);
            }
        }
    }
    found
}

/// `(db_path, bundle_root)` with the roots' defaults applied.
pub fn resolve_paths(
    roots: &[String],
    typed_db: &str,
    typed_bundle: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let found = find_databases(roots);
    let db_path = if !typed_db.trim().is_empty() {
        absolute(&graphs::expand_home(typed_db))
    } else if let Some(first) = found.first() {
        first.clone()
    } else {
        match roots.first() {
            Some(root) => absolute(&graphs::expand_home(root)).join(".okfgraph").join("okfgraph.db"),
            None => PathBuf::new(),
        }
    };
    let bundle_root = if !typed_bundle.trim().is_empty() {
        absolute(&graphs::expand_home(typed_bundle))
    } else if db_path.as_os_str().is_empty() {
        PathBuf::new()
    } else {
        bundle_root_for(&db_path)
    };
    Ok((db_path, bundle_root))
}

/// `<graph>/.okfgraph/bundle` for the graph at *db*.
pub fn bundle_root_for(db: &Path) -> PathBuf {
    let parent = db.parent().unwrap_or_else(|| Path::new("."));
    let graph_dir = if parent.file_name().is_some_and(|name| name == ".okfgraph") {
        parent.to_path_buf()
    } else {
        parent.join(".okfgraph")
    };
    graph_dir.join("bundle")
}

fn absolute(path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    std::path::absolute(&path).unwrap_or(path)
}

/// `- <title>: <text>` context block capped at *cap* characters, one hit per
/// line, duplicates dropped.
pub fn context_text(results: &[Json], cap: usize) -> String {
    let mut text = String::new();
    let mut seen = std::collections::BTreeSet::new();
    for result in results {
        let title = field(result, &["title", "id", "concept_id"]).unwrap_or_else(|| "untitled".to_string());
        let body = field(result, &["chunk_text", "description", "text", "body"]).unwrap_or_default();
        let line = if body.is_empty() { format!("- {title}") } else { format!("- {title}: {body}") };
        if !seen.insert(line.clone()) {
            continue;
        }
        if text.len() + line.len() + 1 > cap && !text.is_empty() {
            break;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&line);
    }
    text
}

fn field(value: &Json, fields: &[&str]) -> Option<String> {
    fields
        .iter()
        .find_map(|name| value.get(*name).and_then(Json::as_str))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// A JSON status display value.
pub fn display_status(ctx: &mut weave_node::Ctx<'_>, line: impl Into<String>) {
    ctx.display("status", json!(line.into()));
}

/// Convert an op error into a node error naming the op.
pub fn op_error(op: &str, message: String) -> String {
    format!("{op} was refused: {message}")
}
