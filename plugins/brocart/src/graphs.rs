// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-graph server registry (D12, §10.8).
//!
//! One Brocart process owns at most one `okf serve`-equivalent server per open
//! graph. Each server is the real `okfgraph::server::serve_with` owner on its
//! own loopback port, with OKFgraph's `<db>.lock` write lock, discovery record
//! (`<db>.serve.json`), bearer token, leases and `--idle-exit` exactly as
//! `okf serve` runs them. A graph another process already serves is attached
//! to through OKFgraph discovery rather than opened a second time.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use okfgraph::client::blocking::{self, OpHttpClient};
use okfgraph::meta::ops::OpClient;
use okfgraph::server::{ServeOptions, ServerMode};
use okfgraph::settings::Settings;
use okfgraph::store::Store;
use serde_json::{json, Map, Value};

use crate::embedding;

/// Default embedding model when a graph does not name one.
pub const DEFAULT_MODEL_ID: &str = "google/embeddinggemma-2";

/// Default vector width when a graph does not name one.
pub const DEFAULT_EMBEDDING_DIM: i64 = 512;

/// The embedding ladder widths a graph may be built at.
pub const LADDER_DIMS: &[i64] = &[32, 64, 128, 256, 512, 768, 1024];

/// How long a failed start is reported to concurrent/subsequent callers before
/// one new attempt may start (prevents `Slot::Failed` thundering-herd retries).
const FAILURE_TTL: Duration = Duration::from_secs(2);

/// Default per-graph idle exit, matching embroider/bobine's idle default.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(600);

/// How long an op call may take (re-embedding and imports are long).
pub const OP_TIMEOUT: Duration = Duration::from_secs(600);

/// How long a freshly started graph server gets to publish its discovery
/// record and answer `/health`.
const START_TIMEOUT: Duration = Duration::from_secs(60);

/// What one graph is opened with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphOptions {
    pub db_path: String,
    pub bundle_root: Option<String>,
    pub model_id: String,
    pub embedding_dim: i64,
}

impl GraphOptions {
    /// Defaults for *db_path*: `google/embeddinggemma-2`, 512 dims.
    pub fn new(db_path: impl Into<String>) -> Self {
        GraphOptions {
            db_path: db_path.into(),
            bundle_root: None,
            model_id: DEFAULT_MODEL_ID.to_string(),
            embedding_dim: DEFAULT_EMBEDDING_DIM,
        }
    }

    pub fn bundle_root(mut self, root: Option<String>) -> Self {
        self.bundle_root = root;
        self
    }

    pub fn model_id(mut self, model_id: impl Into<String>) -> Self {
        let model_id = model_id.into();
        if !model_id.trim().is_empty() {
            self.model_id = model_id.trim().to_string();
        }
        self
    }

    pub fn embedding_dim(mut self, dim: i64) -> Result<Self, String> {
        if LADDER_DIMS.contains(&dim) {
            self.embedding_dim = dim;
            Ok(self)
        } else {
            Err(format!(
                "embedding_dim {dim} is not one of the ladder widths {}",
                LADDER_DIMS.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
            ))
        }
    }
}

/// A live graph owner, as Brocart and the node kinds see it.
#[derive(Clone, Debug)]
pub struct GraphHandle {
    pub db_path: String,
    pub url: String,
    pub bundle_root: Option<String>,
    pub model_id: String,
    pub embedding_dim: i64,
    pub lane: String,
    pub space: Option<String>,
    pub pid: Option<u32>,
    pub owned: bool,
    /// Refcounted embroider view pins held by this open graph; released on
    /// close so the host can evict unused sessions.
    pub pins: Vec<embedding::ViewPin>,
}

impl GraphHandle {
    /// The `okf_graph` handle the node kinds carry.
    pub fn to_value(&self) -> Value {
        json!({
            "db_path": self.db_path,
            "url": self.url,
            "bundle_root": self.bundle_root,
            "model_id": self.model_id,
            "embedding_dim": self.embedding_dim,
            "lane": self.lane,
            "space": self.space,
        })
    }
}

enum Slot {
    Starting,
    Ready(GraphHandle),
    Failed { message: String, at: Instant },
}

struct RegistryState {
    slots: HashMap<String, Slot>,
}

/// The process-wide graph registry.
pub struct GraphManager {
    state: Mutex<RegistryState>,
    ready: Condvar,
    threads: Mutex<HashMap<String, Vec<JoinHandle<()>>>>,
    idle_exit: Duration,
}

type StartFailure = (String, Option<JoinHandle<()>>);
type StartResult = Result<(GraphHandle, Option<JoinHandle<()>>), StartFailure>;

impl GraphManager {
    /// A manager whose graph servers exit after *idle_exit* with no lease, job
    /// or request (zero disables idle exit).
    pub fn new(idle_exit: Duration) -> Self {
        GraphManager {
            state: Mutex::new(RegistryState { slots: HashMap::new() }),
            ready: Condvar::new(),
            threads: Mutex::new(HashMap::new()),
            idle_exit,
        }
    }

    /// Ensure the graph is served and return its live handle.
    ///
    /// With `create = false` a missing database is refused before anything is
    /// started; with `create = true` the graph server creates it, like
    /// `okf serve` does.
    pub fn ensure(&self, options: GraphOptions, create: bool) -> Result<GraphHandle, String> {
        let key = canonical_db_path(&options.db_path);
        if key.is_empty() {
            return Err("no knowledge graph database path was given".to_string());
        }
        if !create && !Path::new(&key).is_file() {
            return Err(format!(
                "knowledge graph database '{key}' does not exist; open or create it with a \
                 brocart.knowledge_graph node first"
            ));
        }
        loop {
            let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
            match state.slots.get(&key) {
                Some(Slot::Ready(handle)) => {
                    if let Some(mismatch) = options_mismatch(handle, &options) {
                        return Err(format!("knowledge graph '{key}' is already open with {mismatch}"));
                    }
                    let handle = handle.clone();
                    drop(state);
                    if let Some(url) = blocking::discover(&key, Duration::from_secs(2)) {
                        let mut live = handle;
                        live.url = url;
                        return Ok(live);
                    }
                    // The server exited (idle exit, admin shutdown or crash):
                    // forget it, release its pins and clean up its thread
                    // before a fresh owner starts.
                    let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
                    let stale = match state.slots.get(&key) {
                        Some(Slot::Ready(current)) if current.url == handle.url => state.slots.remove(&key),
                        _ => None,
                    };
                    drop(state);
                    if let Some(Slot::Ready(old)) = stale {
                        embedding::release_pins(&old.pins);
                    }
                    self.join_threads(&key);
                    continue;
                }
                Some(Slot::Starting) => {
                    state = self.ready.wait(state).unwrap_or_else(|err| err.into_inner());
                    drop(state);
                    continue;
                }
                Some(Slot::Failed { message, at }) => {
                    let message = message.clone();
                    let elapsed = at.elapsed();
                    if elapsed < FAILURE_TTL {
                        return Err(message);
                    }
                    state.slots.remove(&key);
                    drop(state);
                    continue;
                }
                None => {
                    state.slots.insert(key.clone(), Slot::Starting);
                    drop(state);
                    let outcome = self.start_graph(&key, &options);
                    let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
                    match outcome {
                        Ok((handle, thread)) => {
                            if let Some(thread) = thread {
                                self.threads
                                    .lock()
                                    .unwrap_or_else(|err| err.into_inner())
                                    .entry(key.clone())
                                    .or_default()
                                    .push(thread);
                            }
                            state.slots.insert(key.clone(), Slot::Ready(handle.clone()));
                            self.ready.notify_all();
                            return Ok(handle);
                        }
                        Err((message, orphan_thread)) => {
                            if let Some(thread) = orphan_thread {
                                self.threads
                                    .lock()
                                    .unwrap_or_else(|err| err.into_inner())
                                    .entry(key.clone())
                                    .or_default()
                                    .push(thread);
                            }
                            // Keep the failure visible briefly so waiters wake
                            // and return it instead of all retrying at once.
                            state.slots.insert(
                                key.clone(),
                                Slot::Failed { message: message.clone(), at: Instant::now() },
                            );
                            self.ready.notify_all();
                            return Err(message);
                        }
                    }
                }
            }
        }
    }

    fn join_threads(&self, key: &str) {
        let threads = self.threads.lock().unwrap_or_else(|err| err.into_inner()).remove(key);
        if let Some(threads) = threads {
            join_briefly(threads);
        }
    }

    /// Call one OKFgraph op on the graph, ensuring its server is live first.
    pub fn call_op(
        &self,
        options: GraphOptions,
        op: &str,
        params: &Map<String, Value>,
        create: bool,
    ) -> Result<Value, String> {
        self.call_op_cancellable(options, op, params, create, None)
    }

    /// [`GraphManager::call_op`] with a cooperative cancellation flag: long
    /// job ops (`reembed`, `import_files`, ...) are submitted through
    /// OKFgraph's `/jobs/{op}` API and cancelled with `/jobs/{id}/cancel`.
    pub fn call_op_cancellable(
        &self,
        options: GraphOptions,
        op: &str,
        params: &Map<String, Value>,
        create: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<Value, String> {
        let handle = self.ensure(options, create)?;
        call_handle_cancellable(&handle, op, params, cancel)
    }

    /// Every graph this process currently knows as ready.
    pub fn list(&self) -> Vec<GraphHandle> {
        let state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        let mut handles: Vec<GraphHandle> = state
            .slots
            .values()
            .filter_map(|slot| match slot {
                Slot::Ready(handle) => Some(handle.clone()),
                _ => None,
            })
            .collect();
        handles.sort_by(|a, b| a.db_path.cmp(&b.db_path));
        handles
    }

    /// Stop one graph server this process owns and forget it.
    pub fn shutdown_graph(&self, db_path: &str) -> Result<(), String> {
        let key = canonical_db_path(db_path);
        let handle = {
            let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
            match state.slots.remove(&key) {
                Some(Slot::Ready(handle)) => handle,
                _ => return Err(format!("no graph '{key}' is open in this Brocart process")),
            }
        };
        if handle.owned {
            let _ = admin_shutdown(&handle);
        }
        embedding::release_pins(&handle.pins);
        self.join_threads(&key);
        Ok(())
    }

    /// Stop every owned graph server and wait briefly for its cleanup.
    pub fn shutdown_all(&self) {
        let handles: Vec<GraphHandle> = {
            let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
            state
                .slots
                .drain()
                .filter_map(|(_, slot)| match slot {
                    Slot::Ready(handle) => Some(handle),
                    _ => None,
                })
                .collect()
        };
        for handle in &handles {
            if handle.owned {
                let _ = admin_shutdown(handle);
            }
            embedding::release_pins(&handle.pins);
        }
        let threads: Vec<JoinHandle<()>> =
            self.threads.lock().unwrap_or_else(|err| err.into_inner()).drain().flat_map(|(_, h)| h).collect();
        join_briefly(threads);
    }

    fn start_graph(&self, key: &str, options: &GraphOptions) -> StartResult {
        // Another process (okf serve, another Brocart) may already own it.
        if let Some(url) = blocking::discover(key, Duration::from_secs(2)) {
            return Ok((self.existing_handle(key, options, url), None));
        }
        let lanes = acquire_lanes(options).map_err(|message| (message, None))?;
        let settings = match build_graph_settings(key, options, &lanes) {
            Ok(settings) => settings,
            Err(message) => {
                embedding::release_pins(&lanes.pins);
                return Err((message, None));
            }
        };
        let mut pins = PinGuard::new(lanes.pins);
        let serve_options = ServeOptions {
            listen: "127.0.0.1:0".into(),
            auth: true,
            allow_remote: false,
            idle_exit: (!self.idle_exit.is_zero()).then_some(self.idle_exit),
            // okfgraph 0.21.2 (rev a70c1569) only has `ServerMode::Full` and
            // `ServerMode::Session`; knowledge ops require `Full`. Session-only
            // ops are rejected at `brocart.op` in `src/rpc.rs`.
            mode: ServerMode::Full,
        };
        let (exit_tx, exit_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name(format!("brocart-graph-{}", short_name(key)))
            .spawn(move || {
                if settings.extension_dir.is_none() {
                    install_extensions_once();
                }
                let result = okfgraph::server::serve_with(&settings, &serve_options)
                    .map(|_| ())
                    .map_err(|err| format!("{}: {}", err.code, err.message));
                let _ = exit_tx.send(result);
            })
            .map_err(|err| (format!("cannot start the graph server thread: {err}"), None))?;
        let raw_pins = pins.take();
        self.wait_for_graph_ready(key, options, thread, exit_rx, raw_pins)
    }

    fn wait_for_graph_ready(
        &self,
        key: &str,
        options: &GraphOptions,
        thread: JoinHandle<()>,
        exit_rx: std::sync::mpsc::Receiver<Result<(), String>>,
        pins: Vec<embedding::ViewPin>,
    ) -> StartResult {
        let mut pins = PinGuard::new(pins);
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(url) = blocking::discover(key, Duration::from_millis(500)) {
                let mut handle = self.existing_handle(key, options, url);
                handle.owned = true;
                handle.pins = pins.take();
                return Ok((handle, Some(thread)));
            }
            match exit_rx.try_recv() {
                Ok(Err(message)) => {
                    let _ = thread.join();
                    drop(pins);
                    // A concurrent owner may have won the database lock; attach
                    // to it when it is healthy.
                    if let Some(url) = blocking::discover(key, Duration::from_secs(1)) {
                        return Ok((self.existing_handle(key, options, url), None));
                    }
                    return Err((format!("cannot serve knowledge graph '{key}': {message}"), None));
                }
                Ok(Ok(())) => {
                    let _ = thread.join();
                    return Err((
                        format!(
                            "the graph server for '{key}' stopped before publishing its discovery record"
                        ),
                        None,
                    ));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err((
                        format!("the graph server thread for '{key}' ended unexpectedly"),
                        Some(thread),
                    ));
                }
            }
            if Instant::now() >= deadline {
                // The server may have published its record between polls; if
                // so, stop it before giving up.
                if let Some(url) = blocking::discover(key, Duration::from_secs(1)) {
                    let _ = admin_shutdown_url(&url, key, None);
                }
                let orphan = if thread.is_finished() {
                    let _ = thread.join();
                    None
                } else {
                    // Track the timed-out spawn thread so shutdown joins it.
                    Some(thread)
                };
                return Err((
                    format!(
                        "timed out after {}s waiting for the graph server for '{key}' to answer",
                        START_TIMEOUT.as_secs()
                    ),
                    orphan,
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn existing_handle(&self, key: &str, options: &GraphOptions, url: String) -> GraphHandle {
        let mut handle = GraphHandle {
            db_path: key.to_string(),
            url,
            bundle_root: options.bundle_root.clone(),
            model_id: options.model_id.clone(),
            embedding_dim: options.embedding_dim,
            lane: "B".to_string(),
            space: None,
            pid: None,
            owned: false,
            pins: Vec::new(),
        };
        if let Ok(client) = OpHttpClient::with_timeout(&handle.url, Duration::from_secs(5)) {
            let client = client.with_token(okfgraph::client::token_for(key));
            if let Ok(health) = client.health() {
                handle.pid = health.get("pid").and_then(Value::as_u64).map(|pid| pid as u32);
                handle.space = health
                    .get("pins")
                    .and_then(|pins| pins.get("embed"))
                    .and_then(|embed| embed.get("db_pin"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
        handle
    }
}

/// Describe how *options* disagree with an already-open graph, or `None`.
fn options_mismatch(handle: &GraphHandle, options: &GraphOptions) -> Option<String> {
    let requested_root = options.bundle_root.as_deref().map(str::trim).filter(|root| !root.is_empty());
    let open_root = handle.bundle_root.as_deref().map(str::trim).filter(|root| !root.is_empty());
    // An omitted requested bundle root identifies the graph by db_path and
    // inherits the open owner's root; an explicit different root is refused.
    if handle.model_id != options.model_id
        || handle.embedding_dim != options.embedding_dim
        || requested_root.is_some_and(|root| open_root != Some(root))
    {
        return Some(format!(
            "model_id {:?}, embedding_dim {}, bundle_root {:?} (requested model_id {:?}, \
             embedding_dim {}, bundle_root {:?}); close it first",
            handle.model_id,
            handle.embedding_dim,
            open_root,
            options.model_id,
            options.embedding_dim,
            requested_root
        ));
    }
    None
}

/// Releases embroider view pins automatically unless disarmed via [`take`].
struct PinGuard {
    pins: Vec<embedding::ViewPin>,
}

impl PinGuard {
    fn new(pins: Vec<embedding::ViewPin>) -> Self {
        Self { pins }
    }

    fn take(&mut self) -> Vec<embedding::ViewPin> {
        std::mem::take(&mut self.pins)
    }
}

impl Drop for PinGuard {
    fn drop(&mut self) {
        if !self.pins.is_empty() {
            embedding::release_pins(&self.pins);
        }
    }
}

struct PinnedLanes {
    text_endpoint: String,
    image_model_id: String,
    image_endpoint: Option<String>,
    rerank_model_id: String,
    rerank_endpoint: Option<String>,
    pins: Vec<embedding::ViewPin>,
}

fn acquire_optional_lane(
    host_url: &str,
    lane: &str,
    model_id: &str,
    dim: Option<i64>,
    pins: &mut Vec<embedding::ViewPin>,
) -> Result<Option<String>, String> {
    // Only a host that genuinely lacks the model (400/404) leaves an optional
    // lane disabled (`"none"`). HTTP 5xx, auth failures and transport errors
    // fail graph open instead of being swallowed.
    match embedding::acquire_view(host_url, model_id, dim) {
        Ok(pin) => {
            let endpoint = pin.endpoint().to_string();
            pins.push(pin);
            Ok(Some(endpoint))
        }
        Err(embedding::ViewError::Unavailable(_)) => Ok(None),
        Err(err) => Err(format!("embroider {lane} lane for {model_id} failed: {err}")),
    }
}

fn acquire_lanes(options: &GraphOptions) -> Result<PinnedLanes, String> {
    let host_url = embedding::ensure_host()?;
    let text_pin = embedding::acquire_view(&host_url, &options.model_id, Some(options.embedding_dim))
        .map_err(|err| {
            format!(
                "embroider at {host_url} cannot serve {} at {} dims: {err}. Start embroider \
                 without an admin token, or load {} on it first.",
                options.model_id, options.embedding_dim, options.model_id
            )
        })?;
    let text_endpoint = text_pin.endpoint().to_string();
    let mut pins = PinGuard::new(vec![text_pin]);
    let image_model_id = okfgraph::embed::default_image_model_id(&options.model_id);
    let rerank_model_id = Settings::default().rerank_model_id;
    let image_endpoint = acquire_optional_lane(
        &host_url,
        "image",
        &image_model_id,
        Some(options.embedding_dim),
        &mut pins.pins,
    )?;
    let rerank_endpoint = acquire_optional_lane(&host_url, "rerank", &rerank_model_id, None, &mut pins.pins)?;
    Ok(PinnedLanes {
        text_endpoint,
        image_model_id,
        image_endpoint,
        rerank_model_id,
        rerank_endpoint,
        pins: pins.take(),
    })
}

fn build_graph_settings(key: &str, options: &GraphOptions, lanes: &PinnedLanes) -> Result<Settings, String> {
    let mut map = Map::new();
    map.insert("db_path".into(), json!(key));
    if let Some(bundle) = options.bundle_root.as_deref().filter(|root| !root.trim().is_empty()) {
        map.insert("bundle_root".into(), json!(bundle));
    }
    map.insert("model_id".into(), json!(options.model_id));
    map.insert("embedding_dim".into(), json!(options.embedding_dim));
    map.insert("image_model_id".into(), json!(lanes.image_model_id));
    map.insert("rerank_model_id".into(), json!(lanes.rerank_model_id));
    let base = Settings::from_map(&map).map_err(|err| format!("graph settings refused: {}", err.message))?;
    let settings = embedding::apply_settings(
        &base,
        &lanes.text_endpoint,
        lanes.image_endpoint.as_deref(),
        lanes.rerank_endpoint.as_deref(),
    )?;
    let (errors, _warnings) = settings.checks();
    if !errors.is_empty() {
        return Err(format!("graph settings refused: {}", errors.join("; ")));
    }
    Ok(settings)
}

/// The process-wide graph manager.
static MANAGER: OnceLock<GraphManager> = OnceLock::new();

pub fn manager() -> &'static GraphManager {
    MANAGER.get_or_init(|| GraphManager::new(DEFAULT_IDLE_EXIT))
}

/// Install the process-wide idle-exit setting before the first graph opens.
pub fn init(idle_exit: Duration) {
    let _ = MANAGER.set(GraphManager::new(idle_exit));
}

/// Call one op on an already-resolved handle.
///
/// OKFgraph's Router embeds text queries, reranks and encodes images over the
/// per-graph HTTP lanes selected by [`embedding::apply_settings`], so callers
/// pass the op's own parameters and never supply a `query_vector`.
///
/// OKFgraph ops that run as background jobs and can be cancelled.
const JOB_OPS: &[&str] =
    &["reembed", "import_files", "import_bundle", "sync", "produce", "reindex", "export_bundle"];

pub fn call_handle_cancellable(
    handle: &GraphHandle,
    op: &str,
    params: &Map<String, Value>,
    cancel: Option<&AtomicBool>,
) -> Result<Value, String> {
    let client = OpHttpClient::with_timeout(&handle.url, OP_TIMEOUT)
        .map_err(|err| format!("graph client: {}", err.message))?
        .with_token(okfgraph::client::token_for(&handle.db_path));
    if let Some(cancel) = cancel {
        if cancel.load(Ordering::Acquire) {
            return Err(format!("{op} was cancelled before it started"));
        }
        if JOB_OPS.contains(&op) {
            return call_job(&client, op, params, cancel);
        }
    }
    client.call(op, params).map_err(|err| format_error(&err))
}

/// Parse an optional `embedding_dim` control field (integer or decimal integer
/// string). Absent or `null` keeps the default; anything else is refused.
pub(crate) fn parse_embedding_dim(value: Option<&Value>) -> Result<Option<i64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_i64()
            .map(Some)
            .ok_or_else(|| format!("invalid embedding_dim {number}: must be an integer")),
        Some(Value::String(text)) => text
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| format!("invalid embedding_dim {text:?}: must be an integer")),
        Some(other) => Err(format!("invalid embedding_dim {other}: must be an integer")),
    }
}

fn call_job(
    client: &OpHttpClient,
    op: &str,
    params: &Map<String, Value>,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    call_job_with_timeout(client, op, params, cancel, OP_TIMEOUT)
}

fn call_job_with_timeout(
    client: &OpHttpClient,
    op: &str,
    params: &Map<String, Value>,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    let submitted = client
        .request("POST", &format!("/jobs/{op}"), Some(Value::Object(params.clone())))
        .map_err(|err| format_error(&err))?;
    let job_id = submitted
        .get("job")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{op} job submission answered without a job id"))?
        .to_string();
    let mut cancel_sent = false;
    loop {
        if Instant::now() >= deadline {
            if !cancel_sent {
                let _ = client.request("POST", &format!("/jobs/{job_id}/cancel"), None);
            }
            return Err(format!("{op} job {job_id} timed out after {timeout:?}"));
        }
        if cancel.load(Ordering::Acquire) && !cancel_sent {
            let _ = client.request("POST", &format!("/jobs/{job_id}/cancel"), None);
            cancel_sent = true;
        }
        let view =
            client.request("GET", &format!("/jobs/{job_id}"), None).map_err(|err| format_error(&err))?;
        let status = view.get("status").and_then(Value::as_str).unwrap_or("");
        match status {
            "done" => return Ok(view.get("result").cloned().unwrap_or(Value::Null)),
            "cancelled" => return Err(format!("{op} was cancelled")),
            "failed" => {
                let error = view.get("error").cloned().unwrap_or(Value::Null);
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| error.to_string());
                let code = error.get("code").and_then(Value::as_str).unwrap_or("FAILED");
                return Err(format!("{code}: {message}"));
            }
            "queued" | "running" | "cancelling" => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(remaining.min(Duration::from_millis(50)));
            }
            other => return Err(format!("{op} job {job_id} reported unknown status {other:?}")),
        }
    }
}

/// `GET /health` on an already-resolved graph owner.
pub fn health(handle: &GraphHandle) -> Result<Value, String> {
    let client = OpHttpClient::with_timeout(&handle.url, Duration::from_secs(10))
        .map_err(|err| format!("graph client: {}", err.message))?
        .with_token(okfgraph::client::token_for(&handle.db_path));
    client.health().map_err(|err| format_error(&err))
}

/// Format an `OkfError` with its code, remedy and fields.
pub fn format_error(err: &okfgraph::error::OkfError) -> String {
    let mut text = format!("{}: {}", err.code, err.message);
    if let Some(remedy) = &err.remedy {
        text.push_str(&format!(" ({remedy})"));
    }
    text
}

fn admin_shutdown(handle: &GraphHandle) -> Result<(), String> {
    admin_shutdown_url(&handle.url, &handle.db_path, None)
}

fn admin_shutdown_url(url: &str, db_path: &str, token: Option<String>) -> Result<(), String> {
    let client = OpHttpClient::with_timeout(url, Duration::from_secs(5)).map_err(|err| err.message)?;
    let client = client.with_token(token.or_else(|| okfgraph::client::token_for(db_path)));
    client.request("POST", "/admin/shutdown", Some(json!({}))).map(|_| ()).map_err(|err| err.message)
}

fn join_briefly(threads: Vec<JoinHandle<()>>) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && threads.iter().any(|thread| !thread.is_finished()) {
        std::thread::sleep(Duration::from_millis(20));
    }
    for thread in threads {
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// Install Ladybug's extensions into the user's shared cache, one process at a
/// time and once per process.
///
/// Ladybug's installer races on a cold cache: Windows refuses to replace an
/// extension that another process has loaded, and the loser fails its op with
/// "not within the allowed list of files to be removed". OKFgraph serializes
/// installs within one process only, so the file lock covers the others.
///
/// Failures are left to the graph itself, which reports them in context; the
/// next graph tries again.
fn install_extensions_once() {
    static INSTALLED: Mutex<bool> = Mutex::new(false);
    let mut installed = INSTALLED.lock().unwrap_or_else(|err| err.into_inner());
    if *installed {
        return;
    }
    // Beside the cache it guards; Ladybug resolves `~` from the same variable.
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let _lock = home.and_then(|home| {
        let dir = Path::new(&home).join(".lbdb");
        std::fs::create_dir_all(&dir).ok()?;
        let file = std::fs::File::create(dir.join("brocart-extensions.lock")).ok()?;
        // Released when the file closes, also if the process dies.
        file.lock().ok()?;
        Some(file)
    });
    let scratch = Settings { db_path: ":memory:".to_string(), ..Settings::default() };
    // Reading the index list loads both extensions, installing missing ones.
    *installed = Store::open_or_create(&scratch).is_ok_and(|store| store.index_inventory().is_ok());
}

/// `path` made absolute and canonical, without Windows' `\\?\` prefix.
///
/// Graphs are keyed by this string, so a database that does not exist yet must
/// get the same answer as after its creation, also below a symlinked directory
/// (macOS' `/var` is `/private/var`) or a Windows 8.3 short name.
pub fn canonical_db_path(path: &str) -> String {
    if path.trim().is_empty() {
        return String::new();
    }
    let expanded = expand_home(path.trim());
    let absolute = std::path::absolute(&expanded).unwrap_or_else(|_| std::path::PathBuf::from(&expanded));
    let full = canonicalize_existing(&absolute);
    let text = full.to_string_lossy().into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => text,
    }
}

/// Canonicalize the longest existing prefix of `path` and keep the rest as is.
fn canonicalize_existing(path: &Path) -> std::path::PathBuf {
    for prefix in path.ancestors() {
        let Ok(real) = std::fs::canonicalize(prefix) else { continue };
        return match path.strip_prefix(prefix) {
            // Joining an empty rest would append a separator.
            Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
            _ => real,
        };
    }
    path.to_path_buf()
}

/// Expand a leading `~` to the user's home directory.
pub fn expand_home(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        if let Some(home) = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        {
            let home = std::path::PathBuf::from(home);
            let rest = trimmed.trim_start_matches('~').trim_start_matches(['/', '\\']);
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    trimmed.to_string()
}

fn short_name(key: &str) -> String {
    Path::new(key).file_name().and_then(|name| name.to_str()).unwrap_or("graph").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_options_default_and_validate_the_ladder() {
        let options = GraphOptions::new("g.db");
        assert_eq!(options.model_id, DEFAULT_MODEL_ID);
        assert_eq!(options.embedding_dim, 512);
        let adjusted = options.embedding_dim(768).expect("768 is on the ladder").model_id("other/model");
        assert_eq!(adjusted.embedding_dim, 768);
        assert_eq!(adjusted.model_id, "other/model");
        let unchanged = adjusted.model_id("  ");
        assert_eq!(unchanged.embedding_dim, 768);
        assert_eq!(unchanged.model_id, "other/model");
        // Invalid widths are refused instead of silently clamped to 512.
        assert!(GraphOptions::new("g.db").embedding_dim(1).is_err());
        assert!(GraphOptions::new("g.db").embedding_dim(16).is_err());
        assert!(GraphOptions::new("g.db").embedding_dim(2048).is_err());
    }

    #[test]
    fn an_open_graph_rejects_mismatched_options() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("g.db");
        std::fs::write(&db, b"").unwrap();
        let manager = GraphManager::new(Duration::ZERO);
        let open = GraphHandle {
            db_path: canonical_db_path(db.to_str().unwrap()),
            url: "http://127.0.0.1:1".to_string(),
            bundle_root: None,
            model_id: "a/b".to_string(),
            embedding_dim: 512,
            lane: "B".to_string(),
            space: None,
            pid: None,
            owned: false,
            pins: Vec::new(),
        };
        let requested = GraphOptions::new(db.to_string_lossy()).model_id("c/d");
        let mismatch = options_mismatch(&open, &requested).expect("model mismatch");
        assert!(mismatch.contains("a/b") && mismatch.contains("c/d"), "{mismatch}");
        let same = GraphOptions::new(db.to_string_lossy()).model_id("a/b").embedding_dim(512).expect("512");
        assert!(options_mismatch(&open, &same).is_none());
        // A Ready slot with mismatched options is rejected through ensure().
        manager.state.lock().unwrap().slots.insert(open.db_path.clone(), Slot::Ready(open));
        let err = manager.ensure(requested, false).expect_err("mismatch refused");
        assert!(err.contains("already open"), "{err}");
    }

    #[test]
    fn a_failed_start_is_reported_to_waiters_without_restarting() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("g.db");
        std::fs::write(&db, b"").unwrap();
        let manager = GraphManager::new(Duration::ZERO);
        let key = canonical_db_path(db.to_str().unwrap());
        manager.state.lock().unwrap().slots.insert(
            key.clone(),
            Slot::Failed { message: "upstream refused".to_string(), at: Instant::now() },
        );
        let err = manager
            .ensure(GraphOptions::new(db.to_string_lossy()), true)
            .expect_err("failure stays cached for its TTL");
        assert_eq!(err, "upstream refused");
        assert!(
            matches!(manager.state.lock().unwrap().slots.get(&key), Some(Slot::Failed { .. })),
            "the failure entry is kept inside the TTL"
        );
    }

    #[test]
    fn canonical_db_path_expands_and_makes_absolute() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("g.db");
        std::fs::write(&db, b"").unwrap();
        let got = canonical_db_path(db.to_str().unwrap());
        assert!(!got.starts_with(r"\\?\"), "{got}");
        assert!(Path::new(&got).is_absolute());
        assert_eq!(canonical_db_path("  "), "");
    }

    #[test]
    fn canonical_db_path_is_the_same_before_and_after_creation() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        #[cfg(unix)]
        let parent = {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            link
        };
        #[cfg(not(unix))]
        let parent = real.clone();
        let db = parent.join("new").join("g.db");
        let before = canonical_db_path(db.to_str().unwrap());
        std::fs::create_dir(parent.join("new")).unwrap();
        std::fs::write(&db, b"").unwrap();
        assert_eq!(before, canonical_db_path(db.to_str().unwrap()));
        assert_eq!(before, canonical_db_path(real.join("new").join("g.db").to_str().unwrap()));
    }

    #[test]
    fn a_missing_graph_is_refused_when_create_is_false() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.db");
        let manager = GraphManager::new(Duration::ZERO);
        let err = manager
            .ensure(GraphOptions::new(missing.to_string_lossy()), false)
            .expect_err("missing graph refused");
        assert!(err.contains("does not exist"), "{err}");
    }

    fn spawn_job_stub(poll_status: &'static str) -> (String, std::sync::Arc<AtomicBool>, JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind stub");
        let addr = listener.local_addr().expect("local addr");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stop_thread = std::sync::Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stop_thread.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if first_line.starts_with("POST /jobs/reembed ") {
                    json!({"ok": true, "op": "job", "data": {"job": "j1", "status": "queued", "op": "reembed"}})
                } else if first_line.starts_with("POST /jobs/j1/cancel ") {
                    json!({"ok": true, "op": "cancel", "data": {"id": "j1", "status": "cancelling"}})
                } else {
                    json!({"ok": true, "op": "job", "data": {"id": "j1", "status": poll_status}})
                };
                let payload = body.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (format!("http://{addr}"), stop, thread)
    }

    #[test]
    fn call_job_times_out_and_rejects_unknown_status() {
        let (url, stop, thread) = spawn_job_stub("running");
        let client = OpHttpClient::with_timeout(&url, Duration::from_secs(2)).expect("client");
        let cancel = AtomicBool::new(false);
        let err = call_job_with_timeout(&client, "reembed", &Map::new(), &cancel, Duration::from_millis(120))
            .expect_err("stuck running job must time out");
        assert!(err.contains("timed out"), "{err}");
        stop.store(true, Ordering::Release);
        let _ = thread.join();

        let (url, stop, thread) = spawn_job_stub("mystery");
        let client = OpHttpClient::with_timeout(&url, Duration::from_secs(2)).expect("client");
        let err = call_job_with_timeout(&client, "reembed", &Map::new(), &cancel, Duration::from_secs(5))
            .expect_err("unknown status must fail immediately");
        assert!(err.contains("unknown status") && err.contains("mystery"), "{err}");
        stop.store(true, Ordering::Release);
        let _ = thread.join();
    }
}
