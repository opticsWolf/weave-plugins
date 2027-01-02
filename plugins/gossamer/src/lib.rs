// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only
#![recursion_limit = "512"]

//! Gossamer as a Weave plugin set: web and research nodes and the `gossamer.*`
//! RPC namespace.
//!
//! | mode | started by | speaks |
//! |---|---|---|
//! | `gossamer-plugin --weave-node` | Weave's plugin host (`mode = "service"`, `rpc = "gossamer"`) | weave-node 2.0: node kinds and `gossamer.*` RPC frames |
//! | `gossamer-plugin serve` | standalone Silk, scripts | the same methods as JSON-RPC 2.0 over stdio |
//! | `gossamer-plugin contract` | scripts, tests | `contract/gossamer-rpc-1.json` |

pub mod contract;
pub mod declarations;
pub mod downloads;
pub mod nodes;
pub mod papers;
pub mod rpc;
pub mod serve;
pub mod state;
pub mod util;

pub use nodes::{
    CheckLinksNode, DownloadFileNode, ExportBibTeXNode, FindPaperNode, PaperListNode, ReadWebPageNode,
    ResearchFinanceNode, ResearchLegalNode, ResearchPatentNode, ResearchScholarlyNode, ResearchWeatherNode,
    WebSearchNode,
};

/// The plugin package version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

weave_node::export!(
    WebSearchNode,
    ReadWebPageNode,
    DownloadFileNode,
    FindPaperNode,
    CheckLinksNode,
    PaperListNode,
    ExportBibTeXNode,
    ResearchScholarlyNode,
    ResearchLegalNode,
    ResearchPatentNode,
    ResearchFinanceNode,
    ResearchWeatherNode
);
