// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Craie: CodeRadar's code intelligence as a Weave plugin set (D5, D8, §10).
//!
//! One binary, two modes, one handler table (§10.2):
//!
//! | mode | started by | speaks |
//! |---|---|---|
//! | `craie --weave-node` | Weave's plugin host (`mode = "service"`, `rpc = "craie"`) | weave-node 2.0: the node kinds and `craie.*` RPC frames |
//! | `craie serve --root <repo>` | standalone Silk, scripts | the same `craie.*` methods as JSON-RPC 2.0 over stdio |
//!
//! - [`registry`]: one loaded `coderadar::api::Project` per root, refcounted
//!   handles, code-database leases and safe idle eviction;
//! - [`lease`]: optional `okf serve` code-database lease lifecycle;
//! - [`rpc`]: the `craie.*` method table both modes and the kinds share;
//! - [`kinds`]: the node kinds on `weave-declaration-2`;
//! - [`contract`]: `contract/craie-rpc-1.json`, generated from the table;
//! - [`workflow`]: the PR and issue reports, each with its project's own rules;
//! - [`git`]: creating branches and committing through the user's Git;
//! - [`embed`]: the optional embroider HTTP embedding lane;
//! - [`serve`]: the standalone stdio JSON-RPC server.

pub mod contract;
pub mod embed;
pub mod git;
pub mod kinds;
pub mod lease;
pub mod registry;
pub mod rpc;
pub mod serve;
pub mod workflow;
