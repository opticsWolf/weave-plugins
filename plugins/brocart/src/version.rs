// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Versions this plugin is pinned to.

/// The plugin package version (`brocart-plugin`).
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The `okfgraph` crate version the plugin links.
pub const OKFGRAPH_VERSION: &str = "0.21.5";

/// The `embroider` crate version this plugin expects.
pub const EMBROIDER_VERSION: &str = "0.17.2";

/// The `--version` line.
pub fn version_line() -> String {
    format!("brocart {CRATE_VERSION} (okfgraph {OKFGRAPH_VERSION})")
}
