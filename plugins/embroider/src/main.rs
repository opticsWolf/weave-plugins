// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Embroider's binary: `embroider --weave-node` (service child) or
//! `embroider --listen <addr>` (standalone HTTP inference host).

use std::process::ExitCode;

use plugin_common::Mode;

fn main() -> ExitCode {
    match plugin_common::parse_listen("embroider", std::env::args().skip(1)) {
        Ok(Mode::WeaveNode) => plugin_common::not_implemented("embroider", "--weave-node"),
        Ok(Mode::Listen { addr }) => plugin_common::not_implemented("embroider", &format!("--listen {addr}")),
        Ok(_) => plugin_common::usage_error("embroider", "unsupported mode"),
        Err(message) => plugin_common::usage_error("embroider", &message),
    }
}
