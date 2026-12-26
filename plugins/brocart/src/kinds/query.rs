// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `brocart.okf_query`: the Knowledge Query node moved out of Silk.

use serde_json::{json, Map, Value as Json};
use weave_node::prelude::*;
use weave_node::{Inputs, Outputs};

use super::common;
use crate::graphs::{self, GraphOptions};

const DECLARATION: &str = include_str!("../../declarations/brocart.okf_query.json");
const MODES: [&str; 4] = ["hybrid", "vector", "keyword", "graph"];
const MAX_CONTEXT_CHARS: usize = 4000;
const MAX_BODY_CHARS: usize = 500;

#[derive(Default)]
pub struct OkfQueryNode {
    graph: Option<GraphOptions>,
    query: String,
    mode: String,
    top_k: i64,
    results: Json,
    context_text: String,
    count: i64,
}

fn ask_params(query: &str, mode: &str, top_k: usize) -> Map<String, Json> {
    let mut params = Map::new();
    params.insert("query".into(), json!(query));
    params.insert("limit".into(), json!(top_k));
    match mode {
        "vector" => {
            params.insert("target".into(), json!("chunks"));
            params.insert("retrieval".into(), json!("vector"));
            params.insert("rank".into(), json!("none"));
        }
        "keyword" => {
            params.insert("target".into(), json!("concepts"));
            params.insert("retrieval".into(), json!("keyword"));
            params.insert("rank".into(), json!("none"));
        }
        "graph" => {
            params.insert("target".into(), json!("chunks"));
        }
        _ => {}
    }
    params
}

fn start_id(value: &Json) -> Option<String> {
    ["concept_id", "id"]
        .iter()
        .find_map(|field| value.get(*field).and_then(Json::as_str))
        .map(str::to_string)
        .filter(|id| !id.is_empty())
}

/// A linked concept as a result row. `traverse` returns the whole stored
/// record, embedding vector included, so keep the readable fields and cut the
/// body to the length a chunk hit has.
fn linked_row(concept: &Json) -> Json {
    let mut row = Map::new();
    row.insert("id".into(), concept["id"].clone());
    row.insert("concept_id".into(), concept["id"].clone());
    for field in ["title", "type", "tags"] {
        row.insert(field.into(), concept[field].clone());
    }
    // An empty description would hide the body from `context_text`.
    if let Some(text) = concept["description"].as_str().filter(|text| !text.trim().is_empty()) {
        row.insert("description".into(), json!(text));
    }
    let body = concept["body"].as_str().unwrap_or_default();
    let body = match body.char_indices().nth(MAX_BODY_CHARS) {
        Some((end, _)) => format!("{}...", &body[..end]),
        None => body.to_string(),
    };
    row.insert("body".into(), json!(body));
    Json::Object(row)
}

/// The best hit, then the concepts it links to or is linked from, by id.
fn neighbourhood(hit: Json, id: &str, walked: Json) -> Vec<Json> {
    let mut linked: Vec<Json> = walked
        .as_array()
        .into_iter()
        .flatten()
        .filter(|concept| concept["id"].as_str() != Some(id))
        .map(linked_row)
        .collect();
    linked.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let mut hit = hit;
    if let Some(row) = hit.as_object_mut() {
        if let Some(title) = row.get("parent_title").cloned() {
            row.insert("title".into(), title);
        }
    }
    linked.insert(0, hit);
    linked
}

impl Compute for OkfQueryNode {
    fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
        let query = self.query.trim().to_string();
        let mode = self.mode.trim().to_ascii_lowercase();
        if !MODES.contains(&mode.as_str()) {
            return Err(format!("'mode' is one of {}, not '{}'", MODES.join(", "), self.mode));
        }
        let top_k = self.top_k.clamp(1, 100) as usize;
        let Some(options) = self.graph.clone() else {
            common::display_status(
                ctx,
                "No knowledge graph connected: wire a brocart.knowledge_graph handle into \
                 'knowledge_graph', or name a database in 'db_path'.",
            );
            self.results = json!([]);
            self.context_text.clear();
            self.count = 0;
            return Ok(());
        };
        let db = options.db_path.clone();
        let manager = graphs::manager();
        let asked = ask_params(&query, &mode, top_k);
        let hits = manager
            .call_op(options.clone(), "search", &asked, false)
            .map_err(|err| common::op_error("search", err))?;
        let mut results = match hits {
            Json::Array(rows) => rows,
            Json::Null => Vec::new(),
            other => vec![other],
        };
        if mode == "graph" {
            let best = results.into_iter().find_map(|hit| start_id(&hit).map(|id| (hit, id)));
            results = match best {
                Some((hit, start)) => {
                    let mut params = Map::new();
                    params.insert("start_id".into(), json!(start));
                    params.insert("relationship".into(), json!("LINKS_TO"));
                    params.insert("direction".into(), json!("BOTH"));
                    params.insert("depth".into(), json!(1));
                    let walked = manager
                        .call_op(options, "traverse", &params, false)
                        .map_err(|err| common::op_error("traverse", err))?;
                    neighbourhood(hit, &start, walked)
                }
                None => Vec::new(),
            };
            results.truncate(top_k);
        }
        let count = results.len();
        let context = common::context_text(&results, MAX_CONTEXT_CHARS);
        common::display_status(ctx, format!("{count} hit(s) · {mode} · {db}"));
        self.results = Json::Array(results);
        self.context_text = context;
        self.count = count as i64;
        Ok(())
    }
}

impl Node for OkfQueryNode {
    const KIND: &'static str = "brocart.okf_query";
    const STATE_API: u32 = 2;

    fn declaration() -> Json {
        common::declaration(DECLARATION)
    }

    fn read(inputs: &Inputs) -> Result<Self, String> {
        Ok(OkfQueryNode {
            graph: common::graph_options(inputs)?,
            query: common::text_control(inputs, "query", "")?,
            mode: common::text_control(inputs, "mode", "hybrid")?,
            top_k: common::int_control(inputs, "top_k", 8)?,
            results: json!([]),
            context_text: String::new(),
            count: 0,
        })
    }

    fn write(self, outputs: &mut Outputs) {
        outputs.set("results", self.results);
        outputs.set("context_text", self.context_text);
        outputs.set("count", self.count);
    }

    fn migrate(from_api: u32, state: &str) -> Result<String, String> {
        weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ask_params_matches_each_mode() {
        let hybrid = ask_params("q", "hybrid", 8);
        assert_eq!(hybrid.get("query"), Some(&json!("q")));
        assert_eq!(hybrid.get("limit"), Some(&json!(8)));
        assert!(!hybrid.contains_key("target"));
        assert!(!hybrid.contains_key("retrieval"));
        assert!(!hybrid.contains_key("rank"));

        let vector = ask_params("q", "vector", 5);
        assert_eq!(vector.get("target"), Some(&json!("chunks")));
        assert_eq!(vector.get("retrieval"), Some(&json!("vector")));
        assert_eq!(vector.get("rank"), Some(&json!("none")));

        let keyword = ask_params("q", "keyword", 5);
        assert_eq!(keyword.get("target"), Some(&json!("concepts")));
        assert_eq!(keyword.get("retrieval"), Some(&json!("keyword")));
        assert_eq!(keyword.get("rank"), Some(&json!("none")));

        let graph = ask_params("q", "graph", 5);
        assert_eq!(graph.get("target"), Some(&json!("chunks")));
        assert!(!graph.contains_key("retrieval"));
        assert!(!graph.contains_key("rank"));
    }
}
