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
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use okfgraph::client::blocking::{self, OpHttpClient};
use okfgraph::meta::ops::OpClient;
use okfgraph::server::{ServeOptions, ServerMode};
use okfgraph::settings::Settings;
use serde_json::{json, Map, Value};

use crate::embedding;

/// Default embedding model when a graph does not name one.
pub const DEFAULT_MODEL_ID: &str = "google/embeddinggemma-2";

/// Default vector width when a graph does not name one.
pub const DEFAULT_EMBEDDING_DIM: i64 = 512;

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

    pub fn embedding_dim(mut self, dim: i64) -> Self {
        if (32..=1024).contains(&dim) {
            self.embedding_dim = dim;
        }
        self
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
    Failed(String),
}

struct RegistryState {
    slots: HashMap<String, Slot>,
}

/// The process-wide graph registry.
pub struct GraphManager {
    state: Mutex<RegistryState>,
    ready: Condvar,
    threads: Mutex<HashMap<String, JoinHandle<()>>>,
    idle_exit: Duration,
}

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
                    let handle = handle.clone();
                    drop(state);
                    if let Some(url) = blocking::discover(&key, Duration::from_secs(2)) {
                        let mut live = handle;
                        live.url = url;
                        return Ok(live);
                    }
                    // The server exited (idle exit, admin shutdown or crash):
                    // forget it and start a fresh owner on the next pass.
                    let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
                    if matches!(state.slots.get(&key), Some(Slot::Ready(_))) {
                        state.slots.remove(&key);
                    }
                    continue;
                }
                Some(Slot::Starting) => {
                    state = self.ready.wait(state).unwrap_or_else(|err| err.into_inner());
                    drop(state);
                    continue;
                }
                Some(Slot::Failed(message)) => {
                    let message = message.clone();
                    state.slots.remove(&key);
                    return Err(message);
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
                                    .insert(key.clone(), thread);
                            }
                            state.slots.insert(key.clone(), Slot::Ready(handle.clone()));
                            self.ready.notify_all();
                            return Ok(handle);
                        }
                        Err(message) => {
                            state.slots.insert(key.clone(), Slot::Failed(message.clone()));
                            self.ready.notify_all();
                            state.slots.remove(&key);
                            return Err(message);
                        }
                    }
                }
            }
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
        let handle = self.ensure(options, create)?;
        call_handle(&handle, op, params)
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
        if let Some(thread) = self.threads.lock().unwrap_or_else(|err| err.into_inner()).remove(&key) {
            join_briefly(vec![thread]);
        }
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
                    Slot::Ready(handle) if handle.owned => Some(handle),
                    _ => None,
                })
                .collect()
        };
        for handle in handles {
            let _ = admin_shutdown(&handle);
        }
        let threads: Vec<JoinHandle<()>> =
            self.threads.lock().unwrap_or_else(|err| err.into_inner()).drain().map(|(_, h)| h).collect();
        join_briefly(threads);
    }

    fn start_graph(
        &self,
        key: &str,
        options: &GraphOptions,
    ) -> Result<(GraphHandle, Option<JoinHandle<()>>), String> {
        // Another process (okf serve, another Brocart) may already own it.
        if let Some(url) = blocking::discover(key, Duration::from_secs(2)) {
            return Ok((self.existing_handle(key, options, url), None));
        }
        let host_url = embedding::ensure_host()?;
        let text_endpoint =
            embedding::view_endpoint(&host_url, &options.model_id, Some(options.embedding_dim))?;
        let defaults = Settings::default();
        let image_model_id = okfgraph::embed::default_image_model_id(&options.model_id);
        let rerank_model_id = defaults.rerank_model_id.clone();
        // Each HTTP lane reads the first row of GET /v1/models, so image and
        // rerank need their own scoped view. When the host has no such model,
        // point that lane at the text view instead of failing graph open:
        // OKFgraph opens the lane lazily and the first image/rerank call
        // reports CONFIG_INVALID naming the lane and its model.
        let image_endpoint =
            embedding::view_endpoint(&host_url, &image_model_id, Some(options.embedding_dim))
                .unwrap_or_else(|_| text_endpoint.clone());
        let rerank_endpoint = embedding::view_endpoint(&host_url, &rerank_model_id, None)
            .unwrap_or_else(|_| text_endpoint.clone());
        let mut map = Map::new();
        map.insert("db_path".into(), json!(key));
        if let Some(bundle) = options.bundle_root.as_deref().filter(|root| !root.trim().is_empty()) {
            map.insert("bundle_root".into(), json!(bundle));
        }
        map.insert("model_id".into(), json!(options.model_id));
        map.insert("embedding_dim".into(), json!(options.embedding_dim));
        map.insert("image_model_id".into(), json!(image_model_id));
        map.insert("rerank_model_id".into(), json!(rerank_model_id));
        let base =
            Settings::from_map(&map).map_err(|err| format!("graph settings refused: {}", err.message))?;
        let settings = embedding::apply_settings(&base, &text_endpoint, &image_endpoint, &rerank_endpoint)?;
        let (errors, _warnings) = settings.checks();
        if !errors.is_empty() {
            return Err(format!("graph settings refused: {}", errors.join("; ")));
        }
        let serve_options = ServeOptions {
            listen: "127.0.0.1:0".into(),
            auth: true,
            allow_remote: false,
            idle_exit: (!self.idle_exit.is_zero()).then_some(self.idle_exit),
            mode: ServerMode::Full,
        };
        let (exit_tx, exit_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread_key = key.to_string();
        let thread_settings = settings.clone();
        let thread = std::thread::Builder::new()
            .name(format!("brocart-graph-{}", short_name(key)))
            .spawn(move || {
                let result = okfgraph::server::serve_with(&thread_settings, &serve_options)
                    .map(|_| ())
                    .map_err(|err| format!("{}: {}", err.code, err.message));
                let _ = exit_tx.send(result);
            })
            .map_err(|err| format!("cannot start the graph server thread: {err}"))?;

        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Some(url) = blocking::discover(key, Duration::from_millis(500)) {
                let mut handle = self.existing_handle(key, options, url);
                handle.owned = true;
                return Ok((handle, Some(thread)));
            }
            match exit_rx.try_recv() {
                Ok(Err(message)) => {
                    let _ = thread.join();
                    // A concurrent owner may have won the database lock; attach
                    // to it when it is healthy.
                    if let Some(url) = blocking::discover(key, Duration::from_secs(1)) {
                        return Ok((self.existing_handle(key, options, url), None));
                    }
                    return Err(format!("cannot serve knowledge graph '{thread_key}': {message}"));
                }
                Ok(Ok(())) => {
                    let _ = thread.join();
                    return Err(format!(
                        "the graph server for '{thread_key}' stopped before publishing its discovery record"
                    ));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err(format!("the graph server thread for '{thread_key}' ended unexpectedly"));
                }
            }
            if Instant::now() >= deadline {
                // The server may have published its record between polls; if
                // so, stop it before giving up.
                if let Some(url) = blocking::discover(key, Duration::from_secs(1)) {
                    let _ = admin_shutdown_url(&url, key, None);
                }
                return Err(format!(
                    "timed out after {}s waiting for the graph server for '{thread_key}' to answer",
                    START_TIMEOUT.as_secs()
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
pub fn call_handle(handle: &GraphHandle, op: &str, params: &Map<String, Value>) -> Result<Value, String> {
    let client = OpHttpClient::with_timeout(&handle.url, OP_TIMEOUT)
        .map_err(|err| format!("graph client: {}", err.message))?
        .with_token(okfgraph::client::token_for(&handle.db_path));
    client.call(op, params).map_err(|err| format_error(&err))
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

/// `path` made absolute and canonical, without Windows' `\\?\` prefix.
pub fn canonical_db_path(path: &str) -> String {
    if path.trim().is_empty() {
        return String::new();
    }
    let expanded = expand_home(path.trim());
    let full = std::fs::canonicalize(&expanded)
        .or_else(|_| std::path::absolute(&expanded))
        .unwrap_or_else(|_| std::path::PathBuf::from(&expanded));
    let text = full.to_string_lossy().into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest.to_string(),
        _ => text,
    }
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
    fn graph_options_default_and_clamp() {
        let options = GraphOptions::new("g.db");
        assert_eq!(options.model_id, DEFAULT_MODEL_ID);
        assert_eq!(options.embedding_dim, 512);
        let adjusted = options.embedding_dim(768).model_id("other/model");
        assert_eq!(adjusted.embedding_dim, 768);
        assert_eq!(adjusted.model_id, "other/model");
        let unchanged = adjusted.embedding_dim(1).model_id("  ");
        assert_eq!(unchanged.embedding_dim, 768);
        assert_eq!(unchanged.model_id, "other/model");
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
    fn a_missing_graph_is_refused_when_create_is_false() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.db");
        let manager = GraphManager::new(Duration::ZERO);
        let err = manager
            .ensure(GraphOptions::new(missing.to_string_lossy()), false)
            .expect_err("missing graph refused");
        assert!(err.contains("does not exist"), "{err}");
    }
}
