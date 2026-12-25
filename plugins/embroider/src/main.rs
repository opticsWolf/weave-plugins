// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `embroider`: the shared ONNX inference host (D11, §10.1, §10.6).
//!
//! It is the one process in the stack that links ONNX Runtime and serves
//! embroider's models over HTTP ("lane B"), with the shapes
//! `python -m embroider.serve` answers so okfgraph's `docs/external-api.md`
//! and Silk's Python side both attach to it unchanged. bobine's document
//! converter is its own plugin (§10.7), not a route here.
//!
//! Two modes:
//!
//! - `embroider --weave-node`: a weave-node 2.0 service child under Weave's
//!   plugin host. It binds a loopback port itself, answers the weave-node
//!   handshake (no node kinds), writes a discovery file and stops cleanly when
//!   the host says `bye` or closes its stdin.
//! - `embroider --listen <addr>`: standalone, for Silk or `craie serve`. It
//!   prints exactly one JSON announcement line on stdout,
//!   `{"url":"http://127.0.0.1:52341","pid":12345}`, and everything else on
//!   stderr. With `--reuse` on an automatic port (port 0), a second start
//!   finds a healthy running instance in the discovery file, prints its line
//!   and exits 0.
//!
//! Models open lazily on first use, one ONNX session per `(model, revision,
//! precision, max_length)` shared by every width (`/views/{handle_id}/…`), and
//! stay warm until `--idle` expires or `/admin/unload` says otherwise.
//!
//! The admin routes take a bearer token when one is configured
//! (`--token-stdin`, or `SILK_ONNX_TOKEN`); the model wire stays open on
//! loopback so `okf serve` attaches with a plain `endpoint_url`.
//!
//! **`--token-stdin` is also the parent's liveness channel.** The manager
//! writes the token line and then keeps the write end of that pipe open for
//! this process's whole life, so end-of-file on stdin means the parent closed
//! it — a clean stop, or a crash — and this host stops itself.

mod identity;
mod models;
mod routes;
mod systemone;
mod vision;

use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use embroider::{DeviceReq, Precision};
use plugin_common::admin;
use plugin_common::discovery::{self, RecordGuard, ServiceRecord};
use plugin_common::ort::{find_shipped_library, ORT_DYLIB_ENV};
use serde_json::{json, Value};

/// Discovery record name: `<state_dir>/weave-plugins/embroider.json`.
const SERVICE_NAME: &str = "embroider";

/// Usage text, printed by `--help`.
const USAGE: &str = "\
embroider — ONNX Runtime inference host: embroider's models over HTTP

USAGE:
    embroider --weave-node
    embroider [OPTIONS]

OPTIONS:
    --listen <ADDR>        Address to bind (default 127.0.0.1:0; port 0 picks a
                           free port and the bound URL is printed on stdout)
    --host <HOST>          Overrides the host part of --listen
    --port <PORT>          Overrides the port part of --listen
    --model <ID>           A model this host serves (repeatable). Registry ids
                           only; the kind comes from embroider's registry.
    --device <WORD>        auto (default), cpu or cuda
    --precision <WORD>     auto (default), fp32, fp16, int8 or q8
    --cache-dir <DIR>      Hugging Face hub cache (alias: --models-dir)
    --revision <REV>       Branch, tag or sha to open the models at
    --dim <N>              Embed/vision width (0 = the model's native width)
    --max-length <N>       Token ceiling (the model's own by default)
    --idle <SECS>          Unload a view after this long unused (default 600,
                           0 keeps everything until the process stops). Views
                           opened by /admin/load stay until /admin/unload.
    --reuse                On an automatic port (port 0), reuse a healthy
                           running instance: print its {url,pid} line and exit
                           0 instead of starting a second host
    --token-stdin          Read the admin bearer token from one line on stdin
                           (else SILK_ONNX_TOKEN; without either, the admin
                           routes are loopback-only and unauthenticated)
    -h, --help             This text
    -V, --version          The version, with the embroider it was built against

ROUTES:
    GET  /health                  ok, engine, device, providers, views, pins
    GET  /v1/models               embroider identities (what okfgraph pins)
    POST /v1/embeddings           OpenAI embeddings shape
    POST /v1/images/embeddings    the vision slot, same space as its text partner
    POST /v1/rerank               Cohere/Jina shape (top_n honoured)
    POST /v1/systemone            embroider decide / decide-laya / decide-2b
    POST /tokenize                {tokens, count} from the model's tokenizer
    GET  /views/{handle_id}/v1/models      that view's own identity row, only
    POST /views/{handle_id}/v1/embeddings  the same wire, pinned to one view
    POST /views/{handle_id}/v1/{images/embeddings,rerank,systemone}
    POST /views/{handle_id}/tokenize
    POST /admin/load              load (or pin) a model, answer its handle
    POST /admin/unload            drop one pin (the last closes the session)
    POST /admin/shutdown          graceful stop
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--weave-node") {
        let options = match parse_service_options(args.iter().skip(1).cloned()) {
            Ok(options) => options,
            Err(message) => {
                eprintln!("embroider: {message}");
                return ExitCode::from(2);
            }
        };
        return run_weave_node(options);
    }
    let options = match Options::parse(args.into_iter()) {
        Ok(Some(options)) => options,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("embroider: {message}");
            return ExitCode::from(2);
        }
    };
    // A second `--reuse --listen 127.0.0.1:0` start finds the live host and
    // answers its announcement line without opening another model host. Not
    // for `--token-stdin`: that flag is a parent liveness pipe this process
    // must own, and joining another host would bypass it. An explicit port
    // (including one from --port) is always bound as asked.
    if options.reuse && options.listen.port() == 0 && !options.token_stdin {
        if let Some(existing) = discovery::find_running(SERVICE_NAME) {
            println!("{}", json!({"url": existing.url, "pid": existing.pid}));
            let _ = std::io::stdout().flush();
            eprintln!("embroider: reusing running host {}", existing.url);
            return ExitCode::SUCCESS;
        }
    }
    // Before the runtime and before anything is served: a host that cannot
    // read its token, or binds outside loopback without `--token-stdin`, must
    // not come up.
    if let Err(message) = validate_bind(&options) {
        eprintln!("embroider: {message}");
        return ExitCode::from(2);
    }
    let token = match startup_token(&options) {
        Ok(token) => token,
        Err(message) => {
            eprintln!("embroider: {message}");
            return ExitCode::from(2);
        }
    };
    let ort = match resolve_onnx_runtime() {
        Ok(ort) => ort,
        Err(message) => {
            eprintln!("embroider: {message}");
            return ExitCode::from(3);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("embroider: cannot start the async runtime: {err}");
            return ExitCode::from(3);
        }
    };
    match runtime.block_on(serve(options, token, ort)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("embroider: {message}");
            ExitCode::from(3)
        }
    }
}

/// Refuse a standalone bind outside loopback unless `--token-stdin` supplies
/// the admin bearer token (Decision #1).
fn validate_bind(options: &Options) -> Result<(), String> {
    if !options.listen.ip().is_loopback() && !options.token_stdin {
        return Err(format!(
            "--listen {} binds a non-loopback address and requires --token-stdin with a non-empty admin token",
            options.listen
        ));
    }
    Ok(())
}

/// `--weave-node` accepts the service-mode defaults plus an optional `--idle`.
fn parse_service_options(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::defaults();
    let mut args = args.peekable();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--idle" => {
                let raw = args.next().ok_or_else(|| "--idle needs a value (see --help)".to_string())?;
                let idle: u64 = raw.parse().map_err(|err| format!("--idle {raw}: {err}"))?;
                options.idle = Duration::from_secs(idle);
            }
            other => return Err(format!("--weave-node: unknown option {other} (see --help)")),
        }
    }
    Ok(options)
}

/// The admin bearer token: `--token-stdin` first, then `SILK_ONNX_TOKEN`.
///
/// It is never printed, logged or published: `/health` says only whether one
/// guards the admin routes. An empty line or an empty variable is not a token.
fn startup_token(options: &Options) -> Result<Option<Arc<str>>, String> {
    if options.token_stdin {
        return admin::read_token_stdin().map(|token| Some(Arc::<str>::from(token)));
    }
    let token = std::env::var("SILK_ONNX_TOKEN").ok().map(|token| token.trim().to_string());
    Ok(token.filter(|token| !token.is_empty()).map(Arc::<str>::from))
}

/// One parsed command line.
struct Options {
    listen: SocketAddr,
    device: DeviceReq,
    precision: Precision,
    cache_dir: Option<PathBuf>,
    revision: Option<String>,
    dim: usize,
    max_length: Option<usize>,
    idle: Duration,
    models: Vec<String>,
    token_stdin: bool,
    reuse: bool,
}

impl Options {
    /// The service-mode defaults: loopback port 0, auto device/precision, idle
    /// sweep 600 s, no declared models.
    fn defaults() -> Self {
        Options {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            device: DeviceReq::Auto,
            precision: Precision::Auto,
            cache_dir: None,
            revision: None,
            dim: 0,
            max_length: None,
            idle: Duration::from_secs(600),
            models: Vec::new(),
            token_stdin: false,
            reuse: false,
        }
    }

    fn parse(args: impl Iterator<Item = String>) -> Result<Option<Self>, String> {
        let mut port: Option<u16> = None;
        let mut listen: Option<SocketAddr> = None;
        let mut host: Option<String> = None;
        let mut device = DeviceReq::Auto;
        let mut precision = Precision::Auto;
        let mut cache_dir = None;
        let mut revision = None;
        let mut dim = 0usize;
        let mut max_length = None;
        let mut idle = 600u64;
        let mut models = Vec::new();
        let mut token_stdin = false;
        let mut reuse = false;

        let mut args = args.peekable();
        while let Some(flag) = args.next() {
            let mut value = |flag: &str| -> Result<String, String> {
                args.next().ok_or_else(|| format!("{flag} needs a value (see --help)"))
            };
            match flag.as_str() {
                "-h" | "--help" => {
                    print!("{USAGE}");
                    return Ok(None);
                }
                "-V" | "--version" => {
                    // The manager greps both halves before it spawns this host:
                    // the crate it expects, and the embroider the vectors (and
                    // so every `space` a graph pinned) come from. The package
                    // name keeps "embroider " unambiguous for Silk's parser.
                    println!(
                        "{} {} (embroider {})",
                        env!("CARGO_PKG_NAME"),
                        env!("CARGO_PKG_VERSION"),
                        identity::ENGINE_VERSION
                    );
                    return Ok(None);
                }
                "--token-stdin" => token_stdin = true,
                "--reuse" => reuse = true,
                "--listen" => {
                    let raw = value("--listen")?;
                    listen = Some(raw.parse().map_err(|err| format!("--listen {raw}: {err}"))?);
                }
                "--host" => host = Some(value("--host")?),
                "--port" => {
                    let raw = value("--port")?;
                    port = Some(raw.parse().map_err(|err| format!("--port {raw}: {err}"))?);
                }
                "--model" => models.push(value("--model")?),
                "--device" => {
                    let raw = value("--device")?;
                    device = DeviceReq::parse(&raw).map_err(|err| format!("--device: {err:#}"))?;
                }
                "--precision" => {
                    let raw = value("--precision")?;
                    precision = Precision::parse(&raw).map_err(|err| format!("--precision: {err:#}"))?;
                }
                "--cache-dir" | "--models-dir" => cache_dir = Some(PathBuf::from(value(&flag)?)),
                "--revision" => revision = Some(value("--revision")?),
                "--dim" => {
                    let raw = value("--dim")?;
                    dim = raw.parse().map_err(|err| format!("--dim {raw}: {err}"))?;
                }
                "--max-length" => {
                    let raw = value("--max-length")?;
                    max_length = Some(raw.parse().map_err(|err| format!("--max-length {raw}: {err}"))?);
                }
                "--idle" => {
                    let raw = value("--idle")?;
                    idle = raw.parse().map_err(|err| format!("--idle {raw}: {err}"))?;
                }
                other => return Err(format!("unknown option {other} (see --help)")),
            }
        }

        let mut listen = listen.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
        if let Some(host) = host {
            let ip = host.parse().map_err(|err| format!("--host {host}: {err}"))?;
            listen.set_ip(ip);
        }
        if let Some(port) = port {
            listen.set_port(port);
        }
        for id in &models {
            if identity::registry_row(id).is_none() {
                return Err(format!(
                    "--model {id}: not in embroider's registry (one of: {})",
                    registry_ids().join(", ")
                ));
            }
        }
        Ok(Some(Options {
            listen,
            device,
            precision,
            cache_dir,
            revision,
            dim,
            max_length,
            idle: Duration::from_secs(idle),
            models,
            token_stdin,
            reuse,
        }))
    }
}

/// Every model id embroider's registry lists, for the bad-`--model` message.
fn registry_ids() -> Vec<String> {
    let mut ids: Vec<String> = embroider::builtin_models().iter().map(|spec| spec.id.to_string()).collect();
    ids.extend(embroider::builtin_tasks().iter().map(|spec| spec.id.to_string()));
    ids
}

/// The ONNX Runtime library this process uses, and the version it says it is.
struct OnnxRuntime {
    path: PathBuf,
    version: String,
}

/// Find ONNX Runtime where it was shipped (see [`plugin_common::ort`]) and
/// check its version. Never the system's: without a usable library this host
/// has nothing to serve, so the caller stops and says why.
fn resolve_onnx_runtime() -> Result<OnnxRuntime, String> {
    let exe_dir =
        std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)).unwrap_or_default();
    // Weave names the set's folder in `WEAVE_PLUGIN_DIR`. Weave 0.3.0 does
    // not yet: there its install layout says where this plugin is.
    let installs: Vec<PathBuf> = std::env::var_os("WEAVE_PLUGIN_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .chain(plugin_common::user_plugin_dir("opticswolf/embroider"))
        .collect();
    let named = std::env::var(ORT_DYLIB_ENV).ok();
    let path = find_shipped_library(named.as_deref(), &exe_dir, &installs).ok_or_else(|| {
        format!(
            "ONNX Runtime not found: {} is neither beside this program ('{}') nor in the installed \
             opticswolf/embroider plugin. Install the plugin again, or name the library in {ORT_DYLIB_ENV}.",
            plugin_common::ort::platform_library_name(),
            exe_dir.display()
        )
    })?;
    let version = plugin_common::ort::check_library(&path).map_err(|why| {
        let hint = match named.filter(|name| !name.trim().is_empty()) {
            Some(_) => format!("It is named in {ORT_DYLIB_ENV}: correct or remove that."),
            None => "Install the opticswolf/embroider plugin again.".to_string(),
        };
        format!("ONNX Runtime cannot be used: {why}. {hint}")
    })?;
    Ok(OnnxRuntime { path, version })
}

/// What [`start_host`] has bound and published, before the caller announces or
/// serves it.
struct RunningHost {
    app: Arc<routes::App>,
    listener: tokio::net::TcpListener,
    address: SocketAddr,
    stop: tokio::sync::watch::Receiver<bool>,
    record: RecordGuard,
}

/// Bind the loopback listener, configure ONNX Runtime, publish the discovery
/// record (removed when the returned guard drops), and build the app.
async fn start_host(
    options: &Options,
    token: Option<Arc<str>>,
    ort: OnnxRuntime,
    service_mode: bool,
) -> Result<RunningHost, String> {
    // Once, before the first session: the device policy lives in this call's
    // env (`ORT_DYLIB_PATH`) and the report rides `/health`.
    let report = embroider::configure_runtime(Some(&ort.path.to_string_lossy()), &[])
        .map_err(|err| format!("ONNX Runtime is not configured: {err:#}"))?;
    let host = identity::Host {
        device: options.device,
        precision: options.precision,
        cache_dir: options.cache_dir.clone(),
        revision: options.revision.clone(),
        dim: options.dim,
        max_length: options.max_length,
        partner_max_length: None,
    };
    let listener = tokio::net::TcpListener::bind(options.listen)
        .await
        .map_err(|err| format!("cannot bind {}: {err}", options.listen))?;
    let address = listener.local_addr().map_err(|err| format!("cannot read the bound address: {err}"))?;
    let (shutdown, stop) = tokio::sync::watch::channel(false);
    let app = Arc::new(routes::App {
        pool: Arc::new(models::Pool::new(host.clone())),
        declared: options.models.clone(),
        host,
        runtime: report,
        ort_version: ort.version.clone(),
        bound: address,
        token,
        shutdown,
        service_mode,
    });
    // One discovery file in both modes: Weave's host does not publish service
    // addresses to other sets yet, so standalone clients and later plugins
    // find the host here. Written after bind, removed on clean exit.
    let record = RecordGuard::new(SERVICE_NAME, std::process::id());
    let entry = ServiceRecord {
        url: format!("http://{address}"),
        pid: std::process::id(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        engine_version: Some(identity::ENGINE_VERSION.to_string()),
        ort_version: Some(ort.version),
        started_at: discovery::unix_secs(),
    };
    if let Err(err) = record.publish(&entry) {
        eprintln!("embroider: cannot write discovery record: {err}");
    }
    Ok(RunningHost { app, listener, address, stop, record })
}

/// Standalone `--listen` mode.
async fn serve(options: Options, token: Option<Arc<str>>, ort: OnnxRuntime) -> Result<(), String> {
    let RunningHost { app, listener, address, stop, record } =
        start_host(&options, token, ort, false).await?;
    // Before the first request is served: a host whose parent is already gone
    // must not start taking work.
    if options.token_stdin {
        let stop = app.shutdown.clone();
        admin::watch_stdin("embroider", move || {
            stop.send_replace(true);
        });
    }

    // One line, one JSON object: a manager reads the port and the pid and
    // never parses a log.
    println!("{}", json!({"url": format!("http://{address}"), "pid": std::process::id()}));
    let _ = std::io::stdout().flush();
    eprintln!("embroider: listening http://{address}");
    // An address chosen on purpose is served as asked, but never silently: no
    // authentication on the model wire.
    if let Some(warning) = routes::exposure_warning(&address) {
        eprintln!("embroider: WARNING: {warning}");
    }

    spawn_idle_ticker(Arc::clone(&app.pool), options.idle);

    // A loopback bind answers loopback names only (DNS rebinding); an
    // address chosen on purpose is served as asked.
    let router = routes::router(Arc::clone(&app));
    let router = if address.ip().is_loopback() {
        router.layer(axum::middleware::from_fn(routes::loopback_host_only))
    } else {
        router
    };
    let served = axum::serve(listener, router)
        .with_graceful_shutdown(stop_signal(stop))
        .await
        .map_err(|err| format!("server failed: {err}"));
    drop(record);
    eprintln!("embroider: stopped");
    served
}

/// `--weave-node`: a weave-node 2.0 service child under Weave's plugin host.
fn run_weave_node(options: Options) -> ExitCode {
    let token = match startup_token(&options) {
        Ok(token) => token,
        Err(message) => {
            eprintln!("embroider: {message}");
            return ExitCode::from(2);
        }
    };
    let ort = match resolve_onnx_runtime() {
        Ok(ort) => ort,
        Err(message) => {
            eprintln!("embroider: {message}");
            let _ =
                plugin_common::service::refuse(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"), &message);
            return ExitCode::from(3);
        }
    };
    // The handshake goes out before binding so the host sees its service
    // child start immediately; the host's `describe` frame waits in the pipe
    // until the reader thread below drains it.
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let hello = json!({
        "op": "hello",
        "revision": "weave-node 2.0",
        "pid": std::process::id(),
        "crate": env!("CARGO_PKG_NAME"),
        "version": env!("CARGO_PKG_VERSION"),
        "contracts": {},
    });
    if let Err(err) = send_service_frame(&out, &hello, &[]) {
        eprintln!("embroider: cannot send weave-node hello: {err}");
        return ExitCode::from(3);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("embroider: cannot start the async runtime: {err}");
            return ExitCode::from(3);
        }
    };
    match runtime.block_on(serve_weave_node(options, token, ort, out)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("embroider: {message}");
            ExitCode::from(3)
        }
    }
}

async fn serve_weave_node(
    options: Options,
    token: Option<Arc<str>>,
    ort: OnnxRuntime,
    out: Arc<Mutex<std::io::Stdout>>,
) -> Result<(), String> {
    let RunningHost { app, listener, address, stop, record } = start_host(&options, token, ort, true).await?;
    // The reader answers the host's `describe` with an empty declaration list
    // and watches for `bye` / EOF, the host's clean shutdown signal.
    let shutdown = app.shutdown.clone();
    let reader = std::thread::Builder::new()
        .name("embroider-weave-node".to_string())
        .spawn(move || weave_node_reader(out, shutdown))
        .map_err(|err| format!("cannot start the weave-node reader: {err}"))?;
    // Idle ad-hoc/unpinned views evict in service mode too (Decision #1).
    spawn_idle_ticker(Arc::clone(&app.pool), options.idle);

    let router = routes::router(Arc::clone(&app));
    let router = if address.ip().is_loopback() {
        router.layer(axum::middleware::from_fn(routes::loopback_host_only))
    } else {
        router
    };
    eprintln!("embroider: weaving service listening http://{address}");
    let served = axum::serve(listener, router)
        .with_graceful_shutdown(stop_signal(stop))
        .await
        .map_err(|err| format!("server failed: {err}"));
    drop(record);
    drop(reader);
    eprintln!("embroider: stopped");
    served
}

fn send_service_frame(
    out: &Arc<Mutex<std::io::Stdout>>,
    header: &Value,
    payload: &[u8],
) -> std::io::Result<()> {
    let mut guard = out.lock().map_err(|_| std::io::Error::other("stdout lock poisoned"))?;
    weave_node::wire::write_frame(&mut *guard, header, payload)
}

/// Drain weave-node frames until the host says `bye` or closes stdin, then
/// flip the shutdown watch so the HTTP server stops and the record is removed.
fn weave_node_reader(out: Arc<Mutex<std::io::Stdout>>, shutdown: tokio::sync::watch::Sender<bool>) {
    let stdin = std::io::stdin();
    let mut reader = std::io::BufReader::new(stdin.lock());
    loop {
        match weave_node::wire::read_frame(&mut reader) {
            Ok(Some((header, _payload))) => match header["op"].as_str() {
                Some("describe") => {
                    let reply = json!({"op": "declarations", "declarations": []});
                    if let Err(err) = send_service_frame(&out, &reply, &[]) {
                        eprintln!("embroider: cannot answer weave-node describe: {err}");
                        break;
                    }
                }
                Some("bye") => break,
                Some("rpc") => {
                    if let Some(id) = header["id"].as_u64() {
                        let reply = json!({
                            "op": "rpc_result",
                            "id": id,
                            "error": {"code": -32601, "message": "embroider declares no RPC methods"},
                        });
                        if let Err(err) = send_service_frame(&out, &reply, &[]) {
                            eprintln!("embroider: cannot answer weave-node rpc: {err}");
                            break;
                        }
                    }
                }
                _ => {}
            },
            Ok(None) => {
                eprintln!("embroider: weave-node stdin closed");
                break;
            }
            Err(err) => {
                eprintln!("embroider: weave-node read failed: {err}");
                break;
            }
        }
    }
    let _ = shutdown.send(true);
}

/// Ctrl+C, SIGTERM where the platform has it, `/admin/shutdown`, or the
/// parent closing this process's stdin.
///
/// The admin route flips a `watch` channel: the request is kept, so a client
/// that shuts the host down before the server polls this future still stops it.
async fn stop_signal(mut stop: tokio::sync::watch::Receiver<bool>) {
    let requested = async {
        let _ = stop.wait_for(|down| *down).await;
    };
    tokio::select! {
        _ = shutdown_signal() => {}
        _ = requested => {}
    }
}

/// Spawn the idle sweep ticker for *pool* (`idle` zero disables it).
fn spawn_idle_ticker(pool: Arc<models::Pool>, idle: Duration) {
    if idle.is_zero() {
        return;
    }
    let period = Duration::from_secs((idle.as_secs() / 4).clamp(1, 60));
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(period);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            idle_tick(Arc::clone(&pool), idle).await;
        }
    });
}

/// One idle tick: unload idle views. Tearing down ONNX sessions runs off the
/// async threads.
async fn idle_tick(pool: Arc<models::Pool>, idle: Duration) {
    for handle_id in pool.sweep(idle).await {
        eprintln!("embroider: {handle_id} unloaded after {}s idle", idle.as_secs());
    }
}

/// Ctrl+C, or SIGTERM where the platform has it.
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            eprintln!("embroider: cannot listen for Ctrl+C: {err}");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                eprintln!("embroider: cannot listen for SIGTERM: {err}");
                std::future::pending::<()>().await;
            }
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
    use crate::identity::Host;
    use crate::models::{Need, Pool, Session, ViewRequest};

    #[test]
    fn weave_node_accepts_an_idle_sweep_and_refuses_other_flags() {
        let options =
            parse_service_options(["--idle".to_string(), "2".to_string()].into_iter()).expect("idle");
        assert_eq!(options.idle, Duration::from_secs(2));
        assert_eq!(options.listen, SocketAddr::from(([127, 0, 0, 1], 0)));
        assert!(
            parse_service_options(["--listen".to_string(), "127.0.0.1:0".to_string()].into_iter()).is_err()
        );
        assert!(parse_service_options(["--idle".to_string()].into_iter()).is_err());
        assert!(parse_service_options(["--token-stdin".to_string()].into_iter()).is_err());
    }

    #[test]
    fn standalone_non_loopback_bind_requires_token_stdin() {
        let mut options = Options::defaults();
        options.listen = SocketAddr::from(([0, 0, 0, 0], 0));
        let message = validate_bind(&options).expect_err("non-loopback without token-stdin");
        assert!(message.contains("--token-stdin"), "{message}");
        options.token_stdin = true;
        assert!(validate_bind(&options).is_ok());
    }

    #[tokio::test]
    async fn the_service_idle_tick_evicts_only_unpinned_views() {
        let host = Host {
            device: DeviceReq::Cpu,
            precision: Precision::Auto,
            cache_dir: None,
            revision: None,
            dim: 0,
            max_length: None,
            partner_max_length: None,
        };
        let pool =
            Arc::new(Pool::with_opener(host, Arc::new(|_spec: &crate::models::OpenSpec| Ok(Session::Stub))));
        let pinned = pool
            .pin(ViewRequest {
                dim: Some(512),
                ..ViewRequest::defaults("google/embeddinggemma-2", Need::Text)
            })
            .await
            .expect("pin 512");
        let ad_hoc = pool
            .view_for(ViewRequest {
                dim: Some(256),
                ..ViewRequest::defaults("google/embeddinggemma-2", Need::Text)
            })
            .await
            .expect("ad-hoc 256");
        pinned.age(3600);
        ad_hoc.age(3600);
        idle_tick(Arc::clone(&pool), Duration::from_secs(60)).await;
        assert!(pool.view(&ad_hoc.handle_id).await.is_none(), "unpinned idle view is swept in service mode");
        assert!(pool.view(&pinned.handle_id).await.is_some(), "pinned view survives the sweep");
    }
}
