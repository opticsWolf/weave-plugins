// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `brocart.knowledge_graph`: opens or serves one OKFgraph knowledge graph.

use weave_node::prelude::*;
use weave_node::{Inputs, Json, Outputs};

use super::common;
use crate::graphs::{self, GraphOptions};

const DECLARATION: &str = include_str!("../../declarations/brocart.knowledge_graph.json");

#[derive(Default)]
pub struct KnowledgeGraphNode {
    roots: Json,
    db_path: String,
    bundle_root: String,
    embedding_dim: String,
    model_id: String,
    knowledge: Json,
    url: String,
}

impl Compute for KnowledgeGraphNode {
    fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
        let roots = common::roots_of(&self.roots);
        let (db_path, bundle_root) = common::resolve_paths(&roots, &self.db_path, &self.bundle_root)?;
        if db_path.as_os_str().is_empty() {
            let message = "Choose a database file for the graph, or wire roots to find (or create) one \
                           in <root>/.okfgraph.";
            common::display_status(ctx, message);
            self.knowledge = Json::Null;
            self.url.clear();
            return Ok(());
        }
        let dim = common::parse_dim(&self.embedding_dim)?;
        let model = common::model_or_default(&self.model_id);
        let options = GraphOptions::new(db_path.to_string_lossy())
            .bundle_root(Some(bundle_root.to_string_lossy().into_owned()))
            .model_id(model)
            .embedding_dim(dim)?;
        let top = crate::graphs::canonical_db_path(&options.db_path);
        if let Some(open) = graphs::manager().list().into_iter().find(|handle| handle.db_path == top) {
            if open.model_id != options.model_id
                || open.embedding_dim != options.embedding_dim
                || open.bundle_root.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    != options.bundle_root.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                return Err(format!(
                    "knowledge graph '{top}' is already open with model_id {:?}, embedding_dim {} and \
                     bundle_root {:?}; close it before opening with different options",
                    open.model_id, open.embedding_dim, open.bundle_root
                ));
            }
        }
        match graphs::manager().ensure(options, true) {
            Ok(handle) => {
                common::display_status(
                    ctx,
                    format!(
                        "Serving at {} (lane {}, {}, {} dims)",
                        handle.url, handle.lane, handle.model_id, handle.embedding_dim
                    ),
                );
                self.knowledge = handle.to_value();
                self.url = handle.url;
                Ok(())
            }
            Err(message) => {
                common::display_status(ctx, format!("serving this graph failed: {message}"));
                Err(message)
            }
        }
    }
}

impl Node for KnowledgeGraphNode {
    const KIND: &'static str = "brocart.knowledge_graph";
    const STATE_API: u32 = 2;

    fn declaration() -> Json {
        common::declaration(DECLARATION)
    }

    fn read(inputs: &Inputs) -> Result<Self, String> {
        Ok(KnowledgeGraphNode {
            roots: common::port_json(inputs, "roots"),
            db_path: common::text_control(inputs, "db_path", "")?,
            bundle_root: common::text_control(inputs, "bundle_root", "")?,
            embedding_dim: common::text_control(inputs, "embedding_dim", "512")?,
            model_id: common::text_control(inputs, "model_id", graphs::DEFAULT_MODEL_ID)?,
            knowledge: Json::Null,
            url: String::new(),
        })
    }

    fn write(self, outputs: &mut Outputs) {
        outputs.set("knowledge", self.knowledge);
        outputs.set("url", self.url);
    }

    fn migrate(from_api: u32, state: &str) -> Result<String, String> {
        weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
    }
}
