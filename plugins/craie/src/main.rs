// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Craie's binary: `craie --weave-node` (service child) or
//! `craie serve --root <repo>` (standalone stdio RPC).

use std::process::ExitCode;

use plugin_common::Mode;

fn main() -> ExitCode {
    match plugin_common::parse_craie(std::env::args().skip(1)) {
        Ok(Mode::WeaveNode) => plugin_common::not_implemented("craie", "--weave-node"),
        Ok(Mode::Serve { root }) => {
            plugin_common::not_implemented("craie", &format!("serve --root {}", root.display()))
        }
        Ok(_) => plugin_common::usage_error("craie", "unsupported mode"),
        Err(message) => plugin_common::usage_error("craie", &message),
    }
}
