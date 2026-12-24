// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `brocart.search`: direct search over chunks, concepts or images.

use serde_json::{json, Map, Value as Json};
use weave_node::prelude::*;
use weave_node::{Inputs, Outputs};

use super::common;
use crate::graphs::{self, GraphOptions};

const DECLARATION: &str = include_str!("../../declarations/brocart.search.json");
const TARGETS: [&str; 3] = ["chunks", "concepts", "images"];
const RANKS: [&str; 3] = ["auto", "cross", "none"];

#[derive(Default)]
pub struct SearchNode {
    graph: Option<GraphOptions>,
    query: String,
    target: String,
    rank: String,
    limit: i64,
    hits: Json,
    count: i64,
}

impl Compute for SearchNode {
    fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
        let target = self.target.trim().to_ascii_lowercase();
        if !TARGETS.contains(&target.as_str()) {
            return Err(format!("'target' is one of {}, not '{}'", TARGETS.join(", "), self.target));
        }
        let rank = self.rank.trim().to_ascii_lowercase();
        if !RANKS.contains(&rank.as_str()) {
            return Err(format!("'rank' is one of {}, not '{}'", RANKS.join(", "), self.rank));
        }
        if target == "images" && rank == "cross" {
            return Err("images cannot be reranked: set 'rank' to 'auto' or 'none', or \
                        'target' to 'chunks' or 'concepts'"
                .to_string());
        }
        let Some(options) = self.graph.clone() else {
            common::display_status(ctx, "No knowledge graph connected: wire a handle or name db_path.");
            self.hits = json!([]);
            self.count = 0;
            return Ok(());
        };
        let limit = self.limit.clamp(1, 100);
        let mut params = Map::new();
        params.insert("query".into(), json!(self.query.trim()));
        params.insert("target".into(), json!(target));
        params.insert("limit".into(), json!(limit));
        if rank == "none" {
            params.insert("rank".into(), json!("none"));
        } else if rank == "cross" {
            // The op takes `rank` for concepts only; chunks ask with `rerank`.
            if target == "chunks" {
                params.insert("rerank".into(), json!(true));
            } else {
                params.insert("rank".into(), json!("cross"));
            }
        }
        let answer = graphs::manager()
            .call_op(options.clone(), "search", &params, false)
            .map_err(|err| common::op_error("search", err))?;
        let hits = match answer {
            Json::Array(rows) => rows,
            Json::Null => Vec::new(),
            other => vec![other],
        };
        let count = hits.len();
        common::display_status(ctx, format!("{count} hit(s) · {target} · {rank} · {}", options.db_path));
        self.hits = Json::Array(hits);
        self.count = count as i64;
        Ok(())
    }
}

impl Node for SearchNode {
    const KIND: &'static str = "brocart.search";
    const STATE_API: u32 = 2;

    fn declaration() -> Json {
        common::declaration(DECLARATION)
    }

    fn read(inputs: &Inputs) -> Result<Self, String> {
        Ok(SearchNode {
            graph: common::graph_options(inputs)?,
            query: common::text_control(inputs, "query", "")?,
            target: common::text_control(inputs, "target", "chunks")?,
            rank: common::text_control(inputs, "rank", "auto")?,
            limit: common::int_control(inputs, "limit", 8)?,
            hits: json!([]),
            count: 0,
        })
    }

    fn write(self, outputs: &mut Outputs) {
        outputs.set("hits", self.hits);
        outputs.set("count", self.count);
    }

    fn migrate(from_api: u32, state: &str) -> Result<String, String> {
        weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
    }
}
