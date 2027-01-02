// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Gossamer's binary: `gossamer-plugin --weave-node` (service child),
//! `gossamer-plugin serve` (standalone stdio RPC) or `gossamer-plugin contract`.

use std::process::ExitCode;

const USAGE: &str = "\
gossamer-plugin — web search, page reading, downloads and research sources: Weave nodes and the gossamer.* RPC

USAGE:
    gossamer-plugin --weave-node
    gossamer-plugin serve
    gossamer-plugin contract
    gossamer-plugin --version

MODES:
    --weave-node           Weave weave-node 2.0 service child: the Gossamer node
                           kinds and gossamer.* RPC frames on stdin/stdout
    serve                  gossamer.* JSON-RPC 2.0 over stdio (one JSON object
                           per line), with no Weave
    contract               Print the gossamer-rpc-1 contract as JSON
    -h, --help             This text
    -V, --version          The version, with the gossamer library it links

ENVIRONMENT:
    GOSSAMER_PLUGIN_DATA   Overrides the plugin's own data folder (cache, key
                           and config files, download staging). The default is
                           the installed set's data/ folder.
";

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    WeaveNode,
    Serve,
    Contract,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Option<Mode>, String> {
    let args: Vec<String> = args.into_iter().collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] => Err("give one mode: --weave-node, serve or contract (see --help)".to_string()),
        ["-h" | "--help"] => {
            print!("{USAGE}");
            Ok(None)
        }
        ["-V" | "--version"] => {
            println!("gossamer-plugin {} ({})", gossamer_plugin::VERSION, gossamer::USER_AGENT);
            Ok(None)
        }
        ["--weave-node"] => Ok(Some(Mode::WeaveNode)),
        ["serve"] => Ok(Some(Mode::Serve)),
        ["contract"] => Ok(Some(Mode::Contract)),
        _ => Err(format!("unknown arguments: {} (see --help)", words.join(" "))),
    }
}

fn main() -> ExitCode {
    let mode = match parse(std::env::args().skip(1)) {
        Ok(Some(mode)) => mode,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => return plugin_common::usage_error("gossamer-plugin", &message),
    };
    let result = match mode {
        Mode::Contract => {
            print!("{}", gossamer_plugin::contract::render());
            Ok(())
        }
        Mode::Serve => match gossamer_plugin::state::init_global() {
            Ok(state) => gossamer_plugin::serve::run(state),
            Err(message) => Err(message),
        },
        Mode::WeaveNode => match gossamer_plugin::state::init_global() {
            Ok(_) => plugin_common::service::run(
                &gossamer_plugin::WEAVE_NODES,
                plugin_common::service::ServiceConfig {
                    contracts: "{\"gossamer-rpc\": \"1\"}",
                    rpc: Some(gossamer_plugin::rpc::service_rpc),
                    detach: None,
                },
            ),
            Err(message) => {
                let _ = plugin_common::service::refuse(
                    env!("CARGO_PKG_NAME"),
                    gossamer_plugin::VERSION,
                    &message,
                );
                eprintln!("gossamer-plugin: {message}");
                return ExitCode::from(3);
            }
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("gossamer-plugin: {message}");
            ExitCode::from(3)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(words: &[&str]) -> Result<Option<Mode>, String> {
        parse(words.iter().map(|word| word.to_string()))
    }

    #[test]
    fn parses_the_three_modes() {
        assert_eq!(parse_words(&["--weave-node"]).unwrap(), Some(Mode::WeaveNode));
        assert_eq!(parse_words(&["serve"]).unwrap(), Some(Mode::Serve));
        assert_eq!(parse_words(&["contract"]).unwrap(), Some(Mode::Contract));
        assert_eq!(parse_words(&["--help"]).unwrap(), None);
        assert_eq!(parse_words(&["--version"]).unwrap(), None);
    }

    #[test]
    fn rejects_unknown_or_missing_modes() {
        assert!(parse_words(&[]).is_err());
        assert!(parse_words(&["serve", "--root", "x"]).is_err());
        assert!(parse_words(&["--listen", "127.0.0.1:0"]).is_err());
        assert!(parse_words(&["--weave-node", "serve"]).is_err());
    }
}
