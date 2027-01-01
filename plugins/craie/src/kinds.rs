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

use core_indexer::workflow::{FilingReport, IssueDraft, IssueFromDiffReport, PrBrief, PrCheckReport};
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

fn prepare_pr_brief(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.pr_brief")?;
    prepared
        .set("base", text(inputs, "base")?)
        .set("head", text(inputs, "head")?)
        .set("worktree", flag(inputs, "worktree")?)
        .set("reviewer_limit", int(inputs, "reviewer_limit")?);
    Ok(prepared)
}

/// Read a report back into CodeRadar's type, which renders its Markdown.
fn report<T: for<'de> serde::Deserialize<'de>>(prepared: &Prepared, result: &Json) -> Result<T, String> {
    T::deserialize(result).map_err(|err| format!("{}: unexpected result: {err}", prepared.method))
}

fn run_pr_brief(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    if prepared.root.is_none() {
        no_root(ctx);
        return Ok(vec![("result", Json::Null), ("markdown", json!(""))]);
    }
    let result = prepared.call(ctx)?;
    let brief: PrBrief = report(prepared, &result)?;
    status(ctx, format!("{} file(s) changed · {}", brief.summary.changed_files.len(), root_label(prepared)));
    Ok(vec![("markdown", json!(brief.to_markdown())), ("result", result)])
}

fn prepare_pr_check(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.pr_check")?;
    prepared
        .set("base", text(inputs, "base")?)
        .set("head", text(inputs, "head")?)
        .set("worktree", flag(inputs, "worktree")?)
        .set("strict", flag(inputs, "strict")?);
    Ok(prepared)
}

fn run_pr_check(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    if prepared.root.is_none() {
        no_root(ctx);
        return Ok(vec![
            ("verdict", json!("")),
            ("findings", json!([])),
            ("count", json!(0)),
            ("markdown", json!("")),
            ("result", Json::Null),
        ]);
    }
    let result = prepared.call(ctx)?;
    let check: PrCheckReport = report(prepared, &result)?;
    let count = check.findings.len();
    status(ctx, format!("{} · {count} finding(s) · {}", check.status, root_label(prepared)));
    Ok(vec![
        ("verdict", json!(check.status)),
        ("findings", result["findings"].clone()),
        ("count", json!(count as i64)),
        ("markdown", json!(check.to_markdown())),
        ("result", result),
    ])
}

/// `craie.issue_draft`'s sources: what the drafts are about.
const ISSUE_SOURCES: [&str; 2] = ["targets", "pr_check"];

fn prepare_issue_draft(inputs: &Inputs) -> Result<Prepared, String> {
    let depth = int(inputs, "depth")?;
    let compact = flag(inputs, "compact")?;
    if choice(inputs, "source", &ISSUE_SOURCES)? == "pr_check" {
        let mut prepared = Prepared::new(inputs, "craie.issue_from_diff")?;
        let mut draft = Map::new();
        if let Some(depth) = depth {
            draft.insert("depth".into(), json!(depth));
        }
        if let Some(compact) = compact {
            draft.insert("compact".into(), json!(compact));
        }
        prepared
            .set("base", text(inputs, "base")?)
            .set("head", text(inputs, "head")?)
            .set("worktree", flag(inputs, "worktree")?)
            .set("draft", Some(Json::Object(draft)));
        return Ok(prepared);
    }
    let mut prepared = Prepared::new(inputs, "craie.issue_draft")?;
    prepared
        .set("symbols", names(inputs, "symbols")?)
        .set("at", names(inputs, "at")?)
        .set("paths", names(inputs, "paths")?)
        .set("trace", text(inputs, "trace")?)
        .set("depth", depth)
        .set("compact", compact);
    Ok(prepared)
}

fn run_issue_draft(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    if prepared.root.is_none() {
        no_root(ctx);
        return Ok(vec![("markdown", json!("")), ("count", json!(0)), ("result", Json::Null)]);
    }
    let result = prepared.call(ctx)?;
    let (markdown, count) = if prepared.method == "craie.issue_from_diff" {
        let export: IssueFromDiffReport = report(prepared, &result)?;
        let compact = prepared.params["draft"]["compact"] == json!(true);
        (if compact { export.to_markdown_compact() } else { export.to_markdown() }, export.drafts.len())
    } else {
        let draft: IssueDraft = report(prepared, &result)?;
        let compact = prepared.params.get("compact") == Some(&json!(true));
        (if compact { draft.to_markdown_compact() } else { draft.to_markdown() }, 1)
    };
    status(ctx, format!("{count} draft(s) · {}", root_label(prepared)));
    Ok(vec![("markdown", json!(markdown)), ("count", json!(count as i64)), ("result", result)])
}

/// Set the controls both filing nodes share. `dry_run` is always sent, and is
/// true unless the control says otherwise.
fn set_filing(prepared: &mut Prepared, inputs: &Inputs) -> Result<(), String> {
    prepared
        .set("title", text(inputs, "title")?)
        .set("body", text(inputs, "body")?)
        .set("labels", names(inputs, "labels")?)
        .set("repo", text(inputs, "repo")?)
        .set("dry_run", Some(flag(inputs, "dry_run")?.unwrap_or(true)));
    Ok(())
}

/// The nested options object, left out when empty.
fn non_empty(object: Map<String, Json>) -> Option<Json> {
    (!object.is_empty()).then_some(Json::Object(object))
}

fn prepare_issue_create(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.issue_create")?;
    let mut draft = Map::new();
    for name in ["symbols", "at", "paths"] {
        if let Some(list) = names(inputs, name)? {
            draft.insert(name.into(), json!(list));
        }
    }
    if let Some(trace) = text(inputs, "trace")? {
        draft.insert("trace".into(), json!(trace));
    }
    set_filing(&mut prepared, inputs)?;
    prepared.set("draft", non_empty(draft)).set("allow_duplicate", flag(inputs, "allow_duplicate")?);
    Ok(prepared)
}

fn prepare_pr_create(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.pr_create")?;
    let mut brief = Map::new();
    for name in ["base", "head"] {
        if let Some(rev) = text(inputs, name)? {
            brief.insert(name.into(), json!(rev));
        }
    }
    set_filing(&mut prepared, inputs)?;
    prepared.set("brief", non_empty(brief)).set("draft", flag(inputs, "draft")?);
    Ok(prepared)
}

/// A filing error in plain words, for the node's status display.
fn refusal(method: &str, message: &str) -> String {
    let message = message.strip_prefix(method).and_then(|rest| rest.strip_prefix(": ")).unwrap_or(message);
    let (kind, detail) = message.split_once(": ").unwrap_or(("", message));
    match kind {
        "GitHubWriteDisabled" => "Refused, nothing posted: filing is off for this repository. Add \
                                  allow_create = true under [github] in its .coderadar.toml, or turn Dry run on."
            .to_string(),
        "BranchNotPushed" => format!("Refused, nothing posted: the branch is not pushed. {detail}"),
        "AlreadyExists" => format!(
            "Refused, nothing posted: {}",
            detail.replace("pass allow_duplicate", "turn on Allow duplicate")
        ),
        "InvalidRequest" => format!("Refused, nothing posted: {detail}"),
        "GitHubUnavailable" => format!("GitHub CLI unavailable: {detail}"),
        // `gh` ran, so this cannot promise that nothing was posted.
        "GitHubError" => format!("GitHub reported an error: {detail}"),
        "Cancelled" => {
            let detail = detail.strip_suffix("; nothing was posted").unwrap_or(detail);
            format!("Cancelled, nothing posted: {detail}")
        }
        "GitHubTimeout" => {
            let detail = detail.strip_suffix("; nothing was posted").unwrap_or(detail);
            format!("Timed out, nothing posted: {detail}")
        }
        "FilingUnconfirmed" => {
            let detail = detail
                .strip_suffix("; it may have been posted, so check GitHub before trying again")
                .unwrap_or(detail);
            format!("Unconfirmed, check GitHub before trying again: {detail}")
        }
        _ => message.to_string(),
    }
}

/// Run `craie.issue_create` or `craie.pr_create`.
fn run_filing(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    let outputs = |url: String, created: bool, markdown: String, result: Json| {
        vec![
            ("url", json!(url)),
            ("created", json!(created)),
            ("markdown", json!(markdown)),
            ("result", result),
        ]
    };
    if prepared.root.is_none() {
        no_root(ctx);
        return Ok(outputs(String::new(), false, String::new(), Json::Null));
    }
    let result = match prepared.call(ctx) {
        Ok(result) => result,
        Err(message) => {
            status(ctx, refusal(prepared.method, &message));
            return Err(message);
        }
    };
    let filing: FilingReport = report(prepared, &result)?;
    let url = filing.url.unwrap_or_default();
    let mut line = match (filing.created, url.is_empty()) {
        (false, _) => "Dry run, nothing posted".to_string(),
        (true, false) => format!("Created {url}"),
        (true, true) => format!("Created in {}", filing.repo),
    };
    for warning in &filing.warnings {
        line.push_str(" · ");
        line.push_str(warning);
    }
    status(ctx, line);
    Ok(outputs(url, filing.created, filing.body, result))
}

fn prepare_branch_create(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.branch_create")?;
    prepared
        .set("name", text(inputs, "name")?)
        .set("start_point", text(inputs, "start_point")?)
        .set("switch", Some(flag(inputs, "switch")?.unwrap_or(true)))
        .set("dry_run", Some(flag(inputs, "dry_run")?.unwrap_or(true)));
    Ok(prepared)
}

fn prepare_commit(inputs: &Inputs) -> Result<Prepared, String> {
    let mut prepared = Prepared::new(inputs, "craie.commit")?;
    prepared
        .set("message", text(inputs, "message")?)
        .set("paths", names(inputs, "paths")?)
        .set("all", Some(flag(inputs, "all")?.unwrap_or(false)))
        .set("dry_run", Some(flag(inputs, "dry_run")?.unwrap_or(true)));
    Ok(prepared)
}

/// A Git write error in plain words, for the node's status display.
fn git_refusal(method: &str, message: &str) -> String {
    let message = message.strip_prefix(method).and_then(|rest| rest.strip_prefix(": ")).unwrap_or(message);
    let (kind, detail) = message.split_once(": ").unwrap_or(("", message));
    match kind {
        "InvalidRequest" | "BranchExists" | "SwitchRefused" | "GitWriteDisabled" => {
            format!("Refused, nothing changed: {detail}")
        }
        "MergeInProgress" | "RebaseInProgress" | "CherryPickInProgress" | "RevertInProgress"
            if method == "craie.branch_create" =>
        {
            format!("Refused, nothing changed: {detail}")
        }
        "NothingToCommit" => format!("Nothing to commit: {detail}"),
        "DetachedHead"
        | "MergeInProgress"
        | "RebaseInProgress"
        | "CherryPickInProgress"
        | "RevertInProgress"
        | "GitAuthorMissing" => format!("Not committed: {detail}"),
        "CommitRejected" => {
            let detail = detail.strip_prefix("the commit was not made: ").unwrap_or(detail);
            format!("Not committed: {detail}")
        }
        "Cancelled" => format!("Cancelled: {detail}"),
        "GitTimeout" => format!("Timed out: {detail}"),
        "GitUnavailable" => format!("Git unavailable: {detail}"),
        "GitError" => format!("Git failed: {detail}"),
        _ => message.to_string(),
    }
}

fn short_commit(commit: &str) -> String {
    commit.chars().take(7).collect()
}

fn run_branch_create(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    let empty = || {
        vec![
            ("branch", json!("")),
            ("commit", json!("")),
            ("switched", json!(false)),
            ("created", json!(false)),
            ("result", Json::Null),
        ]
    };
    if prepared.root.is_none() {
        no_root(ctx);
        return Ok(empty());
    }
    let result = match prepared.call(ctx) {
        Ok(result) => result,
        Err(message) => {
            status(ctx, git_refusal(prepared.method, &message));
            return Err(message);
        }
    };
    let branch = result["branch"].as_str().unwrap_or_default();
    let commit = result["commit"].as_str().unwrap_or_default();
    let short = short_commit(commit);
    let switching = result["switch"] == json!(true);
    let line = if result["dry_run"] == json!(true) {
        if switching {
            format!("Dry run: would create branch {branch} at {short} and switch to it")
        } else {
            format!("Dry run: would create branch {branch} at {short} without switching")
        }
    } else if result["switched"] == json!(true) {
        format!("Created branch {branch} at {short} and switched to it")
    } else {
        format!("Created branch {branch} at {short} without switching")
    };
    status(ctx, line);
    Ok(vec![
        ("branch", json!(branch)),
        ("commit", json!(commit)),
        ("switched", result["switched"].clone()),
        ("created", result["created"].clone()),
        ("result", result),
    ])
}

fn file_summary(files: &[String]) -> String {
    let shown: Vec<&str> = files.iter().take(3).map(String::as_str).collect();
    if files.len() > shown.len() {
        format!("{} and {} more", shown.join(", "), files.len() - shown.len())
    } else {
        shown.join(", ")
    }
}

fn run_commit(prepared: &Prepared, ctx: &mut Ctx) -> Result<Vec<(&'static str, Json)>, String> {
    let empty = || {
        vec![
            ("commit", json!("")),
            ("branch", json!("")),
            ("files", json!([])),
            ("committed", json!(false)),
            ("result", Json::Null),
        ]
    };
    if prepared.root.is_none() {
        no_root(ctx);
        return Ok(empty());
    }
    let result = match prepared.call(ctx) {
        Ok(result) => result,
        Err(message) => {
            status(ctx, git_refusal(prepared.method, &message));
            return Err(message);
        }
    };
    let branch = result["branch"].as_str().unwrap_or_default();
    let commit = result["commit"].as_str().unwrap_or_default();
    let files: Vec<String> = result["files"]
        .as_array()
        .map(|items| items.iter().filter_map(Json::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let line = if result["dry_run"] == json!(true) {
        format!("Dry run: would commit {} file(s) on {branch}: {}", files.len(), file_summary(&files))
    } else {
        format!(
            "Committed {} on {branch}: {} file(s) ({})",
            short_commit(commit),
            files.len(),
            file_summary(&files)
        )
    };
    status(ctx, line);
    Ok(vec![
        ("commit", json!(commit)),
        ("branch", json!(branch)),
        ("files", json!(files)),
        ("committed", result["committed"].clone()),
        ("result", result),
    ])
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
craie_kind!(
    PrBriefNode,
    "craie.pr_brief",
    "craie.pr_brief.json",
    resident = false,
    prepare_pr_brief,
    run_pr_brief
);
craie_kind!(
    PrCheckNode,
    "craie.pr_check",
    "craie.pr_check.json",
    resident = false,
    prepare_pr_check,
    run_pr_check
);
craie_kind!(
    IssueDraftNode,
    "craie.issue_draft",
    "craie.issue_draft.json",
    resident = false,
    prepare_issue_draft,
    run_issue_draft
);
craie_kind!(
    IssueCreateNode,
    "craie.issue_create",
    "craie.issue_create.json",
    resident = false,
    prepare_issue_create,
    run_filing
);
craie_kind!(
    PrCreateNode,
    "craie.pr_create",
    "craie.pr_create.json",
    resident = false,
    prepare_pr_create,
    run_filing
);
craie_kind!(
    BranchCreateNode,
    "craie.branch_create",
    "craie.branch_create.json",
    resident = false,
    prepare_branch_create,
    run_branch_create
);
craie_kind!(CommitNode, "craie.commit", "craie.commit.json", resident = false, prepare_commit, run_commit);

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
    PrBriefNode,
    PrCheckNode,
    IssueDraftNode,
    IssueCreateNode,
    PrCreateNode,
    BranchCreateNode,
    CommitNode,
);

/// The kind names, in manifest order.
pub const KINDS: [&str; 19] = [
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
    "craie.pr_brief",
    "craie.pr_check",
    "craie.issue_draft",
    "craie.issue_create",
    "craie.pr_create",
    "craie.branch_create",
    "craie.commit",
];

/// The service loop's detach handler: a `craie.project` compute that
/// reindexes runs detached, so the host stays responsive and the reindex
/// streams progress and honours `cancel`. The PR and issue kinds read two
/// whole revisions, which takes a while the first time, so they detach too; so
/// does filing, which waits for GitHub, and the Git writes, which run hooks
/// and can be cancelled.
pub fn detach(kind: &str, inputs: &Inputs, state: Option<&str>) -> Option<DetachedJob> {
    let long = match kind {
        "craie.project" => text(inputs, "reindex").ok().flatten().is_some_and(|r| r != "none"),
        "craie.pr_brief" | "craie.pr_check" | "craie.issue_draft" => true,
        "craie.issue_create" | "craie.pr_create" => true,
        "craie.branch_create" | "craie.commit" => true,
        _ => false,
    };
    if !long {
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
        "craie.pr_brief" => prepare_pr_brief(inputs),
        "craie.pr_check" => prepare_pr_check(inputs),
        "craie.issue_draft" => prepare_issue_draft(inputs),
        "craie.issue_create" => prepare_issue_create(inputs),
        "craie.pr_create" => prepare_pr_create(inputs),
        "craie.branch_create" => prepare_branch_create(inputs),
        "craie.commit" => prepare_commit(inputs),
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
                if matches!(control["kind"].as_str(), Some("separator" | "heading")) {
                    continue;
                }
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
        assert_eq!(options("craie.issue_draft", "source"), ISSUE_SOURCES);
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
        let p = prepare("craie.issue_draft", &inputs(json!({"at": "a.py:3, b.py:9:2", "depth": 3}))).unwrap();
        assert_eq!(p.method, "craie.issue_draft");
        assert_eq!(p.params.get("at"), Some(&json!(["a.py:3", "b.py:9:2"])));
        assert_eq!(p.params.get("depth"), Some(&json!(3)));
        let p = prepare(
            "craie.issue_draft",
            &inputs(json!({"source": "pr_check", "base": "main", "compact": true, "symbols": "ignored"})),
        )
        .unwrap();
        assert_eq!(p.method, "craie.issue_from_diff");
        assert_eq!(p.rpc_params(), json!({"base": "main", "draft": {"compact": true}}));
    }

    #[test]
    fn only_long_computes_detach() {
        assert!(detach("craie.project", &inputs(json!({"reindex": "full"})), None).is_some());
        assert!(detach("craie.project", &inputs(json!({"reindex": "none"})), None).is_none());
        assert!(detach("craie.project", &inputs(json!({})), None).is_none());
        assert!(detach("craie.search", &inputs(json!({"reindex": "full"})), None).is_none());
        for kind in [
            "craie.pr_brief",
            "craie.pr_check",
            "craie.issue_draft",
            "craie.issue_create",
            "craie.pr_create",
            "craie.branch_create",
            "craie.commit",
        ] {
            assert!(detach(kind, &inputs(json!({})), None).is_some(), "{kind}");
        }
    }

    #[test]
    fn filing_nodes_dry_run_unless_told_otherwise() {
        for kind in ["craie.issue_create", "craie.pr_create"] {
            assert_eq!(prepare(kind, &inputs(json!({}))).unwrap().params.get("dry_run"), Some(&json!(true)));
            let p = prepare(kind, &inputs(json!({"dry_run": false}))).unwrap();
            assert_eq!(p.params.get("dry_run"), Some(&json!(false)), "{kind}");
            let decl = WEAVE_NODES.declarations().into_iter().find(|d| d["kind"] == kind).unwrap();
            // Only a manual node waits to be triggered; nothing else may post.
            assert_eq!(decl["execution"], "threaded_manual", "{kind}");
            let controls = decl["controls"].as_array().unwrap();
            let dry_run = controls.iter().find(|c| c["name"] == "dry_run").expect("dry_run control");
            assert_eq!(dry_run["default"], true, "{kind}");
            assert!(controls.iter().all(|c| c["name"] != "allow_create"), "{kind}: opt-in is the project's");
        }
    }

    #[test]
    fn filing_nodes_build_their_calls() {
        let p = prepare(
            "craie.issue_create",
            &inputs(json!({"title": "T", "at": "a.py:3", "trace": "boom", "labels": "bug, ui",
                           "allow_duplicate": true})),
        )
        .unwrap();
        assert_eq!(
            p.rpc_params(),
            json!({"title": "T", "labels": ["bug", "ui"], "dry_run": true, "allow_duplicate": true,
                   "draft": {"at": ["a.py:3"], "trace": "boom"}})
        );
        let mut wired = inputs(json!({"body": "from the control", "base": "main", "draft": true}));
        wired.ports.push(("body".into(), Value::Text("from the wire".into())));
        let p = prepare("craie.pr_create", &wired).unwrap();
        assert_eq!(
            p.rpc_params(),
            json!({"body": "from the wire", "dry_run": true, "draft": true, "brief": {"base": "main"}})
        );
    }

    #[test]
    fn refusals_are_said_plainly() {
        let off = refusal("craie.pr_create", "craie.pr_create: GitHubWriteDisabled: filing is off");
        assert!(off.starts_with("Refused, nothing posted:") && off.contains("allow_create = true"), "{off}");
        let dup = refusal(
            "craie.issue_create",
            "AlreadyExists: an open issue already has this title: u (pass allow_duplicate to file another)",
        );
        assert!(dup.contains("turn on Allow duplicate") && !dup.contains("AlreadyExists"), "{dup}");
        let failed = refusal("craie.pr_create", "GitHubError: `gh pr create` failed: no");
        assert!(!failed.contains("nothing posted"), "{failed}");
        let cancelled =
            refusal("craie.issue_create", "Cancelled: `gh issue list` was cancelled; nothing was posted");
        assert!(
            cancelled.starts_with("Cancelled, nothing posted:") && !cancelled.contains("; nothing"),
            "{cancelled}"
        );
        let timed_out = refusal(
            "craie.issue_create",
            "GitHubTimeout: `gh issue list` did not finish within 1 s and was stopped; nothing was posted",
        );
        assert!(
            timed_out.starts_with("Timed out, nothing posted:") && timed_out.contains("1 s"),
            "{timed_out}"
        );
        let unconfirmed = refusal(
            "craie.pr_create",
            "FilingUnconfirmed: `gh pr create` was cancelled; it may have been posted, so check GitHub before trying again",
        );
        assert!(
            unconfirmed.starts_with("Unconfirmed, check GitHub before trying again:")
                && !unconfirmed.contains("nothing posted")
                && !unconfirmed.contains("; it may"),
            "{unconfirmed}"
        );
        assert_eq!(refusal("craie.pr_create", "odd"), "odd");
    }

    #[test]
    fn git_nodes_build_their_calls() {
        let p = prepare("craie.branch_create", &inputs(json!({"name": "feature"}))).unwrap();
        assert_eq!(p.rpc_params(), json!({"name": "feature", "switch": true, "dry_run": true}));
        let p = prepare(
            "craie.branch_create",
            &inputs(json!({"name": "feature", "start_point": "main", "switch": false, "dry_run": false})),
        )
        .unwrap();
        assert_eq!(
            p.rpc_params(),
            json!({"name": "feature", "start_point": "main", "switch": false, "dry_run": false})
        );
        let p = prepare(
            "craie.commit",
            &inputs(json!({"message": "Fix it", "paths": "a.py, pkg/b.py", "dry_run": false})),
        )
        .unwrap();
        assert_eq!(
            p.rpc_params(),
            json!({"message": "Fix it", "paths": ["a.py", "pkg/b.py"], "all": false, "dry_run": false})
        );
        let p = prepare("craie.commit", &inputs(json!({"message": "All of it", "all": true}))).unwrap();
        assert_eq!(p.rpc_params(), json!({"message": "All of it", "all": true, "dry_run": true}));
    }

    #[test]
    fn git_nodes_are_manual_and_their_refusals_are_plain() {
        for kind in ["craie.branch_create", "craie.commit"] {
            let decl = WEAVE_NODES.declarations().into_iter().find(|d| d["kind"] == kind).unwrap();
            assert_eq!(decl["execution"], "threaded_manual", "{kind}");
            let controls = decl["controls"].as_array().unwrap();
            let dry_run = controls.iter().find(|c| c["name"] == "dry_run").expect("dry_run control");
            assert_eq!(dry_run["default"], true, "{kind}");
            let inputs = decl["ports"]["inputs"].as_array().unwrap();
            assert!(inputs.iter().any(|p| p["name"] == "exec_in"), "{kind}: exec_in");
        }
        let exists = git_refusal(
            "craie.branch_create",
            "craie.branch_create: BranchExists: branch \"feature\" already exists",
        );
        assert!(
            exists.starts_with("Refused, nothing changed:") && exists.contains("already exists"),
            "{exists}"
        );
        let auth = git_refusal(
            "craie.commit",
            "craie.commit: GitAuthorMissing: no Git author is set; configure user.name and user.email",
        );
        assert!(auth.starts_with("Not committed:") && auth.contains("user.name"), "{auth}");
        let rejected = git_refusal(
            "craie.commit",
            "craie.commit: CommitRejected: the commit was not made: hook says no",
        );
        assert_eq!(rejected, "Not committed: hook says no");
        let nothing = git_refusal("craie.commit", "NothingToCommit: no changes");
        assert_eq!(nothing, "Nothing to commit: no changes");
        let disabled = git_refusal(
            "craie.commit",
            "craie.commit: GitWriteDisabled: commit is a Git write operation; set [git].allow_write = true to enable Git writes",
        );
        assert!(
            disabled.starts_with("Refused, nothing changed:")
                && disabled.contains("[git].allow_write = true"),
            "{disabled}"
        );
        assert_eq!(git_refusal("craie.commit", "odd"), "odd");
    }
}
