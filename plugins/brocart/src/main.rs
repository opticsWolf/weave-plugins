// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `brocart`: the Brocart knowledge-graph plugin as a standalone HTTP host
//! (`--listen <addr>`) and as a Weave weave-node 2.0 service child
//! (`--weave-node`).
//!
//! ```text
//! brocart --listen 127.0.0.1:0 --idle-exit 600
//! # stdout, one line: {"url":"http://127.0.0.1:52341","pid":12345}
//! ```
//!
//! One Brocart process owns at most one `okf serve`-equivalent server per open
//! graph (OKFgraph locks, leases and `--idle-exit`). Embeddings, rerank and
//! image embeddings come from the shared `opticswolf/embroider` host over
//! HTTP; this binary links no ONNX Runtime.

mod embedding;
mod graphs;
mod http;
mod kinds;
mod routes;
mod rpc;
mod version;

use std::io::Write;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use plugin_common::discovery::{self, RecordGuard, ServiceRecord};
use serde_json::json;

/// Discovery record name: `<state_dir>/brocart.json`.
const SERVICE_NAME: &str = "brocart";

/// Usage text, printed by `--help`.
const USAGE: &str = "\
brocart — Brocart knowledge-graph plugin: standalone HTTP host + weave-node service

USAGE:
    brocart --listen <ADDR> [OPTIONS]
    brocart --weave-node [OPTIONS]

OPTIONS:
    --listen <ADDR>        Standalone HTTP bind address (default 127.0.0.1:0;
                           port 0 picks a free port and the bound URL is printed
                           on stdout as one JSON line)
    --host <HOST>          Overrides the host part of --listen
    --port <PORT>          Overrides the port part of --listen
    --reuse                Reuse a healthy running Brocart even when an explicit
                           port was given (port 0 reuses by default, so a second
                           start finds the first and exits)
    --weave-node           Run as a Weave weave-node 2.0 service child: binds
                           its own loopback HTTP port and speaks the framed
                           protocol on stdin/stdout (nothing else on stdout)
    --idle-exit <SECS>     Stop an unused per-graph server after this long
                           (default 600; 0 keeps it until the process stops)
    --idle <SECS>          Alias for --idle-exit
    -h, --help             This text
    -V, --version          The version, with okfgraph it was built against

ROUTES:
    GET  /health                  engine, versions, open graphs, exposure
    GET  /graphs                  graphs this process currently serves
    POST /graphs/ensure           open or create one graph {db_path, ...}
    POST /rpc                     brocart.* JSON-RPC {method, params}
    POST /admin/shutdown          graceful stop (loopback only)
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Listen(SocketAddr),
    WeaveNode,
}

/// One parsed command line.
struct Options {
    mode: Mode,
    idle_exit: Duration,
    reuse: bool,
    token_stdin: bool,
}

impl Options {
    fn parse(args: impl Iterator<Item = String>) -> Result<Option<Options>, String> {
        let mut args = args.peekable();
        let mut listen: Option<SocketAddr> = None;
        let mut host: Option<String> = None;
        let mut port: Option<u16> = None;
        let mut weave_node = false;
        let mut reuse = false;
        let mut token_stdin = false;
        let mut idle_secs = 600u64;

        while let Some(arg) = args.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag.to_string(), Some(value.to_string())),
                _ => (arg, None),
            };
            match flag.as_str() {
                "-h" | "--help" => {
                    print!("{USAGE}");
                    return Ok(None);
                }
                "-V" | "--version" => {
                    println!("{}", version::version_line());
                    return Ok(None);
                }
                "--weave-node" => {
                    if inline.is_some() {
                        return Err("--weave-node takes no value (see --help)".to_string());
                    }
                    weave_node = true;
                }
                "--reuse" => {
                    if inline.is_some() {
                        return Err("--reuse takes no value (see --help)".to_string());
                    }
                    reuse = true;
                }
                "--token-stdin" => {
                    if inline.is_some() {
                        return Err("--token-stdin takes no value (see --help)".to_string());
                    }
                    token_stdin = true;
                }
                "--listen" => {
                    let raw = value(&mut args, "--listen", inline)?;
                    listen = Some(raw.parse().map_err(|err| format!("--listen {raw}: {err}"))?);
                }
                "--host" => host = Some(value(&mut args, "--host", inline)?),
                "--port" => {
                    let raw = value(&mut args, "--port", inline)?;
                    port = Some(raw.parse().map_err(|err| format!("--port {raw}: {err}"))?);
                }
                "--idle-exit" | "--idle" => {
                    let raw = value(&mut args, &flag, inline)?;
                    idle_secs = raw.parse().map_err(|err| format!("{flag} {raw}: {err}"))?;
                }
                other => return Err(format!("unknown option {other} (see --help)")),
            }
        }

        if weave_node {
            if listen.is_some() || host.is_some() || port.is_some() || reuse || token_stdin {
                return Err("--weave-node binds its own loopback HTTP port; --listen/--host/--port/--reuse/\
                     --token-stdin are standalone-only"
                    .to_string());
            }
            return Ok(Some(Options {
                mode: Mode::WeaveNode,
                idle_exit: Duration::from_secs(idle_secs),
                reuse,
                token_stdin,
            }));
        }

        let mut listen = listen.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
        if let Some(host) = host {
            let ip = host.parse().map_err(|err| format!("--host {host}: {err}"))?;
            listen.set_ip(ip);
        }
        if let Some(port) = port {
            listen.set_port(port);
        }
        Ok(Some(Options {
            mode: Mode::Listen(listen),
            idle_exit: Duration::from_secs(idle_secs),
            reuse,
            token_stdin,
        }))
    }
}

fn value(
    args: &mut impl Iterator<Item = String>,
    flag: &str,
    inline: Option<String>,
) -> Result<String, String> {
    match inline {
        Some(value) => Ok(value),
        None => args.next().ok_or_else(|| format!("{flag} needs a value (see --help)")),
    }
}

fn main() -> ExitCode {
    let options = match Options::parse(std::env::args().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("brocart: {message}");
            return ExitCode::from(2);
        }
    };
    graphs::init(options.idle_exit);
    let result = match options.mode {
        Mode::Listen(addr) => {
            if let Err(message) = validate_bind(addr, options.token_stdin) {
                eprintln!("brocart: {message}");
                return ExitCode::from(2);
            }
            let token = match startup_token(&options) {
                Ok(token) => token,
                Err(message) => {
                    eprintln!("brocart: {message}");
                    return ExitCode::from(2);
                }
            };
            serve_standalone(options, addr, token)
        }
        Mode::WeaveNode => serve_weave_node(options),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("brocart: {message}");
            ExitCode::from(3)
        }
    }
}

/// Refuse a standalone bind outside loopback unless `--token-stdin` supplies
/// a non-empty bearer token.
fn validate_bind(addr: SocketAddr, token_stdin: bool) -> Result<(), String> {
    if !addr.ip().is_loopback() && !token_stdin {
        return Err(format!("--listen {addr} binds a non-loopback address and requires --token-stdin"));
    }
    Ok(())
}

/// `--token-stdin`: one trimmed non-empty token line from stdin.
fn startup_token(options: &Options) -> Result<Option<Arc<str>>, String> {
    if options.token_stdin {
        return plugin_common::admin::read_token_stdin().map(|token| Some(Arc::<str>::from(token)));
    }
    Ok(None)
}

/// Publish `<state_dir>/brocart.json` after the listener is bound.
fn publish_discovery(address: &SocketAddr) -> Result<RecordGuard, String> {
    let guard = RecordGuard::new(SERVICE_NAME, std::process::id());
    let mut entry =
        ServiceRecord::new(format!("http://{address}"), std::process::id(), version::CRATE_VERSION);
    entry.engine_version = Some(version::OKFGRAPH_VERSION.to_string());
    guard.publish(&entry).map_err(|err| format!("cannot publish discovery record: {err}"))?;
    Ok(guard)
}

/// Whether a discovery record names an instance of this exact plugin build.
fn reusable(record: &ServiceRecord) -> bool {
    record.version == version::CRATE_VERSION
        && record.engine_version.as_deref() == Some(version::OKFGRAPH_VERSION)
}

fn serve_standalone(options: Options, addr: SocketAddr, token: Option<Arc<str>>) -> Result<(), String> {
    // A second start finds the first and exits (port 0, or --reuse), but only
    // when it is the same Brocart/OKFgraph build.
    if options.reuse || addr.port() == 0 {
        if let Some(record) = discovery::find_running(SERVICE_NAME).filter(reusable) {
            println!("{}", json!({"url": record.url, "pid": record.pid}));
            let _ = std::io::stdout().flush();
            return Ok(());
        }
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("cannot start the async runtime: {err}"))?;
    let result = runtime.block_on(async move {
        let listener =
            tokio::net::TcpListener::bind(addr).await.map_err(|err| format!("cannot bind {addr}: {err}"))?;
        let address = listener.local_addr().map_err(|err| format!("cannot read the bound address: {err}"))?;
        let (shutdown, stop) = tokio::sync::watch::channel(false);
        let app = Arc::new(routes::App { bound: address, token, shutdown, service_mode: false });
        let discovery = publish_discovery(&address)?;
        println!("{}", json!({"url": format!("http://{address}"), "pid": std::process::id()}));
        let _ = std::io::stdout().flush();
        eprintln!("brocart: listening http://{address}");
        if let Some(warning) = routes::exposure_warning(&address) {
            eprintln!("brocart: WARNING: {warning}");
        }
        let router = routes::router(app);
        let router = if address.ip().is_loopback() {
            router.layer(axum::middleware::from_fn(routes::loopback_host_only))
        } else {
            router
        };
        axum::serve(listener, router)
            .with_graceful_shutdown(stop_signal(stop))
            .await
            .map_err(|err| format!("server failed: {err}"))?;
        discovery.remove();
        eprintln!("brocart: stopped");
        Ok(())
    });
    graphs::manager().shutdown_all();
    result
}

fn serve_weave_node(options: Options) -> Result<(), String> {
    let (shutdown, stop) = tokio::sync::watch::channel(false);
    let (addr_tx, addr_rx) = std::sync::mpsc::channel::<Result<SocketAddr, String>>();
    let shutdown_for_http = shutdown.clone();
    let handle = std::thread::Builder::new()
        .name("brocart-http".to_string())
        .spawn(move || -> Result<(), String> {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|err| format!("cannot start the HTTP runtime: {err}"))?;
            runtime.block_on(async move {
                let listener = match tokio::net::TcpListener::bind("127.0.0.1:0").await {
                    Ok(listener) => listener,
                    Err(err) => {
                        let message = format!("cannot bind loopback HTTP port: {err}");
                        let _ = addr_tx.send(Err(message.clone()));
                        return Err(message);
                    }
                };
                let address = match listener.local_addr() {
                    Ok(address) => address,
                    Err(err) => {
                        let message = format!("cannot read the bound HTTP address: {err}");
                        let _ = addr_tx.send(Err(message.clone()));
                        return Err(message);
                    }
                };
                if addr_tx.send(Ok(address)).is_err() {
                    return Ok(());
                }
                let app = Arc::new(routes::App {
                    bound: address,
                    token: None,
                    shutdown: shutdown_for_http,
                    service_mode: true,
                });
                let router = routes::router(app).layer(axum::middleware::from_fn(routes::loopback_host_only));
                axum::serve(listener, router)
                    .with_graceful_shutdown(watch_stop(stop))
                    .await
                    .map_err(|err| format!("HTTP server failed: {err}"))?;
                Ok(())
            })
        })
        .map_err(|err| format!("cannot start the HTTP thread: {err}"))?;

    let address = match addr_rx.recv() {
        Ok(Ok(address)) => address,
        Ok(Err(message)) => {
            let _ = handle.join();
            return Err(message);
        }
        Err(_) => {
            let _ = handle.join();
            return Err("the HTTP server stopped before binding".to_string());
        }
    };
    let discovery = match publish_discovery(&address) {
        Ok(discovery) => discovery,
        Err(message) => {
            let _ = shutdown.send(true);
            let _ = handle.join();
            return Err(message);
        }
    };
    eprintln!(
        "brocart: weave-node service HTTP on http://{address} (idle-exit {}s)",
        options.idle_exit.as_secs()
    );

    let service_result = plugin_common::service::run(
        &crate::kinds::WEAVE_NODES,
        plugin_common::service::ServiceConfig {
            contracts: "{\"okf-ops\": \"1\"}",
            rpc: Some(crate::rpc::handle_cancellable),
            detach: Some(crate::kinds::detach),
        },
    );
    // `service::run` cancels and joins detached/RPC workers before returning;
    // stop every graph owner and release embroider pins now.
    graphs::manager().shutdown_all();
    let _ = shutdown.send(true);
    let http_result = handle.join().unwrap_or_else(|_| Err("HTTP thread panicked".to_string()));
    discovery.remove();
    service_result?;
    http_result?;
    eprintln!("brocart: stopped");
    Ok(())
}

/// Ctrl+C, SIGTERM where the platform has it, `/admin/shutdown`.
async fn stop_signal(stop: tokio::sync::watch::Receiver<bool>) {
    tokio::select! {
        _ = shutdown_signal() => {}
        _ = watch_stop(stop) => {}
    }
}

async fn watch_stop(mut stop: tokio::sync::watch::Receiver<bool>) {
    let _ = stop.wait_for(|down| *down).await;
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<Options>, String> {
        Options::parse(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn accepts_standalone_and_service_flags_and_defaults_to_loopback() {
        let options = parse(&["--listen", "127.0.0.1:0", "--idle-exit", "0"]).unwrap().unwrap();
        assert_eq!(options.mode, Mode::Listen("127.0.0.1:0".parse().unwrap()));
        assert_eq!(options.idle_exit, Duration::ZERO);
        assert!(!options.reuse);

        let defaults = parse(&[]).unwrap().unwrap();
        assert_eq!(defaults.mode, Mode::Listen("127.0.0.1:0".parse().unwrap()));
        assert_eq!(defaults.idle_exit, Duration::from_secs(600));

        let service = parse(&["--weave-node", "--idle", "5"]).unwrap().unwrap();
        assert_eq!(service.mode, Mode::WeaveNode);
        assert_eq!(service.idle_exit, Duration::from_secs(5));
    }

    #[test]
    fn parses_equals_forms_and_host_port_overrides() {
        let options = parse(&["--listen=127.0.0.1:1", "--host", "127.0.0.2", "--port=8080", "--reuse"])
            .unwrap()
            .unwrap();
        assert_eq!(options.mode, Mode::Listen("127.0.0.2:8080".parse().unwrap()));
        assert!(options.reuse);
    }

    #[test]
    fn weave_node_rejects_standalone_only_flags() {
        assert!(parse(&["--weave-node", "--listen", "127.0.0.1:0"]).is_err());
        assert!(parse(&["--weave-node", "--reuse"]).is_err());
    }

    #[test]
    fn rejects_unknown_options_and_bad_values() {
        assert!(parse(&["--nope"]).is_err());
        assert!(parse(&["--listen", "nope"]).is_err());
        assert!(parse(&["--idle-exit", "soon"]).is_err());
        assert!(parse(&["--listen"]).is_err());
    }
}
