// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `brocart.reembed`: re-embed one graph through embroider.

use serde_json::{json, Map, Value as Json};
use weave_node::prelude::*;
use weave_node::{Inputs, Outputs};

use super::common;
use crate::graphs::{self, GraphOptions};

const DECLARATION: &str = include_str!("../../declarations/brocart.reembed.json");
const IMAGE_POLICIES: [&str; 3] = ["strict", "reembed", "demote"];

#[derive(Default)]
pub struct ReembedNode {
    graph: Option<GraphOptions>,
    dry_run: bool,
    images: String,
    report: Json,
    concepts: i64,
    chunks: i64,
}

impl Compute for ReembedNode {
    fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
        let images = self.images.trim().to_ascii_lowercase();
        if !IMAGE_POLICIES.contains(&images.as_str()) {
            return Err(format!("'images' is one of {}, not '{}'", IMAGE_POLICIES.join(", "), self.images));
        }
        let Some(options) = self.graph.clone() else {
            common::display_status(
                ctx,
                "No knowledge graph connected: wire a brocart.knowledge_graph handle into \
                 'knowledge_graph', or name a database in 'db_path'.",
            );
            self.report = json!({});
            self.concepts = 0;
            self.chunks = 0;
            return Ok(());
        };
        let mut params = Map::new();
        params.insert("dry_run".into(), json!(self.dry_run));
        params.insert("images".into(), json!(images));
        let answer = graphs::manager()
            .call_op(options.clone(), "reembed", &params, false)
            .map_err(|err| common::op_error("reembed", err))?;
        let concepts = answer.get("concepts").and_then(Json::as_i64).unwrap_or(0);
        let chunks = answer.get("chunks").and_then(Json::as_i64).unwrap_or(0);
        let status = if self.dry_run {
            format!(
                "dry run: {concepts} concept(s), {chunks} chunk(s) would be re-embedded · {}",
                options.db_path
            )
        } else {
            format!("re-embedded {concepts} concept(s), {chunks} chunk(s) · {}", options.db_path)
        };
        common::display_status(ctx, status);
        self.report = answer;
        self.concepts = concepts;
        self.chunks = chunks;
        Ok(())
    }
}

impl Node for ReembedNode {
    const KIND: &'static str = "brocart.reembed";
    const STATE_API: u32 = 2;

    fn declaration() -> Json {
        common::declaration(DECLARATION)
    }

    fn read(inputs: &Inputs) -> Result<Self, String> {
        Ok(ReembedNode {
            graph: common::graph_options(inputs)?,
            dry_run: common::bool_control(inputs, "dry_run", false)?,
            images: common::text_control(inputs, "images", "strict")?,
            report: json!({}),
            concepts: 0,
            chunks: 0,
        })
    }

    fn write(self, outputs: &mut Outputs) {
        outputs.set("report", self.report);
        outputs.set("concepts", self.concepts);
        outputs.set("chunks", self.chunks);
    }

    fn migrate(from_api: u32, state: &str) -> Result<String, String> {
        weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
    }
}
