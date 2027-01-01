// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `contract/craie-rpc-1.json`: the method list and a JSON Schema per method,
//! generated from the method table and CodeRadar's parameter types (§10.3).
//!
//! Each parameter schema is built from the type's serde defaults: a field's
//! JSON type and default come from its default value, and `Option` fields
//! (whose default is `null`) take their type from the table's hints. The
//! contract test checks that every hinted shape deserializes into the real
//! type, and that the committed file matches this output
//! (`CRAIE_BLESS=1 cargo test -p craie --test contract` or
//! `craie contract > plugins/craie/contract/craie-rpc-1.json` rewrites it).

use serde_json::{json, Map, Value as Json};

use crate::rpc::{self, Access, Method, Shape};

/// The contract name and major version.
pub const CONTRACT: &str = "craie-rpc";
pub const CONTRACT_MAJOR: u64 = 1;

/// The committed contract file, relative to the crate.
pub const CONTRACT_PATH: &str = "contract/craie-rpc-1.json";

/// JSON Schema for one hint (`string`, `integer`, `number`, `boolean`,
/// `array<T>`, or `A|B` alternatives).
pub fn hint_schema(hint: &str, nullable: bool) -> Json {
    let alternatives: Vec<Json> = hint.split('|').map(|alt| single_hint(alt.trim())).collect();
    let mut schema = if alternatives.len() == 1 {
        alternatives.into_iter().next().unwrap_or_else(|| json!({}))
    } else {
        json!({"anyOf": alternatives})
    };
    if nullable {
        schema = match schema {
            Json::Object(mut object) if object.get("type").is_some_and(Json::is_string) => {
                let ty = object.remove("type").unwrap_or(Json::Null);
                object.insert("type".into(), json!([ty, "null"]));
                Json::Object(object)
            }
            Json::Object(mut object) if object.contains_key("anyOf") => {
                if let Some(Json::Array(list)) = object.get_mut("anyOf") {
                    list.push(json!({"type": "null"}));
                }
                Json::Object(object)
            }
            other => other,
        };
    }
    schema
}

fn single_hint(hint: &str) -> Json {
    if let Some(inner) = hint.strip_prefix("array<").and_then(|rest| rest.strip_suffix('>')) {
        return json!({"type": "array", "items": single_hint(inner)});
    }
    json!({"type": hint})
}

/// A sample value of a hint's first alternative (for the deserialization check).
pub fn hint_sample(hint: &str) -> Json {
    let first = hint.split('|').next().unwrap_or("string").trim();
    if let Some(inner) = first.strip_prefix("array<").and_then(|rest| rest.strip_suffix('>')) {
        return json!([hint_sample(inner)]);
    }
    match first {
        "integer" => json!(1),
        "number" => json!(0.5),
        "boolean" => json!(true),
        _ => json!("x"),
    }
}

fn value_schema(value: &Json) -> Result<Json, String> {
    Ok(match value {
        Json::Bool(_) => json!({"type": "boolean"}),
        Json::Number(number) if number.is_i64() || number.is_u64() => json!({"type": "integer"}),
        Json::Number(_) => json!({"type": "number"}),
        Json::String(_) => json!({"type": "string"}),
        Json::Array(items) => match items.first() {
            Some(first) => json!({"type": "array", "items": value_schema(first)?}),
            None => return Err("an empty array default needs a hint".to_string()),
        },
        Json::Object(_) => json!({"type": "object"}),
        Json::Null => return Err("a null default needs a hint".to_string()),
    })
}

fn param_enum(method_name: &str, field: &str) -> Option<&'static [&'static str]> {
    match (method_name, field) {
        ("craie.search", "mode") => Some(&["keyword", "semantic", "hybrid"]),
        ("craie.explore", "direction") => Some(&["both", "upstream", "downstream"]),
        ("craie.traverse", "direction") => Some(&["both", "upstream", "downstream", "in", "out"]),
        ("craie.smells", "strictness") => Some(&["normal", "strict", "loose"]),
        ("craie.cycles", "level") => Some(&["file", "function", "type"]),
        ("craie.pr_brief" | "craie.pr_check" | "craie.issue_draft" | "craie.issue_from_diff", "format") => {
            Some(&crate::workflow::FORMATS)
        }
        _ => None,
    }
}

/// The parameter schema of one method.
pub fn params_schema(method: &Method) -> Result<Json, String> {
    let mut properties = Map::new();
    let mut required: Vec<Json> = Vec::new();
    if method.access != Access::Meta {
        properties.insert(
            "root".into(),
            json!({
                "type": "string",
                "description": "The project directory. Required in service mode; serve mode defaults it to --root.",
            }),
        );
        required.push(json!("root"));
    }
    let defaults = (method.defaults)();
    let Json::Object(fields) = defaults else {
        return Err(format!("{}: parameter defaults are not an object", method.name));
    };
    for (field, default) in fields {
        let hint = method.hints.iter().find(|(name, _)| *name == field).map(|(_, hint)| *hint);
        let mut schema = match hint {
            Some(hint) => hint_schema(hint, default.is_null()),
            None => value_schema(&default).map_err(|why| format!("{}.{field}: {why}", method.name))?,
        };
        if let Json::Object(object) = &mut schema {
            object.insert("default".into(), default);
            if let Some(allowed) = param_enum(method.name, &field) {
                object.insert("enum".into(), json!(allowed));
            }
        }
        properties.insert(field, schema);
    }
    for (name, _) in method.hints {
        if !properties.contains_key(*name) {
            return Err(format!("{}: hint for unknown field {name}", method.name));
        }
    }
    for name in method.required {
        if !properties.contains_key(*name) {
            return Err(format!("{}: required field {name} is not a parameter", method.name));
        }
        required.push(json!(name));
    }
    Ok(json!({"type": "object", "properties": properties, "required": required}))
}

fn result_schema(method: &Method) -> Json {
    match method.name {
        "craie.ping" => json!({
            "type": "object",
            "description": "Craie liveness response: {\"pong\": true, \"engine\": \"craie\", \"version\": \"...\"}.",
        }),
        "craie.methods" => json!({
            "type": "object",
            "description": "This craie-rpc-1 contract document (methods, schemas, transports, and error codes).",
        }),
        "craie.projects" => json!({
            "type": "object",
            "description": "Registry status: idle_ms, projects (root, loaded, loading, users, idle_ms, embedding_endpoint, watching), loads, and evictions.",
        }),
        "craie.branch_create" => json!({
            "type": "object",
            "description": "Branch report: branch, commit, start_point, switch, switched, created (false on a dry run) and dry_run.",
        }),
        "craie.commit" => json!({
            "type": "object",
            "description": "Commit report: commit (null on a dry run), branch, message, files, committed (false on a dry run) and dry_run.",
        }),
        _ => match method.shape {
            Shape::Row => json!({
                "description": "One CodeRadar row or report, exactly as the CodeRadar CLI prints it (stamped with schema_version where CodeRadar stamps it).",
            }),
            Shape::Rows => json!({
                "type": "array",
                "description": "CodeRadar rows, exactly as the CodeRadar CLI prints them.",
                "items": {},
            }),
        },
    }
}

/// Generate the whole contract.
pub fn try_generate() -> Result<Json, String> {
    let mut methods = Vec::new();
    for method in rpc::methods() {
        methods.push(json!({
            "name": method.name,
            "api": method.api,
            "access": method.access.as_str(),
            "summary": method.summary,
            "params": params_schema(method)?,
            "result": result_schema(method),
        }));
    }
    Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "contract": CONTRACT,
        "version": format!("{CONTRACT_MAJOR}.0"),
        "namespace": "craie",
        "coderadar": "0.20",
        "transports": {
            "weave-node": "craie --weave-node: weave-node 2.0 service child; {\"op\":\"rpc\"} / {\"op\":\"rpc_cancel\"} frames, replies {\"op\":\"rpc_result\"}. service_rpc drops progress frames (weave-node 2.0 has no RPC progress frame); detached craie.project reindex node computes emit progress frames.",
            "serve": "craie serve --root <repo>: JSON-RPC 2.0, one JSON object per line on stdin/stdout; cancel with the $/cancelRequest notification {\"id\": k}; long calls send craie.progress notifications {\"id\", \"done\", \"message\"}.",
        },
        "access": {
            "read": "Runs concurrently with every other call on the project.",
            "write": "Serialized per project with other writes and reindexes; never blocks reads. Git writes run the user's git without reading input and stop on cancel; commands are stopped after 60 s, and git commit after 10 minutes for hooks.",
            "reindex": "Serialized like write, on a tracked worker; reports progress (serve mode) and returns -32800 promptly when cancelled. A cancel before the worker acquires the write lock skips the build; once CodeRadar starts building (or computing embeddings), the background worker finishes and publishes atomically under its write lock and is joined within the shutdown budget.",
            "publish": "Can post outside the machine (GitHub filing through gh); takes no lock, so it blocks nothing. A cancel stops it before and while gh runs; if gh was already creating the issue or pull request, the call returns -32000 with data.kind FilingUnconfirmed because GitHub may already have it. Otherwise a cancel returns -32800 (Cancelled). Each gh call is bounded by [github] timeout_secs (default 60; 0 disables it).",
            "meta": "Touches no project.",
        },
        "errors": {
            "-32601": "Unknown method.",
            "-32602": "Invalid params, or CodeRadar's InvalidRequest (data.kind).",
            "-32603": "Internal error.",
            "-32000": "Any other CodeRadar error; data.kind names it (EngineError, RuntimeError, MissingDependency, ...).",
            "-32800": "The call was cancelled (Cancelled). A filing cancelled before creating posted nothing; an unconfirmed filing returns -32000 with data.kind FilingUnconfirmed. A stopped Git command may have been interrupted mid-command.",
        },
        "methods": methods,
    }))
}

/// [`try_generate`], panicking on a table error (a programming error caught
/// by the contract test).
pub fn generate() -> Json {
    try_generate().unwrap_or_else(|why| panic!("craie-rpc contract: {why}"))
}

/// The generated contract as the committed file's text.
pub fn render() -> String {
    let mut text = serde_json::to_string_pretty(&generate()).unwrap_or_default();
    text.push('\n');
    text
}
