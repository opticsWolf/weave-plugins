// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared command-line scaffolding for the plugin binaries in this workspace.
//!
//! Every plugin runs either as a weave-node 2.0 service child started by
//! Weave's plugin host (`--weave-node`, passed as the component's `args` in
//! its `weave-plugin.toml`) or as a standalone server:
//!
//! | binary | service mode | standalone mode |
//! |---|---|---|
//! | `craie` | `--weave-node` | `serve --root <repo>` (RPC over stdio) |
//! | `embroider` | `--weave-node` | `--listen <addr>` (HTTP) |
//! | `bobine-plugin` | `--weave-node` | `--listen <addr>` (HTTP) |
//! | `brocart` | `--weave-node` | `--listen <addr>` (HTTP) |
//!
//! The handlers live in the plugin crates. These types and helpers keep the
//! accepted argument shapes, loopback/admin HTTP guards, discovery files and
//! the weave-node service loop in one place so the binaries cannot drift.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

pub mod admin;
pub mod discovery;
pub mod http;
pub mod ort;
pub mod service;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

/// The plugin set install root: `$WEAVE_USER_PLUGIN_DIR` when set and
/// non-empty (the layout `WRITING_A_PLUGIN.md` documents), otherwise
/// `<home>/.weave/plugins`.
pub fn user_plugin_root() -> Option<PathBuf> {
    user_plugin_root_from(
        std::env::var_os("WEAVE_USER_PLUGIN_DIR"),
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")),
    )
}

fn user_plugin_root_from(
    plugin_dir: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if let Some(raw) = plugin_dir.filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(raw));
    }
    let home = home.filter(|value| !value.is_empty())?;
    Some(PathBuf::from(home).join(".weave").join("plugins"))
}

/// The install directory for a plugin id (`publisher/id`) under
/// [`user_plugin_root`].
pub fn user_plugin_dir(plugin_id: &str) -> Option<PathBuf> {
    let mut root = user_plugin_root()?;
    for segment in plugin_id.split('/').filter(|segment| !segment.is_empty()) {
        root.push(segment);
    }
    Some(root)
}

/// How a plugin binary was asked to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Service child of Weave's plugin host (`--weave-node`), speaking
    /// weave-node 2.0 over stdio.
    WeaveNode,
    /// Craie's standalone stdio RPC server (`serve --root <repo>`).
    Serve { root: PathBuf },
    /// Embroider's or bobine's standalone HTTP server (`--listen <addr>`).
    Listen { addr: SocketAddr },
}

/// Parse arguments for `craie`: `--weave-node` or `serve --root <repo>`.
pub fn parse_craie<I, S>(args: I) -> Result<Mode, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["--weave-node"] => Ok(Mode::WeaveNode),
        ["serve", "--root", root] if !root.is_empty() => Ok(Mode::Serve { root: PathBuf::from(root) }),
        ["serve"] => Err(serve_usage()),
        ["serve", flag] if flag.starts_with("--root=") => {
            let Some(root) = flag.strip_prefix("--root=") else {
                return Err(serve_usage());
            };
            if root.is_empty() {
                return Err(serve_usage());
            }
            Ok(Mode::Serve { root: PathBuf::from(root) })
        }
        _ => Err(usage("craie")),
    }
}

/// Parse arguments for an embroider- or bobine-style binary:
/// `--weave-node` or `--listen <addr>`.
pub fn parse_listen<I, S>(binary: &str, args: I) -> Result<Mode, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let args: Vec<String> = args.into_iter().map(Into::into).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["--weave-node"] => Ok(Mode::WeaveNode),
        ["--listen", addr] => parse_addr(addr),
        [flag] => match flag.strip_prefix("--listen=") {
            Some(addr) => parse_addr(addr),
            None => Err(usage(binary)),
        },
        _ => Err(usage(binary)),
    }
}

fn parse_addr(addr: &str) -> Result<Mode, String> {
    addr.parse::<SocketAddr>()
        .map(|addr| Mode::Listen { addr })
        .map_err(|e| format!("invalid --listen address {addr:?}: {e}"))
}

fn serve_usage() -> String {
    "serve requires --root <repo>".to_string()
}

fn usage(binary: &str) -> String {
    match binary {
        "craie" => format!("usage: {binary} --weave-node | {binary} serve --root <repo>"),
        _ => format!("usage: {binary} --weave-node | {binary} --listen <addr>"),
    }
}

/// Report a mode that is accepted but whose implementation has not landed
/// yet. Exit status 1 tells the host the mode failed to run.
pub fn not_implemented(binary: &str, detail: &str) -> ExitCode {
    eprintln!("{binary}: {detail}: not implemented yet");
    ExitCode::from(1)
}

/// Report a command-line error. Exit status 2, like `clap`'s usage errors.
pub fn usage_error(binary: &str, message: &str) -> ExitCode {
    eprintln!("{binary}: {message}");
    ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn craie_parses_service_and_serve_modes() {
        assert_eq!(parse_craie(["--weave-node"]), Ok(Mode::WeaveNode));
        assert_eq!(
            parse_craie(["serve", "--root", "D:/repo"]),
            Ok(Mode::Serve { root: PathBuf::from("D:/repo") })
        );
        assert_eq!(
            parse_craie(["serve", "--root=/tmp/repo"]),
            Ok(Mode::Serve { root: PathBuf::from("/tmp/repo") })
        );
    }

    #[test]
    fn craie_rejects_missing_root_and_unknown_modes() {
        assert!(parse_craie(["serve"]).is_err());
        assert!(parse_craie(["serve", "--root"]).is_err());
        assert!(parse_craie(["serve", "--root="]).is_err());
        assert!(parse_craie(["--listen", "127.0.0.1:0"]).is_err());
        assert!(parse_craie(Vec::<&str>::new()).is_err());
    }

    #[test]
    fn listen_binaries_parse_service_and_listen_modes() {
        let addr: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        assert_eq!(parse_listen("embroider", ["--weave-node"]), Ok(Mode::WeaveNode));
        assert_eq!(parse_listen("embroider", ["--listen", "127.0.0.1:8080"]), Ok(Mode::Listen { addr }));
        assert_eq!(parse_listen("bobine-plugin", ["--listen=127.0.0.1:8080"]), Ok(Mode::Listen { addr }));
    }

    #[test]
    fn listen_binaries_reject_bad_addresses_and_unknown_modes() {
        assert!(parse_listen("embroider", ["--listen"]).is_err());
        assert!(parse_listen("embroider", ["--listen", "not-an-addr"]).is_err());
        assert!(parse_listen("embroider", ["--listen="]).is_err());
        assert!(parse_listen("bobine-plugin", ["serve", "--root", "/tmp"]).is_err());
        assert!(parse_listen("bobine-plugin", Vec::<&str>::new()).is_err());
    }

    #[test]
    fn plugin_root_honors_the_user_plugin_dir_override() {
        let env = Some(std::ffi::OsString::from("D:/custom/plugins"));
        assert_eq!(
            user_plugin_root_from(env, Some(std::ffi::OsString::from("D:/home"))),
            Some(PathBuf::from("D:/custom/plugins"))
        );
        assert_eq!(
            user_plugin_root_from(
                Some(std::ffi::OsString::from("")),
                Some(std::ffi::OsString::from("D:/home"))
            ),
            Some(PathBuf::from("D:/home").join(".weave").join("plugins"))
        );
        assert_eq!(user_plugin_root_from(None, None), None);
        let root = user_plugin_root_from(
            Some(std::ffi::OsString::from("D:/custom/plugins")),
            Some(std::ffi::OsString::from("D:/home")),
        )
        .expect("root");
        assert_eq!(
            root.join("opticswolf").join("embroider").join("bin"),
            PathBuf::from("D:/custom/plugins/opticswolf/embroider/bin")
        );
    }
}
