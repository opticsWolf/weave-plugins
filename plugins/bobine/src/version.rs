// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Versions this plugin is pinned to.
//!
//! `bobine-plugin` links `bobine` 0.13, which links `embroider` 0.17.1; both
//! `bobine` and `embroider` pin `ort =2.0.0-rc.13` with `load-dynamic` (D11).
//! Keep these in step with the workspace pins in `Cargo.toml`.

/// The plugin package version (`bobine-plugin`).
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The `bobine` conversion crate version the plugin links.
pub const BOBINE_VERSION: &str = "0.13.0";

/// The `embroider` crate version the linked `bobine` builds against.
pub const EMBROIDER_VERSION: &str = "0.17.1";

/// The `ort` crate version pinned by both `bobine` and `embroider`.
///
/// `ort` 2.0.0-rc.13 exposes no version string through its public API (the
/// same fact `silk-onnx-serve`'s README records), so the host reports
/// `ort_version: null` and relies on ort's own API-version check when the
/// first session loads the library.
pub const ORT_CRATE_VERSION: &str = "2.0.0-rc.13";

/// The `--version` line. Silk's sidecar discovery greps the `(embroider X)`
/// token, so it stays compatible with a binary swap.
pub fn version_line() -> String {
    format!("bobine-plugin {CRATE_VERSION} (bobine {BOBINE_VERSION}, embroider {EMBROIDER_VERSION})")
}
