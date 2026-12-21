// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `brocart.concepts` and `brocart.chunks`: the concept and chunk views.

use serde_json::{json, Map, Value as Json};
use weave_node::prelude::*;
use weave_node::{Inputs, Outputs};

use super::common;
use crate::graphs::{self, GraphOptions};

const CONCEPTS_DECL: &str = include_str!("../../declarations/brocart.concepts.json");
const CHUNKS_DECL: &str = include_str!("../../declarations/brocart.chunks.json");

#[derive(Default)]
pub struct ConceptsNode {
    graph: Option<GraphOptions>,
    concept_id: String,
    directory_id: String,
    concept: Json,
    concepts: Json,
    count: i64,
}

impl Compute for ConceptsNode {
    fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
        let Some(options) = self.graph.clone() else {
            common::display_status(ctx, "No knowledge graph connected: wire a handle or name db_path.");
            self.concept = Json::Null;
            self.concepts = json!([]);
            self.count = 0;
            return Ok(());
        };
        let manager = graphs::manager();
        if !self.concept_id.trim().is_empty() {
            let mut params = Map::new();
            params.insert("concept_id".into(), json!(self.concept_id.trim()));
            let concept = manager
                .call_op(options.clone(), "get_by_id", &params, false)
                .map_err(|err| common::op_error("get_by_id", err))?;
            let found = !concept.is_null();
            common::display_status(
                ctx,
                if found {
                    format!("concept {} · {}", self.concept_id.trim(), options.db_path)
                } else {
                    format!("no concept {} · {}", self.concept_id.trim(), options.db_path)
                },
            );
            self.count = i64::from(found);
            self.concept = concept;
            self.concepts = json!([]);
            return Ok(());
        }
        let mut params = Map::new();
        if !self.directory_id.trim().is_empty() {
            params.insert("directory_id".into(), json!(self.directory_id.trim()));
        }
        let listed = manager
            .call_op(options.clone(), "list_directory", &params, false)
            .map_err(|err| common::op_error("list_directory", err))?;
        let concepts = match listed {
            Json::Array(rows) => rows,
            Json::Null => Vec::new(),
            other => vec![other],
        };
        let count = concepts.len();
        let where_ = if self.directory_id.trim().is_empty() { "root" } else { self.directory_id.trim() };
        common::display_status(ctx, format!("{count} concept(s) under {where_} · {}", options.db_path));
        self.concept = Json::Null;
        self.concepts = Json::Array(concepts);
        self.count = count as i64;
        Ok(())
    }
}

impl Node for ConceptsNode {
    const KIND: &'static str = "brocart.concepts";
    const STATE_API: u32 = 2;

    fn declaration() -> Json {
        common::declaration(CONCEPTS_DECL)
    }

    fn read(inputs: &Inputs) -> Result<Self, String> {
        Ok(ConceptsNode {
            graph: common::graph_options(inputs)?,
            concept_id: common::text_control(inputs, "concept_id", "")?,
            directory_id: common::text_control(inputs, "directory_id", "")?,
            concept: Json::Null,
            concepts: json!([]),
            count: 0,
        })
    }

    fn write(self, outputs: &mut Outputs) {
        outputs.set("concept", self.concept);
        outputs.set("concepts", self.concepts);
        outputs.set("count", self.count);
    }

    fn migrate(from_api: u32, state: &str) -> Result<String, String> {
        weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
    }
}

#[derive(Default)]
pub struct ChunksNode {
    graph: Option<GraphOptions>,
    concept_id: String,
    chunks: Json,
    count: i64,
}

impl Compute for ChunksNode {
    fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
        let concept_id = self.concept_id.trim().to_string();
        if concept_id.is_empty() {
            return Err("brocart.chunks: input 'concept_id' is empty".to_string());
        }
        let Some(options) = self.graph.clone() else {
            common::display_status(ctx, "No knowledge graph connected: wire a handle or name db_path.");
            self.chunks = json!([]);
            self.count = 0;
            return Ok(());
        };
        let mut params = Map::new();
        params.insert("concept_id".into(), json!(concept_id));
        params.insert("include".into(), json!("chunks"));
        let answer = graphs::manager()
            .call_op(options.clone(), "read", &params, false)
            .map_err(|err| common::op_error("read", err))?;
        let chunks = match answer {
            Json::Array(rows) => rows,
            Json::Null => Vec::new(),
            other => vec![other],
        };
        let count = chunks.len();
        common::display_status(
            ctx,
            format!("{count} chunk(s) · {} · {}", self.concept_id.trim(), options.db_path),
        );
        self.chunks = Json::Array(chunks);
        self.count = count as i64;
        Ok(())
    }
}

impl Node for ChunksNode {
    const KIND: &'static str = "brocart.chunks";
    const STATE_API: u32 = 2;

    fn declaration() -> Json {
        common::declaration(CHUNKS_DECL)
    }

    fn read(inputs: &Inputs) -> Result<Self, String> {
        Ok(ChunksNode {
            graph: common::graph_options(inputs)?,
            concept_id: common::text_control(inputs, "concept_id", "")?,
            chunks: json!([]),
            count: 0,
        })
    }

    fn write(self, outputs: &mut Outputs) {
        outputs.set("chunks", self.chunks);
        outputs.set("count", self.count);
    }

    fn migrate(from_api: u32, state: &str) -> Result<String, String> {
        weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
    }
}
