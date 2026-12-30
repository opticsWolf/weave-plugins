// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The `brocart.*` node kinds moved out of Silk (§10.8, D12).
//!
//! Each kind's declaration is the `declarations/brocart.<name>.json` file on
//! `weave-declaration-2`, embedded with `include_str!` and finalized by the
//! SDK (state signature). Silk's `okf_tools` kind stays in Silk; the agent
//! tools call this plugin over `brocart.*` RPC.

pub mod common;
pub mod ingest;
pub mod knowledge_graph;
pub mod query;
pub mod reembed;
pub mod search;
pub mod views;

use weave_node::Inputs;

use plugin_common::service::{DetachedContext, DetachedJob};

pub use ingest::OkfIngestNode;
pub use knowledge_graph::KnowledgeGraphNode;
pub use query::OkfQueryNode;
pub use reembed::ReembedNode;
pub use search::SearchNode;
pub use views::{ChunksNode, ConceptsNode};

weave_node::export!(
    KnowledgeGraphNode,
    OkfQueryNode,
    OkfIngestNode,
    SearchNode,
    ConceptsNode,
    ChunksNode,
    ReembedNode,
);

/// The detached handler for the service loop. `brocart.reembed` (and
/// `brocart.okf_ingest`) can run detached so a long re-embed keeps the host
/// responsive; every other kind stays synchronous.
pub fn detach(kind: &str, inputs: &Inputs, state: Option<&str>) -> Option<DetachedJob> {
    if !matches!(kind, "brocart.reembed" | "brocart.okf_ingest") {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value as Json;

    fn kinds() -> Vec<Json> {
        WEAVE_NODES.declarations()
    }

    #[test]
    fn every_kind_declares_weave_declaration_2_with_tokens_and_effects() {
        let decls = kinds();
        let names: Vec<&str> = decls.iter().filter_map(|d| d["kind"].as_str()).collect();
        assert_eq!(
            names,
            [
                "brocart.knowledge_graph",
                "brocart.okf_query",
                "brocart.okf_ingest",
                "brocart.search",
                "brocart.concepts",
                "brocart.chunks",
                "brocart.reembed",
            ]
        );
        for decl in &decls {
            let kind = decl["kind"].as_str().unwrap();
            assert_eq!(decl["format"], "weave-declaration-2", "{kind}");
            assert_eq!(decl["module"], "brocart-plugin", "{kind}");
            assert_eq!(decl["state"]["api"], 2, "{kind}");
            assert!(decl["state"]["signature"].as_str().unwrap_or_default().starts_with("sha256:"), "{kind}");
            let effects = decl["effects"].as_object().unwrap_or_else(|| panic!("{kind}: effects"));
            for key in ["reads", "writes", "destructive", "net", "gpu", "deterministic", "cost"] {
                assert!(effects.contains_key(key), "{kind}: effects.{key} missing");
            }
            let cost = effects["cost"].as_str().unwrap();
            assert!(matches!(cost, "cheap" | "moderate" | "expensive"), "{kind}: cost {cost}");
            for control in decl["controls"].as_array().into_iter().flatten() {
                if control["kind"] == "choice" {
                    let options = control["options"].as_array().expect("choice options");
                    assert!(!options.is_empty(), "{kind}: choice without options");
                    let mut seen = std::collections::BTreeSet::new();
                    for option in options {
                        let value = option["value"].as_str().expect("option value token");
                        assert!(
                            value.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                            "{kind}: option value {value:?} is not a token"
                        );
                        assert!(seen.insert(value.to_string()), "{kind}: duplicate option {value:?}");
                        assert!(option["label"].as_str().is_some(), "{kind}: option {value} has no label");
                    }
                }
            }
        }
    }

    #[test]
    fn search_rank_options_include_cross() {
        let search = kinds().into_iter().find(|d| d["kind"] == "brocart.search").expect("search declaration");
        let controls = search["controls"].as_array().expect("controls");
        let target_idx = controls.iter().position(|c| c["name"] == "target").expect("target control");
        let retrieval_idx =
            controls.iter().position(|c| c["name"] == "retrieval").expect("retrieval control");
        assert_eq!(retrieval_idx, target_idx + 2, "retrieval follows target and the separator");
        let retrieval = &controls[retrieval_idx];
        assert_eq!(retrieval["default"], "hybrid");
        let retrieval_options: Vec<&str> = retrieval["options"]
            .as_array()
            .expect("options")
            .iter()
            .filter_map(|o| o["value"].as_str())
            .collect();
        assert_eq!(retrieval_options, ["hybrid", "vector", "keyword"]);

        let rank = controls.iter().find(|c| c["name"] == "rank").expect("rank control");
        let options: Vec<&str> =
            rank["options"].as_array().expect("options").iter().filter_map(|o| o["value"].as_str()).collect();
        assert_eq!(options, ["auto", "cross", "none"]);
    }

    #[test]
    fn query_mode_labels_match_real_signals() {
        let query =
            kinds().into_iter().find(|d| d["kind"] == "brocart.okf_query").expect("okf_query declaration");
        let mode = query["controls"]
            .as_array()
            .expect("controls")
            .iter()
            .find(|c| c["name"] == "mode")
            .expect("mode control");
        assert_eq!(mode["default"], "hybrid");
        let options: Vec<(&str, &str)> = mode["options"]
            .as_array()
            .expect("options")
            .iter()
            .map(|o| (o["value"].as_str().unwrap(), o["label"].as_str().unwrap()))
            .collect();
        assert_eq!(
            options,
            [
                ("hybrid", "Hybrid (vector and keyword)"),
                ("vector", "Vector only"),
                ("keyword", "Keyword only"),
                ("graph", "Graph neighbourhood"),
            ]
        );
    }

    #[test]
    fn every_declaration_has_an_icon_and_tooltip_text() {
        const ICONS: [&str; 7] =
            ["database", "database-import", "file-text", "list", "list-search", "refresh-dot", "search"];
        let text = |value: &Json| value.as_str().is_some_and(|s| !s.trim().is_empty());
        for decl in kinds() {
            let kind = decl["kind"].as_str().unwrap();
            for key in ["summary", "description", "icon"] {
                assert!(text(&decl["meta"][key]), "{kind}: meta.{key} is empty");
            }
            let icon = decl["meta"]["icon"].as_str().unwrap();
            assert!(ICONS.contains(&icon), "{kind}: icon {icon:?} is not in the list");
            for side in ["inputs", "outputs"] {
                for port in decl["ports"][side].as_array().into_iter().flatten() {
                    assert!(text(&port["description"]), "{kind}: {side} port {port}");
                }
            }
            for control in decl["controls"].as_array().into_iter().flatten() {
                if matches!(control["kind"].as_str(), Some("separator" | "heading")) {
                    continue;
                }
                assert!(text(&control["description"]), "{kind}: control {control}");
                for option in control["options"].as_array().into_iter().flatten() {
                    assert!(text(&option["doc"]), "{kind}: option {option}");
                }
            }
        }
    }

    #[test]
    fn only_reembed_and_ingest_detach() {
        let inputs = Inputs::default();
        assert!(detach("brocart.reembed", &inputs, None).is_some());
        assert!(detach("brocart.okf_ingest", &inputs, None).is_some());
        assert!(detach("brocart.okf_query", &inputs, None).is_none());
    }
}
