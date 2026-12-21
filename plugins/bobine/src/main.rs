// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Bobine's binary: `bobine-plugin --weave-node` (service child) or
//! `bobine-plugin --listen <addr>` (standalone HTTP converter).
//!
//! The binary is named `bobine-plugin` so it does not collide with the
//! `bobine` conversion crate it links.

use std::process::ExitCode;

use plugin_common::Mode;

fn main() -> ExitCode {
    match plugin_common::parse_listen("bobine-plugin", std::env::args().skip(1)) {
        Ok(Mode::WeaveNode) => plugin_common::not_implemented("bobine-plugin", "--weave-node"),
        Ok(Mode::Listen { addr }) => {
            plugin_common::not_implemented("bobine-plugin", &format!("--listen {addr}"))
        }
        Ok(_) => plugin_common::usage_error("bobine-plugin", "unsupported mode"),
        Err(message) => plugin_common::usage_error("bobine-plugin", &message),
    }
}
