// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Craie's binary: `craie --weave-node` (service child) or
//! `craie serve --root <repo>` (standalone stdio RPC).

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use craie::registry;

const USAGE: &str = "\
craie — CodeRadar code intelligence: Weave node kinds and the craie.* RPC

USAGE:
    craie --weave-node [OPTIONS]
    craie serve --root <REPO> [OPTIONS]
    craie contract

MODES:
    --weave-node           Weave weave-node 2.0 service child: the Craie node
                           kinds and craie.* RPC frames on stdin/stdout
    serve --root <REPO>    craie.* JSON-RPC 2.0 over stdio (one JSON object per
                           line), with no Weave; calls without 'root' use REPO
    contract               Print the craie-rpc-1 contract (method list and
                           parameter schemas) as JSON

OPTIONS:
    --idle <SECS>          Drop a project unused for this long (default 600;
                           0 drops it as soon as it is idle)
    --watch                Refresh each loaded project's index when its files
                           change
    -h, --help             This text
    -V, --version          The version

ENVIRONMENT:
    CRAIE_EMBROIDER_URL    embroider base URL for semantic ranking, or 'off';
                           unset finds a running embroider via discovery
    WEAVE_PLUGINS_STATE_DIR  Overrides the shared discovery directory
";

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    WeaveNode,
    Serve(PathBuf),
    Contract,
}

#[derive(Debug, PartialEq, Eq)]
struct Options {
    mode: Mode,
    idle: Duration,
    watch: bool,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Option<Options>, String> {
    let mut args = args.into_iter().peekable();
    let mut mode: Option<Mode> = None;
    let mut serve = false;
    let mut root: Option<PathBuf> = None;
    let mut idle = registry::DEFAULT_IDLE;
    let mut watch = false;
    let set_mode = |mode: &mut Option<Mode>, next: Mode| -> Result<(), String> {
        if mode.is_some() {
            return Err("give one mode: --weave-node, serve or contract (see --help)".to_string());
        }
        *mode = Some(next);
        Ok(())
    };
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag.to_string(), Some(value.to_string())),
            _ => (arg, None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            match inline.clone() {
                Some(value) => Ok(value),
                None => args.next().ok_or_else(|| format!("{name} needs a value (see --help)")),
            }
        };
        match flag.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("craie {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--weave-node" => set_mode(&mut mode, Mode::WeaveNode)?,
            "serve" => {
                serve = true;
                set_mode(&mut mode, Mode::Serve(PathBuf::new()))?;
            }
            "contract" => set_mode(&mut mode, Mode::Contract)?,
            "--root" => {
                let raw = value("--root")?;
                if raw.trim().is_empty() {
                    return Err("serve requires --root <repo>".to_string());
                }
                root = Some(PathBuf::from(raw));
            }
            "--idle" | "--idle-exit" => {
                let raw = value(&flag)?;
                idle = Duration::from_secs(raw.parse().map_err(|err| format!("{flag} {raw}: {err}"))?);
            }
            "--watch" => watch = true,
            other => return Err(format!("unknown argument {other} (see --help)")),
        }
    }
    let mode = match mode {
        Some(Mode::Serve(_)) => Mode::Serve(root.take().ok_or("serve requires --root <repo>")?),
        Some(mode) => mode,
        None => return Err("usage: craie --weave-node | craie serve --root <repo> (see --help)".to_string()),
    };
    if root.is_some() && !serve {
        return Err("--root belongs to serve".to_string());
    }
    Ok(Some(Options { mode, idle, watch }))
}

fn main() -> ExitCode {
    let options = match parse(std::env::args().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => return plugin_common::usage_error("craie", &message),
    };
    let result = match options.mode {
        Mode::Contract => {
            print!("{}", craie::contract::render());
            Ok(())
        }
        Mode::Serve(root) => {
            let registry = registry::init(options.idle, options.watch);
            registry::start_sweeper(registry);
            craie::serve::run(registry, root)
        }
        Mode::WeaveNode => {
            let registry = registry::init(options.idle, options.watch);
            registry::start_sweeper(registry);
            let (result, shutdown_deadline) = plugin_common::service::run_with_shutdown_deadline(
                &craie::kinds::WEAVE_NODES,
                plugin_common::service::ServiceConfig {
                    contracts: "{\"craie-rpc\": \"1\"}",
                    rpc: Some(craie::rpc::service_rpc),
                    detach: Some(craie::kinds::detach),
                },
            );
            // `service::run_with_shutdown_deadline` cancels and joins RPC and
            // detached workers first; share the remaining deadline with
            // tracked reindex workers, watchers, lease release, and drops.
            let busy = registry.shutdown_until(shutdown_deadline);
            if !busy.is_empty() {
                eprintln!("craie: {} project(s) still in use at shutdown", busy.len());
            }
            result
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("craie: {message}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Result<Option<Options>, String> {
        parse(words.iter().map(|w| w.to_string()))
    }

    #[test]
    fn parses_both_modes_with_idle_and_watch() {
        let service = args(&["--weave-node"]).unwrap().unwrap();
        assert_eq!(service.mode, Mode::WeaveNode);
        assert_eq!(service.idle, registry::DEFAULT_IDLE);
        let serve = args(&["serve", "--root", "D:/repo", "--idle", "0", "--watch"]).unwrap().unwrap();
        assert_eq!(serve.mode, Mode::Serve(PathBuf::from("D:/repo")));
        assert_eq!(serve.idle, Duration::ZERO);
        assert!(serve.watch);
        let inline = args(&["serve", "--root=/tmp/r", "--idle=5"]).unwrap().unwrap();
        assert_eq!(inline.mode, Mode::Serve(PathBuf::from("/tmp/r")));
        assert_eq!(inline.idle, Duration::from_secs(5));
        assert_eq!(args(&["contract"]).unwrap().unwrap().mode, Mode::Contract);
    }

    #[test]
    fn rejects_bad_command_lines() {
        assert!(args(&[]).is_err());
        assert!(args(&["serve"]).is_err());
        assert!(args(&["serve", "--root"]).is_err());
        assert!(args(&["serve", "--root="]).is_err());
        assert!(args(&["--weave-node", "--root", "x"]).is_err());
        assert!(args(&["--weave-node", "serve", "--root", "x"]).is_err());
        assert!(args(&["--idle", "soon", "--weave-node"]).is_err());
        assert!(args(&["--listen", "127.0.0.1:0"]).is_err());
    }
}
