// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `bobine-plugin`: bobine's document converter as a standalone HTTP host
//! (`--listen <addr>`) and as a Weave weave-node 2.0 service child
//! (`--weave-node`).
//!
//! ```text
//! bobine-plugin --listen 127.0.0.1:0 --device cpu --idle 0
//! # stdout, one line: {"url":"http://127.0.0.1:52341","pid":12345}
//! ```
//!
//! The converter wire is Silk's `silk-onnx-serve` shape (`GET /health`,
//! `POST /v1/convert`, `POST /admin/shutdown`), and the CLI accepts the flags
//! Silk's converter client passes (`--idle 0 --device ... --cache-dir ...
//! --token-stdin`), so switching Silk's converter lease to this binary only
//! needs a binary/address swap.
//!
//! ONNX Runtime is resolved from `ORT_DYLIB_PATH` or the installed
//! `opticswolf/embroider` plugin directory (D11); this binary never falls back
//! to a bundled runtime.

mod convert;
mod node;
mod ort;
mod routes;
mod version;

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use bobine::config::Device;
use plugin_common::discovery::{RecordGuard, ServiceRecord};
use serde_json::json;

use crate::convert::ConverterPool;

/// Discovery record name: `<state_dir>/bobine.json`.
const SERVICE_NAME: &str = "bobine";

/// Usage text, printed by `--help`.
const USAGE: &str = "\
bobine-plugin — bobine document converter: standalone HTTP host + weave-node service

USAGE:
    bobine-plugin --listen <ADDR> [OPTIONS]
    bobine-plugin --weave-node [OPTIONS]

OPTIONS:
    --listen <ADDR>        Standalone HTTP bind address (default 127.0.0.1:0;
                           port 0 picks a free port and the bound URL is printed
                           on stdout as one JSON line)
    --host <HOST>          Overrides the host part of --listen
    --port <PORT>          Overrides the port part of --listen
    --weave-node           Run as a Weave weave-node 2.0 service child: binds
                           its own loopback HTTP port and speaks the framed
                           protocol on stdin/stdout (nothing else on stdout)
    --device <WORD>        auto (default), cpu or cuda (the converter default
                           when a request does not name one)
    --cache-dir <DIR>      Hugging Face hub cache (alias: --models-dir)
    --idle <SECS>          Close an idle converter after this long unused
                           (default 600, 0 keeps everything until the process
                           stops)
    --token-stdin          Read the admin bearer token from one line on stdin
                           (else BOBINE_PLUGIN_TOKEN, then SILK_ONNX_TOKEN;
                           without any, the admin routes are loopback-only and
                           unauthenticated). Standalone only.
    -h, --help             This text
    -V, --version          The version, with bobine and embroider it was built
                           against

ROUTES:
    GET  /health                  engine, versions, ORT dylib, warm converters
    POST /v1/convert              bobine: PDF/DOCX/PPTX/XLSX/text -> Markdown (NDJSON)
    POST /admin/shutdown          graceful stop (loopback + token when configured)
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Listen(SocketAddr),
    WeaveNode,
}

/// One parsed command line.
struct Options {
    mode: Mode,
    device: Device,
    cache_dir: Option<PathBuf>,
    idle: Duration,
    token_stdin: bool,
}

impl Options {
    // TODO(M4a): move this Silk-compatible flag parser to plugin-common once
    // the shared helper grows the listen/service and converter options.
    fn parse(args: impl Iterator<Item = String>) -> Result<Option<Options>, String> {
        let mut args = args.peekable();
        let mut listen: Option<SocketAddr> = None;
        let mut host: Option<String> = None;
        let mut port: Option<u16> = None;
        let mut weave_node = false;
        let mut device = Device::Auto;
        let mut cache_dir = None;
        let mut idle = 600u64;
        let mut token_stdin = false;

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
                "--device" => {
                    let raw = value(&mut args, "--device", inline)?;
                    device = Device::parse(&raw).map_err(|err| format!("--device: {err}"))?;
                }
                "--cache-dir" | "--models-dir" => {
                    cache_dir = Some(PathBuf::from(value(&mut args, &flag, inline)?))
                }
                "--idle" => {
                    let raw = value(&mut args, "--idle", inline)?;
                    idle = raw.parse().map_err(|err| format!("--idle {raw}: {err}"))?;
                }
                other => return Err(format!("unknown option {other} (see --help)")),
            }
        }

        if weave_node {
            if listen.is_some() || host.is_some() || port.is_some() {
                return Err(
                    "--weave-node binds its own loopback HTTP port; --listen/--host/--port are standalone-only"
                        .to_string(),
                );
            }
            if token_stdin {
                return Err(
                    "--token-stdin cannot be used with --weave-node: stdin carries the weave-node protocol"
                        .to_string(),
                );
            }
            return Ok(Some(Options {
                mode: Mode::WeaveNode,
                device,
                cache_dir,
                idle: Duration::from_secs(idle),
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
            device,
            cache_dir,
            idle: Duration::from_secs(idle),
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
            eprintln!("bobine-plugin: {message}");
            return ExitCode::from(2);
        }
    };
    // Before anything is served: a host that cannot read its token must not
    // come up without it.
    let token = match startup_token(&options) {
        Ok(token) => token,
        Err(message) => {
            eprintln!("bobine-plugin: {message}");
            return ExitCode::from(2);
        }
    };
    if let Mode::Listen(addr) = options.mode {
        if let Err(message) = validate_bind(addr, token.is_some()) {
            eprintln!("bobine-plugin: {message}");
            return ExitCode::from(2);
        }
    }
    // D11: resolve ONNX Runtime before bobine/ort is touched, and fail clearly
    // naming embroider when there is none.
    let resolved_ort = match ort::resolve() {
        Ok(resolved) => resolved,
        Err(message) => {
            eprintln!("bobine-plugin: {message}");
            return ExitCode::from(3);
        }
    };
    let result = match options.mode {
        Mode::Listen(addr) => serve_standalone(options, token, resolved_ort, addr),
        Mode::WeaveNode => serve_weave_node(options, token, resolved_ort),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("bobine-plugin: {message}");
            ExitCode::from(3)
        }
    }
}

/// The admin bearer token: `--token-stdin` first, then `BOBINE_PLUGIN_TOKEN`,
/// then `SILK_ONNX_TOKEN`.
///
/// It is never printed, logged or published: `/health` says only whether one
/// guards the admin routes. An empty line or an empty variable is not a token.
fn startup_token(options: &Options) -> Result<Option<Arc<str>>, String> {
    if options.token_stdin {
        return plugin_common::admin::read_token_stdin().map(|token| Some(Arc::<str>::from(token)));
    }
    for key in ["BOBINE_PLUGIN_TOKEN", "SILK_ONNX_TOKEN"] {
        if let Ok(raw) = std::env::var(key) {
            let token = raw.trim();
            if !token.is_empty() {
                return Ok(Some(Arc::<str>::from(token)));
            }
        }
    }
    Ok(None)
}

/// Refuse a standalone bind outside loopback without an admin token; a
/// non-loopback bind is always bearer-guarded (`--token-stdin` or the env
/// token fallbacks).
fn validate_bind(addr: SocketAddr, token_configured: bool) -> Result<(), String> {
    if !addr.ip().is_loopback() && !token_configured {
        return Err(format!(
            "--listen {addr} binds a non-loopback address without an admin token; pass --token-stdin, \
             BOBINE_PLUGIN_TOKEN or SILK_ONNX_TOKEN"
        ));
    }
    Ok(())
}

/// Probe the active device. `cpu` stays CPU; `auto`/`cuda` use CUDA only when
/// the loaded ONNX Runtime library registers it (matching embroider's
/// `resolved_device`).
fn resolved_device(device: Device) -> &'static str {
    match device {
        Device::Cpu => "cpu",
        Device::Auto | Device::Cuda => {
            if bobine::runtime::execution_providers().contains(&"cuda") {
                "cuda"
            } else {
                "cpu"
            }
        }
    }
}

fn make_pool(options: &Options) -> Arc<ConverterPool> {
    Arc::new(ConverterPool::new(options.cache_dir.clone(), options.idle, options.device))
}

/// Publish `<state_dir>/bobine.json` after the listener is bound, using the
/// shared `plugin-common` discovery convention (`WEAVE_PLUGINS_STATE_DIR`,
/// falling back to the platform state directory).
fn publish_discovery(address: &SocketAddr) -> Result<RecordGuard, String> {
    let guard = RecordGuard::new(SERVICE_NAME, std::process::id());
    let mut entry =
        ServiceRecord::new(format!("http://{address}"), std::process::id(), version::CRATE_VERSION);
    entry.engine_version = Some(version::BOBINE_VERSION.to_string());
    guard.publish(&entry).map_err(|err| format!("cannot publish discovery record: {err}"))?;
    Ok(guard)
}

fn serve_standalone(
    options: Options,
    token: Option<Arc<str>>,
    ort: ort::ResolvedOrt,
    addr: SocketAddr,
) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("cannot start the async runtime: {err}"))?;
    runtime.block_on(async move {
        let listener =
            tokio::net::TcpListener::bind(addr).await.map_err(|err| format!("cannot bind {addr}: {err}"))?;
        let address = listener.local_addr().map_err(|err| format!("cannot read the bound address: {err}"))?;
        let (shutdown, stop) = tokio::sync::watch::channel(false);
        // Before the first request is served: a host whose parent is already
        // gone must not start taking work.
        if options.token_stdin {
            watch_stdin(shutdown.clone());
        }
        let pool = make_pool(&options);
        node::install_pool(Arc::clone(&pool));
        let app = Arc::new(routes::App {
            converters: Arc::clone(&pool),
            ort,
            requested_device: options.device.as_str().to_string(),
            resolved_device: resolved_device(options.device).to_string(),
            bound: address,
            token,
            shutdown,
            service_mode: false,
        });
        let discovery = publish_discovery(&address)?;

        // One line, one JSON object: a manager reads the port and the pid and
        // never parses a log.
        println!("{}", json!({"url": format!("http://{address}"), "pid": std::process::id()}));
        let _ = std::io::stdout().flush();
        eprintln!("bobine-plugin: listening http://{address}");
        if let Some(warning) = routes::exposure_warning(&address) {
            eprintln!("bobine-plugin: WARNING: {warning}");
        }
        spawn_idle_ticker(Arc::clone(&pool), options.idle);

        // A loopback bind answers loopback names only (DNS rebinding); an
        // address chosen on purpose is served as asked.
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
        eprintln!("bobine-plugin: stopped");
        Ok(())
    })
}

fn serve_weave_node(options: Options, token: Option<Arc<str>>, ort: ort::ResolvedOrt) -> Result<(), String> {
    let pool = make_pool(&options);
    node::install_pool(Arc::clone(&pool));
    let (shutdown, stop) = tokio::sync::watch::channel(false);
    let (addr_tx, addr_rx) = std::sync::mpsc::channel::<Result<SocketAddr, String>>();
    let pool_for_http = Arc::clone(&pool);
    let shutdown_for_http = shutdown.clone();
    let requested = options.device.as_str().to_string();
    let resolved = resolved_device(options.device).to_string();
    let idle = options.idle;
    let handle = std::thread::Builder::new()
        .name("bobine-http".to_string())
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
                    converters: pool_for_http,
                    ort,
                    requested_device: requested,
                    resolved_device: resolved,
                    bound: address,
                    token,
                    shutdown: shutdown_for_http,
                    service_mode: true,
                });
                spawn_idle_ticker(Arc::clone(&app.converters), idle);
                // Service mode always binds loopback, so loopback Host names
                // only (DNS rebinding).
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
    // Published after the bind and before the service loop answers: a host
    // that reads the record can already reach `/health`.
    let discovery = match publish_discovery(&address) {
        Ok(discovery) => discovery,
        Err(message) => {
            let _ = shutdown.send(true);
            let _ = handle.join();
            return Err(message);
        }
    };
    eprintln!("bobine-plugin: weave-node service HTTP on http://{address}");

    let service_result = plugin_common::service::run(
        &node::WEAVE_NODES,
        plugin_common::service::ServiceConfig { contracts: "{}", rpc: None, detach: Some(node::detach) },
    );
    // Service shutdown joins detached workers inside `service::run` before
    // this returns; stop any remaining warm converters now.
    let _ = shutdown.send(true);
    let http_result = handle.join().unwrap_or_else(|_| Err("HTTP thread panicked".to_string()));
    discovery.remove();
    service_result?;
    http_result?;
    eprintln!("bobine-plugin: stopped");
    Ok(())
}

/// Ctrl+C, SIGTERM where the platform has it, `/admin/shutdown`, or the
/// parent closing this process's stdin.
async fn stop_signal(stop: tokio::sync::watch::Receiver<bool>) {
    tokio::select! {
        _ = shutdown_signal() => {}
        _ = watch_stop(stop) => {}
    }
}

/// The service-mode HTTP server stops only when the service loop says so (the
/// weave-node host owns the process lifetime).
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

/// Ask for a clean stop when this process's stdin reaches end-of-file.
///
/// A manager hands the token over on stdin with `--token-stdin` and then keeps
/// the write end open for as long as it lives, so EOF is the parent closing the
/// pipe — or dying and letting the OS close it. A plain thread and not a task:
/// `std::io::Stdin` blocks, and a parked worker thread is not what a server
/// wants.
fn watch_stdin(stop: tokio::sync::watch::Sender<bool>) {
    std::thread::spawn(move || {
        use std::io::Read;
        let mut stdin = std::io::stdin();
        let mut sink = [0u8; 256];
        loop {
            match stdin.read(&mut sink) {
                Ok(0) => break,
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => {
                    eprintln!("bobine-plugin: cannot read stdin: {err}");
                    break;
                }
            }
        }
        eprintln!("bobine-plugin: the parent closed stdin; stopping");
        stop.send_replace(true);
    });
}

fn spawn_idle_ticker(converters: Arc<ConverterPool>, idle: Duration) {
    if idle.is_zero() {
        return;
    }
    tokio::spawn(async move {
        let period = Duration::from_secs((idle.as_secs() / 4).clamp(1, 60));
        let mut ticker = tokio::time::interval(period);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let converters = Arc::clone(&converters);
            let closed = tokio::task::spawn_blocking(move || converters.release_idle()).await.unwrap_or(0);
            if closed > 0 {
                eprintln!("bobine-plugin: closed {closed} idle converter(s)");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<Options>, String> {
        Options::parse(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn accepts_silk_converter_flags_and_defaults_to_loopback() {
        let options = parse(&[
            "--listen",
            "127.0.0.1:0",
            "--idle",
            "0",
            "--device",
            "cpu",
            "--cache-dir",
            "/tmp/cache",
            "--token-stdin",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(options.mode, Mode::Listen("127.0.0.1:0".parse().unwrap()));
        assert_eq!(options.device, Device::Cpu);
        assert_eq!(options.idle, Duration::ZERO);
        assert_eq!(options.cache_dir, Some(PathBuf::from("/tmp/cache")));
        assert!(options.token_stdin);

        let defaults = parse(&["--device", "cuda"]).unwrap().unwrap();
        assert_eq!(defaults.mode, Mode::Listen("127.0.0.1:0".parse().unwrap()));
        assert_eq!(defaults.idle, Duration::from_secs(600));
        assert_eq!(defaults.device, Device::Cuda);
    }

    #[test]
    fn parses_equals_forms_and_host_port_overrides() {
        let options = parse(&[
            "--listen=127.0.0.1:1",
            "--host",
            "127.0.0.2",
            "--port=8080",
            "--device=auto",
            "--models-dir=hub",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(options.mode, Mode::Listen("127.0.0.2:8080".parse().unwrap()));
        assert_eq!(options.cache_dir, Some(PathBuf::from("hub")));
    }

    #[test]
    fn weave_node_rejects_standalone_only_flags() {
        let service = parse(&["--weave-node", "--device", "cpu"]).unwrap().unwrap();
        assert_eq!(service.mode, Mode::WeaveNode);
        assert!(parse(&["--weave-node", "--listen", "127.0.0.1:0"]).is_err());
        assert!(parse(&["--weave-node", "--token-stdin"]).is_err());
    }

    #[test]
    fn non_loopback_binds_require_an_admin_token() {
        let wildcard: SocketAddr = "0.0.0.0:0".parse().unwrap();
        let message = validate_bind(wildcard, false).expect_err("non-loopback without token");
        assert!(message.contains("--token-stdin"), "{message}");
        assert!(validate_bind(wildcard, true).is_ok());
        assert!(validate_bind("127.0.0.1:0".parse().unwrap(), false).is_ok());
    }

    #[test]
    fn rejects_unknown_options_and_bad_values() {
        assert!(parse(&["--nope"]).is_err());
        assert!(parse(&["--device", "dml"]).is_err());
        assert!(parse(&["--listen", "nope"]).is_err());
        assert!(parse(&["--idle", "soon"]).is_err());
        assert!(parse(&["--listen"]).is_err());
    }
}
