// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The Craie node kinds (§10.4) on `weave-declaration-2`.
//!
//! Every kind turns its ports and controls into one `craie.*` call and runs it
//! through [`crate::rpc::dispatch`] on the process registry, so a node compute
//! holds a project handle exactly like an RPC does and computes the same rows.
//! Each kind's declaration is `declarations/<kind>.json`, embedded and
//! finalized by the SDK (module name and state signature).

use std::path::PathBuf;

use serde_json::{json, Map, Value as Json};
use weave_node::prelude::*;
use weave_node::{Inputs, Outputs};

use plugin_common::service::{DetachedContext, DetachedJob};

use crate::registry;
use crate::rpc;

/// Parse an embedded declaration, set its module and compute its signature.
pub fn declaration(text: &str) -> Json {
    let mut decl: Json = serde_json::from_str(text).expect("a craie declaration is valid JSON");
    decl["module"] = Json::String(env!("CARGO_PKG_NAME").to_string());
    weave_node::finalize_declaration(decl)
}

/// A wired, non-empty input port wins over the saved control value.
fn value(inputs: &Inputs, name: &str) -> Option<Json> {
    match inputs.get(name) {
        Value::None => {}
        Value::Text(text) if text.trim().is_empty() => {}
        Value::Json(Json::Null) => {}
        Value::Json(Json::String(text)) if text.trim().is_empty() => {}
        other => return Some(other.to_json()),
    }
    inputs.params.get(name).filter(|value| !value.is_null()).cloned()
}

fn text(inputs: &Inputs, name: &str) -> Result<Option<String>, String> {
    match value(inputs, name) {
        None => Ok(None),
        Some(Json::String(text)) => Ok(Some(text.trim().to_string()).filter(|text| !text.is_empty())),
        Some(Json::Number(number)) => Ok(Some(number.to_string())),
        Some(other) => Err(format!("'{name}' must be text, got {other}")),
    }
}

fn int(inputs: &Inputs, name: &str) -> Result<Option<i64>, String> {
    match value(inputs, name) {
        None => Ok(None),
        Some(Json::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
            .map(Some)
            .ok_or_else(|| format!("'{name}' must be an integer, got {number}")),
        Some(Json::String(text)) => {
            text.trim().parse().map(Some).map_err(|_| format!("'{name}' must be an integer, got {text:?}"))
        }
        Some(other) => Err(format!("'{name}' must be an integer, got {other}")),
    }
}

fn float(inputs: &Inputs, name: &str) -> Result<Option<f64>, String> {
    match value(inputs, name) {
        None => Ok(None),
        Some(Json::Number(number)) => Ok(number.as_f64()),
        Some(Json::String(text)) => {
            text.trim().parse().map(Some).map_err(|_| format!("'{name}' must be a number, got {text:?}"))
        }
        Some(other) => Err(format!("'{name}' must be a number, got {other}")),
    }
}

fn flag(inputs: &Inputs, name: &str) -> Result<Option<bool>, String> {
    match value(inputs, name) {
        None => Ok(None),
        Some(Json::Bool(flag)) => Ok(Some(flag)),
        Some(Json::Number(number)) => Ok(Some(number.as_i64().unwrap_or(0) != 0)),
        Some(other) => Err(format!("'{name}' must be a flag, got {other}")),
    }
}

/// A list of names: a wired list, or comma-separated text.
fn names(inputs: &Inputs, name: &str) -> Result<Option<Vec<String>>, String> {
    let list: Vec<String> = match value(inputs, name) {
        None => return Ok(None),
        Some(Json::Array(items)) => items.iter().filter_map(Json::as_str).map(str::to_string).collect(),
        Some(Json::String(text)) => text.split(',').map(str::to_string).collect(),
        Some(other) => return Err(format!("'{name}' must be a list or comma-separated text, got {other}")),
    };
    let list: Vec<String> =
        list.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    Ok((!list.is_empty()).then_some(list))
}

/// A choice control's token, checked against its options.
fn choice(inputs: &Inputs, name: &str, options: &[&str]) -> Result<String, String> {
    let token = text(inputs, name)?.unwrap_or_else(|| options[0].to_string());
    if options.contains(&token.as_str()) {
        Ok(token)
    } else {
        Err(format!("'{name}' is one of {}, not {token:?}", options.join(", ")))
    }
}

/// The project root: the `project` handle's `root`, else the `root` control.
fn root(inputs: &Inputs) -> Result<Option<PathBuf>, String> {
    if let Value::Json(Json::Object(project)) = inputs.get("project") {
        if let Some(root) =
            project.get("root").and_then(Json::as_str).map(str::trim).filter(|r| !r.is_empty())
        {
            return Ok(Some(PathBuf::from(root)));
        }
    }
    Ok(text(inputs, "root")?.map(PathBuf::from))
}

/// What a kind's compute will call.
#[derive(Clone, Debug, Default)]
pub struct Prepared {
    pub method: &'static str,
    pub root: Option<PathBuf>,
    pub params: Map<String, Json>,
}

impl Prepared {
    fn new(inputs: &Inputs, method: &'static str) -> Result<Prepared, String> {
        Ok(Prepared { method, root: root(inputs)?, params: Map::new() })
    }

    fn set(&mut self, name: &str, value: Option<impl Into<Json>>) -> &mut Self {
        if let Some(value) = value {
            self.params.insert(name.to_string(), value.into());
        }
        self
    }

    /// The `craie.*` params, including `root`.
    pub fn rpc_params(&self) -> Json {
        let mut params = self.params.clone();
        if let Some(root) = &self.root {
            params.insert("root".into(), json!(root.to_string_lossy()));
        }
        Json::Object(params)
    }

    fn call(&self, ctx: &mut Ctx) -> Result<Json, String> {
        rpc::dispatch(registry::global(), self.method, &self.rpc_params(), None, ctx).map_err(|err| {
            let message = err["message"].as_str().unwrap_or("craie call failed");
            if message.starts_with(self.method) {
                message.to_string()
            } else {
                format!("{}: {message}", self.method)
            }
        })
    }
}

fn status(ctx: &mut Ctx, text: impl Into<String>) {
    ctx.display("status", text.into());
}

const NO_ROOT: &str = "No project: wire a Craie Project node or set root.";

fn no_root(ctx: &mut Ctx) {
    status(ctx, NO_ROOT);
}

fn root_label(prepared: &Prepared) -> String {
    prepared.root.as_ref().map(|root| root.display().to_string()).unwrap_or_default()
}

/// Run a list-returning call: outputs `rows` and `count`.
fn run_rows(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    if prepared.root.is_none() {
        no_root(ctx);
        return Ok(vec![("rows", json!([])), ("count", json!(0))]);
    }
    let rows = match prepared.call(ctx)? {
        Json::Array(rows) => rows,
        Json::Null => Vec::new(),
        other => vec![other],
    };
    let count = rows.len();
    status(ctx, format!("{count} row(s) · {}", root_label(prepared)));
    Ok(vec![("rows", Json::Array(rows)), ("count", json!(count as i64))])
}

/// Run a report-returning call: outputs `result`.
fn run_row(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    if prepared.root.is_none() {
        no_root(ctx);
        return Ok(vec![("result", Json::Null)]);
    }
    let result = prepared.call(ctx)?;
    status(ctx, format!("{} · {}", prepared.method, root_label(prepared)));
    Ok(vec![("result", result)])
}

macro_rules! craie_kind {
    ($ty:ident, $kind:literal, $file:literal, resident = $resident:literal, $prepare:expr, $run:expr) => {
        #[derive(Default)]
        pub struct $ty {
            prepared: Prepared,
            outputs: Vec<(&'static str, Json)>,
        }

        impl Compute for $ty {
            fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
                let run: fn(&Prepared, &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> = $run;
                self.outputs = run(&self.prepared, ctx)?;
                Ok(())
            }
        }

        impl Node for $ty {
            const KIND: &'static str = $kind;
            const STATE_API: u32 = 1;
            const RESIDENT: bool = $resident;

            fn declaration() -> Json {
                declaration(include_str!(concat!("../declarations/", $file)))
            }

            fn read(inputs: &Inputs) -> Result<Self, String> {
                let prepare: fn(&Inputs) -> Result<Prepared, String> = $prepare;
                Ok($ty { prepared: prepare(inputs)?, outputs: Vec::new() })
            }

            fn write(self, outputs: &mut Outputs) {
                for (name, value) in self.outputs {
                    outputs.set(name, value);
                }
            }

            fn write_outputs(&mut self, outputs: &mut Outputs) {
                for (name, value) in std::mem::take(&mut self.outputs) {
                    outputs.set(name, value);
                }
            }

            fn migrate(from_api: u32, state: &str) -> Result<String, String> {
                weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
            }
        }
    };
}

/// `craie.project`'s reindex choices.
const REINDEX: [&str; 3] = ["none", "incremental", "full"];

fn prepare_project(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.status")?;
    let reindex = choice(inputs, "reindex", &REINDEX)?;
    if reindex != "none" {
        prepared.method = "craie.reindex";
        prepared.set("full", Some(reindex == "full"));
    }
    Ok(prepared)
}

fn run_project(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    // Its display is `message`: `status` is an output here, and Weave refuses a
    // set whose control shares its name with an output (WL111).
    let Some(root) = prepared.root.clone() else {
        ctx.display("message", NO_ROOT);
        return Ok(vec![("project", Json::Null), ("status", Json::Null)]);
    };
    let mut reindexed = Json::Null;
    if prepared.method == "craie.reindex" {
        reindexed = prepared.call(ctx)?;
    }
    let status_call = Prepared { method: "craie.status", root: Some(root.clone()), params: Map::new() };
    let index_status = status_call.call(ctx)?;
    let canonical = core_indexer::engine::canonical_root(&root);
    let project = json!({
        "root": canonical.to_string_lossy(),
        "status": index_status,
        "reindex": reindexed,
    });
    ctx.display(
        "message",
        format!("{} · {}", canonical.display(), if reindexed.is_null() { "loaded" } else { "reindexed" }),
    );
    Ok(vec![("project", project), ("status", index_status)])
}

const SEARCH_MODES: [&str; 3] = ["keyword", "semantic", "hybrid"];

fn prepare_search(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.search")?;
    prepared
        .set("query", text(inputs, "query")?)
        .set("mode", Some(choice(inputs, "mode", &SEARCH_MODES)?))
        .set("kind", text(inputs, "kind")?)
        .set("top_k", int(inputs, "top_k")?);
    Ok(prepared)
}

const DIRECTIONS: [&str; 3] = ["both", "upstream", "downstream"];

fn prepare_explore(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.explore")?;
    prepared
        .set("query", text(inputs, "query")?)
        .set("symbols", names(inputs, "symbols")?)
        .set("direction", Some(choice(inputs, "direction", &DIRECTIONS)?))
        .set("max_files", int(inputs, "max_files")?);
    Ok(prepared)
}

const CALL_DIRECTIONS: [&str; 2] = ["callers", "callees"];

fn prepare_callers(inputs: &Inputs) -> Result<Prepared, String> {
    let method = match choice(inputs, "direction", &CALL_DIRECTIONS)?.as_str() {
        "callees" => "craie.callees",
        _ => "craie.callers",
    };
    let mut prepared = Prepared::new(inputs, method)?;
    prepared.set("entity_id", text(inputs, "entity_id")?);
    Ok(prepared)
}

fn prepare_affected(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.affected")?;
    prepared.set("entity_id", text(inputs, "entity_id")?).set("max_depth", int(inputs, "max_depth")?);
    Ok(prepared)
}

const STRICTNESS: [&str; 3] = ["normal", "strict", "loose"];

fn prepare_smells(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.smells")?;
    prepared
        .set("strictness", Some(choice(inputs, "strictness", &STRICTNESS)?))
        .set("rule_id", text(inputs, "rule_id")?)
        .set("entity_id", text(inputs, "entity_id")?);
    Ok(prepared)
}

fn prepare_dead_code(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.dead_code")?;
    prepared
        .set("min_confidence", float(inputs, "min_confidence")?)
        .set("include_test_reachable", flag(inputs, "include_test_reachable")?)
        .set("max_findings", int(inputs, "max_findings")?);
    Ok(prepared)
}

fn prepare_clones(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.clones")?;
    prepared
        .set("min_lines", int(inputs, "min_lines")?)
        .set("min_similarity", float(inputs, "min_similarity")?)
        .set("max_groups", int(inputs, "max_groups")?);
    Ok(prepared)
}

const LEVELS: [&str; 3] = ["file", "function", "type"];

fn prepare_cycles(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.cycles")?;
    prepared.set("level", Some(choice(inputs, "level", &LEVELS)?)).set("min_size", int(inputs, "min_size")?);
    Ok(prepared)
}

fn prepare_coupling(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.coupling")?;
    prepared
        .set("min_fanout", int(inputs, "min_fanout")?)
        .set("min_complexity", int(inputs, "min_complexity")?)
        .set("types", text(inputs, "types")?);
    Ok(prepared)
}

const ANNOTATION_VIEWS: [&str; 3] = ["annotations", "comments", "open_items"];

fn prepare_annotations(inputs: &Inputs) -> Result<Prepared, String> {
    let view = choice(inputs, "view", &ANNOTATION_VIEWS)?;
    let method = match view.as_str() {
        "comments" => "craie.comments",
        "open_items" => "craie.open_items",
        _ => "craie.annotations",
    };
    let mut prepared = Prepared::new(inputs, method)?;
    if view == "open_items" {
        prepared.set("scope", text(inputs, "target")?);
    } else {
        prepared.set("target", text(inputs, "target")?);
    }
    Ok(prepared)
}

const HISTORY_VIEWS: [&str; 2] = ["history", "blame"];

fn prepare_history(inputs: &Inputs) -> Result<Prepared, String> {
    let method = match choice(inputs, "view", &HISTORY_VIEWS)?.as_str() {
        "blame" => "craie.blame",
        _ => "craie.history",
    };
    let mut prepared = Prepared::new(inputs, method)?;
    prepared.set("file", text(inputs, "file")?);
    Ok(prepared)
}

craie_kind!(
    ProjectNode,
    "craie.project",
    "craie.project.json",
    resident = true,
    prepare_project,
    run_project
);
craie_kind!(SearchNode, "craie.search", "craie.search.json", resident = false, prepare_search, run_rows);
craie_kind!(ExploreNode, "craie.explore", "craie.explore.json", resident = false, prepare_explore, run_row);
craie_kind!(CallersNode, "craie.callers", "craie.callers.json", resident = false, prepare_callers, run_rows);
craie_kind!(
    AffectedNode,
    "craie.affected",
    "craie.affected.json",
    resident = false,
    prepare_affected,
    run_row
);
craie_kind!(SmellsNode, "craie.smells", "craie.smells.json", resident = false, prepare_smells, run_rows);
craie_kind!(
    DeadCodeNode,
    "craie.dead_code",
    "craie.dead_code.json",
    resident = false,
    prepare_dead_code,
    run_rows
);
craie_kind!(ClonesNode, "craie.clones", "craie.clones.json", resident = false, prepare_clones, run_rows);
craie_kind!(CyclesNode, "craie.cycles", "craie.cycles.json", resident = false, prepare_cycles, run_rows);
craie_kind!(
    CouplingNode,
    "craie.coupling",
    "craie.coupling.json",
    resident = false,
    prepare_coupling,
    run_rows
);
craie_kind!(
    AnnotationsNode,
    "craie.annotations",
    "craie.annotations.json",
    resident = false,
    prepare_annotations,
    run_row
);
craie_kind!(HistoryNode, "craie.history", "craie.history.json", resident = false, prepare_history, run_row);

weave_node::export!(
    ProjectNode,
    SearchNode,
    ExploreNode,
    CallersNode,
    AffectedNode,
    SmellsNode,
    DeadCodeNode,
    ClonesNode,
    CyclesNode,
    CouplingNode,
    AnnotationsNode,
    HistoryNode,
);

/// The kind names, in manifest order.
pub const KINDS: [&str; 12] = [
    "craie.project",
    "craie.search",
    "craie.explore",
    "craie.callers",
    "craie.affected",
    "craie.smells",
    "craie.dead_code",
    "craie.clones",
    "craie.cycles",
    "craie.coupling",
    "craie.annotations",
    "craie.history",
];

/// The service loop's detach handler: a `craie.project` compute that
/// reindexes runs detached, so the host stays responsive and the reindex
/// streams progress and honours `cancel`.
pub fn detach(kind: &str, inputs: &Inputs, state: Option<&str>) -> Option<DetachedJob> {
    if kind != "craie.project" || text(inputs, "reindex").ok().flatten().is_none_or(|r| r == "none") {
        return None;
    }
    let kind = kind.to_string();
    let inputs = inputs.clone();
    let state = state.map(str::to_string);
    Some(Box::new(move |mut ctx: DetachedContext| {
        let instance = ctx.instance();
        WEAVE_NODES.compute_instance(instance, &kind, &inputs, &mut ctx, state)
    }))
}

/// Build the call a kind would make for *inputs* (tests and parity checks).
pub fn prepare(kind: &str, inputs: &Inputs) -> Result<Prepared, String> {
    match kind {
        "craie.project" => prepare_project(inputs),
        "craie.search" => prepare_search(inputs),
        "craie.explore" => prepare_explore(inputs),
        "craie.callers" => prepare_callers(inputs),
        "craie.affected" => prepare_affected(inputs),
        "craie.smells" => prepare_smells(inputs),
        "craie.dead_code" => prepare_dead_code(inputs),
        "craie.clones" => prepare_clones(inputs),
        "craie.cycles" => prepare_cycles(inputs),
        "craie.coupling" => prepare_coupling(inputs),
        "craie.annotations" => prepare_annotations(inputs),
        "craie.history" => prepare_history(inputs),
        other => Err(format!("unknown craie kind {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(params: Json) -> Inputs {
        Inputs::new(Vec::new(), params.as_object().cloned().unwrap_or_default())
    }

    #[test]
    fn declarations_are_clean_weave_declaration_2() {
        let decls = WEAVE_NODES.declarations();
        let names: Vec<&str> = decls.iter().filter_map(|d| d["kind"].as_str()).collect();
        assert_eq!(names, KINDS);
        for decl in &decls {
            let kind = decl["kind"].as_str().unwrap();
            assert_eq!(decl["format"], "weave-declaration-2", "{kind}");
            assert_eq!(decl["module"], "craie", "{kind}");
            assert_eq!(decl["provider"], "process", "{kind}");
            assert!(decl["meta"]["summary"].as_str().is_some_and(|s| !s.is_empty()), "{kind}: summary");
            assert!(
                decl["meta"]["description"].as_str().is_some_and(|s| !s.is_empty()),
                "{kind}: description"
            );
            assert!(decl["effects"].is_object(), "{kind}: effects");
            assert!(decl["state"]["signature"].as_str().unwrap_or_default().starts_with("sha256:"), "{kind}");
            assert_eq!(
                decl["resident"].as_bool().unwrap_or(false),
                kind == "craie.project",
                "{kind}: resident"
            );
            // No stored field equals the reader's default.
            for (key, default) in [
                ("examples", json!([])),
                ("structure", json!({"dynamic": false, "keys": []})),
                ("resident", json!(false)),
            ] {
                assert_ne!(decl.get(key), Some(&default), "{kind}: {key} equals its default");
            }
            assert_ne!(decl["meta"].get("supersedes"), Some(&json!([])), "{kind}: meta.supersedes");
            for (key, default) in [
                ("reads", json!([])),
                ("writes", json!([])),
                ("destructive", json!(false)),
                ("net", json!(false)),
                ("gpu", json!(false)),
                ("deterministic", json!(true)),
                ("cost", json!("cheap")),
            ] {
                assert_ne!(
                    decl["effects"].get(key),
                    Some(&default),
                    "{kind}: effects.{key} equals its default"
                );
            }
            for port in decl["ports"]["inputs"].as_array().into_iter().flatten() {
                assert_ne!(port.get("required"), Some(&json!(true)), "{kind}: input required: true");
                assert_ne!(port.get("fallback"), Some(&Json::Null), "{kind}: input fallback: null");
                assert!(
                    port["description"].as_str().is_some_and(|d| !d.is_empty()),
                    "{kind}: port description"
                );
                if let Some(ctrl_name) =
                    port.get("fallback").and_then(Json::as_str).and_then(|s| s.strip_prefix("control:"))
                {
                    let ctrl = decl["controls"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|c| c["name"] == ctrl_name)
                        .unwrap_or_else(|| panic!("{kind}: missing fallback control {ctrl_name}"));
                    assert_eq!(ctrl["role"], "BIDIRECTIONAL", "{kind}: control {ctrl_name} role");
                }
            }
            for port in decl["ports"]["outputs"].as_array().into_iter().flatten() {
                assert_ne!(port.get("streams"), Some(&json!(false)), "{kind}: output streams: false");
                assert!(
                    port["description"].as_str().is_some_and(|d| !d.is_empty()),
                    "{kind}: port description"
                );
            }
            let outputs = decl["ports"]["outputs"].as_array().expect("outputs");
            for control in decl["controls"].as_array().into_iter().flatten() {
                assert!(
                    outputs.iter().all(|port| port["name"] != control["name"]),
                    "{kind}: control {} shares its name with an output (WL111)",
                    control["name"]
                );
                assert_ne!(control.get("persisted"), Some(&json!(true)), "{kind}: control persisted: true");
                assert!(
                    control["description"].as_str().is_some_and(|d| !d.is_empty()),
                    "{kind}: control doc"
                );
                if control["kind"] == "choice" {
                    for option in control["options"].as_array().expect("options") {
                        let token = option["value"].as_str().expect("token");
                        assert!(token.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{kind}: {token}");
                        assert!(option["doc"].as_str().is_some(), "{kind}: option {token} doc");
                    }
                }
            }
        }
    }

    #[test]
    fn choice_options_match_the_kinds() {
        let decls = WEAVE_NODES.declarations();
        let options = |kind: &str, control: &str| -> Vec<String> {
            let decl = decls.iter().find(|d| d["kind"] == kind).unwrap();
            let control = decl["controls"].as_array().unwrap().iter().find(|c| c["name"] == control).unwrap();
            control["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["value"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(options("craie.project", "reindex"), REINDEX);
        assert_eq!(options("craie.search", "mode"), SEARCH_MODES);
        assert_eq!(options("craie.explore", "direction"), DIRECTIONS);
        assert_eq!(options("craie.callers", "direction"), CALL_DIRECTIONS);
        assert_eq!(options("craie.smells", "strictness"), STRICTNESS);
        assert_eq!(options("craie.cycles", "level"), LEVELS);
        assert_eq!(options("craie.annotations", "view"), ANNOTATION_VIEWS);
        assert_eq!(options("craie.history", "view"), HISTORY_VIEWS);
    }

    #[test]
    fn control_defaults_equal_the_api_defaults() {
        // A node with untouched controls makes the same call as an RPC with
        // no params: every numeric/flag/choice control default is the
        // CodeRadar parameter type's default.
        for decl in WEAVE_NODES.declarations() {
            let kind = decl["kind"].as_str().unwrap();
            let mut params = Map::new();
            for control in decl["controls"].as_array().into_iter().flatten() {
                if let (Some(name), Some(default)) = (control["name"].as_str(), control.get("default")) {
                    params.insert(name.to_string(), default.clone());
                }
            }
            let prepared = prepare(kind, &inputs(Json::Object(params))).unwrap();
            let defaults = (rpc::method(prepared.method).unwrap().defaults)();
            for (name, value) in &prepared.params {
                assert_eq!(
                    defaults.get(name),
                    Some(value),
                    "{kind}: control {name} default differs from the API"
                );
            }
        }
    }

    #[test]
    fn project_handle_root_wins_over_the_root_control() {
        let mut with_handle = inputs(json!({"root": "D:/control"}));
        with_handle.ports.push(("project".into(), Value::Json(json!({"root": "D:/handle"}))));
        assert_eq!(root(&with_handle).unwrap(), Some(PathBuf::from("D:/handle")));
        assert_eq!(root(&inputs(json!({"root": "D:/control"}))).unwrap(), Some(PathBuf::from("D:/control")));
        assert_eq!(root(&inputs(json!({"root": ""}))).unwrap(), None);
    }

    #[test]
    fn kinds_route_to_their_methods() {
        let p = prepare("craie.callers", &inputs(json!({"direction": "callees", "entity_id": "a"}))).unwrap();
        assert_eq!(p.method, "craie.callees");
        let p = prepare("craie.history", &inputs(json!({"view": "blame", "file": "a.py"}))).unwrap();
        assert_eq!(p.method, "craie.blame");
        let p =
            prepare("craie.annotations", &inputs(json!({"view": "open_items", "target": "src"}))).unwrap();
        assert_eq!((p.method, p.params.get("scope")), ("craie.open_items", Some(&json!("src"))));
        let p = prepare("craie.project", &inputs(json!({"reindex": "full"}))).unwrap();
        assert_eq!((p.method, p.params.get("full")), ("craie.reindex", Some(&json!(true))));
        let p = prepare("craie.explore", &inputs(json!({"symbols": "a, b,,"}))).unwrap();
        assert_eq!(p.params.get("symbols"), Some(&json!(["a", "b"])));
        assert!(prepare("craie.cycles", &inputs(json!({"level": "galaxy"}))).is_err());
    }

    #[test]
    fn only_a_reindexing_project_detaches() {
        assert!(detach("craie.project", &inputs(json!({"reindex": "full"})), None).is_some());
        assert!(detach("craie.project", &inputs(json!({"reindex": "none"})), None).is_none());
        assert!(detach("craie.project", &inputs(json!({})), None).is_none());
        assert!(detach("craie.search", &inputs(json!({"reindex": "full"})), None).is_none());
    }
}
