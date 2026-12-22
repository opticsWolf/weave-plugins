// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The one seam between Brocart and the embedding backend (D11, D12, §10.8).
//!
//! Brocart never links ONNX Runtime. It finds or starts the shared
//! `opticswolf/embroider` host through `plugin-common` discovery, pins a view
//! at the graph's model and width (`POST /admin/load`), and configures the
//! graph's `okf serve`-equivalent server with that scoped text endpoint
//! through OKFgraph's typed `embed::http` selection (`HttpBackend` /
//! `HttpEndpoint`). Embeddings go over embroider's HTTP wire; the
//! `http-embed` feature links no `ort`.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::PathBuf;
use std::process::{ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use okfgraph::embed::http::{HttpBackend, HttpEndpoint};
use okfgraph::settings::Settings;
use plugin_common::discovery;
use serde_json::{json, Value};

use crate::http;

/// Discovery record name for the shared inference host.
pub const EMBROIDER_SERVICE: &str = "embroider";

/// Plugin id whose installed directory carries the embroider binary.
pub const EMBROIDER_PLUGIN: &str = "opticswolf/embroider";

/// Environment variable naming an explicit embroider binary (tests, dev
/// builds).
pub const EMBROIDER_BIN_ENV: &str = "BROCART_EMBROIDER";

const ADMIN_TIMEOUT: Duration = Duration::from_secs(30);
const STDERR_TAIL_BYTES: usize = 4096;

/// Bounded capture of a spawned embroider child's stderr.
///
/// The background reader drains the pipe continuously until EOF so the child
/// can never block on a full OS pipe buffer; once this guard drops, it stops
/// retaining bytes while continuing to drain.
struct StderrTail {
    bytes: Arc<Mutex<VecDeque<u8>>>,
    retain: Arc<AtomicBool>,
}

impl StderrTail {
    fn new() -> Self {
        Self { bytes: Arc::new(Mutex::new(VecDeque::new())), retain: Arc::new(AtomicBool::new(true)) }
    }

    fn attach(&self, mut stderr: ChildStderr) {
        let bytes = Arc::clone(&self.bytes);
        let retain = Arc::clone(&self.retain);
        let _ = std::thread::Builder::new().name("brocart-embroider-stderr".to_string()).spawn(move || {
            let mut buf = [0u8; 1024];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if retain.load(Ordering::Relaxed) {
                            let mut tail = bytes.lock().unwrap_or_else(|err| err.into_inner());
                            push_tail(&mut tail, &buf[..n], STDERR_TAIL_BYTES);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        });
    }

    fn text(&self) -> String {
        let guard = self.bytes.lock().unwrap_or_else(|err| err.into_inner());
        let collected: Vec<u8> = guard.iter().copied().collect();
        String::from_utf8_lossy(&collected).trim().to_string()
    }
}

impl Drop for StderrTail {
    fn drop(&mut self) {
        self.retain.store(false, Ordering::Relaxed);
    }
}

fn push_tail(tail: &mut VecDeque<u8>, chunk: &[u8], cap: usize) {
    if chunk.len() >= cap {
        tail.clear();
        tail.extend(&chunk[chunk.len() - cap..]);
        return;
    }
    let overflow = (tail.len() + chunk.len()).saturating_sub(cap);
    for _ in 0..overflow {
        tail.pop_front();
    }
    tail.extend(chunk);
}

/// Why a view could not be acquired.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewError {
    /// The host answered that it does not serve this model/width (HTTP 400 or
    /// 404): an optional lane may be left unconfigured.
    Unavailable(String),
    /// A transport error, server error or protocol failure (never silently
    /// swallowed into another lane).
    Failed(String),
}

impl ViewError {
    pub fn message(&self) -> &str {
        match self {
            ViewError::Unavailable(message) | ViewError::Failed(message) => message,
        }
    }
}

impl std::fmt::Display for ViewError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

/// Find the running embroider host, or start one through plugin-common
/// discovery. Returns the host's base URL (no trailing slash).
pub fn ensure_host() -> Result<String, String> {
    if let Some(record) = discovery::find_running(EMBROIDER_SERVICE) {
        note_host(&record);
        return Ok(record.url.trim_end_matches('/').to_string());
    }
    let binary = find_binary().ok_or_else(missing_host_message)?;
    let stderr_tail = StderrTail::new();
    let record = discovery::connect_or_spawn(EMBROIDER_SERVICE, || {
        let mut command = Command::new(&binary);
        command
            .args(["--reuse", "--listen", "127.0.0.1:0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|err| format!("cannot start embroider at {}: {err}", binary.display()))?;
        if let Some(stderr) = child.stderr.take() {
            stderr_tail.attach(stderr);
        }
        Ok(())
    })
    .map_err(|err| {
        let tail = stderr_tail.text();
        if tail.is_empty() {
            err
        } else {
            format!("{err}\nembroider stderr (tail):\n{tail}")
        }
    })?;
    note_host(&record);
    Ok(record.url.trim_end_matches('/').to_string())
}

type ViewKey = (String, String, Option<i64>);

/// A view lease held by one open graph. Dropping the graph releases it via
/// [`release_pins`], which calls `/admin/unload` once the last reference goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewPin {
    key: ViewKey,
    endpoint: String,
}

impl ViewPin {
    /// The scoped `/v1` endpoint for this pinned view.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

#[derive(Clone, Debug)]
struct CachedView {
    endpoint: String,
    handle_id: Option<String>,
    refs: usize,
}

type ViewCache = Mutex<HashMap<ViewKey, CachedView>>;

fn cache() -> &'static ViewCache {
    static CACHE: OnceLock<ViewCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Serialises `/admin/load` so two graphs opening at once for the same
/// `(host, model, width)` cannot each call load and leak a host-side reference.
fn load_lock() -> &'static Mutex<()> {
    static LOAD: Mutex<()> = Mutex::new(());
    &LOAD
}

#[cfg(test)]
fn cached_len() -> usize {
    cache().lock().unwrap_or_else(|err| err.into_inner()).len()
}

/// Invalidate every cached endpoint (called when the discovered host identity changes).
pub fn invalidate_cache() {
    cache().lock().unwrap_or_else(|err| err.into_inner()).clear();
}

type HostIdentity = (String, u32, u64);

fn last_host() -> &'static Mutex<Option<HostIdentity>> {
    static LAST_HOST: OnceLock<Mutex<Option<HostIdentity>>> = OnceLock::new();
    LAST_HOST.get_or_init(|| Mutex::new(None))
}

/// Forget cached endpoints when the discovered host identity changes (a
/// restarted embroider has new views at the same or another address).
fn note_host(record: &discovery::ServiceRecord) {
    let identity = (record.url.clone(), record.pid, record.started_at);
    let mut last = last_host().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(previous) = last.as_ref() {
        if previous != &identity {
            invalidate_cache();
        }
    }
    *last = Some(identity);
}

/// Serialise unit tests that touch the process-global view cache or remembered
/// host identity, and start each with both cleared.
#[cfg(test)]
pub(crate) fn lock_host_cache_for_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|err| err.into_inner());
    invalidate_cache();
    *last_host().lock().unwrap_or_else(|err| err.into_inner()) = None;
    guard
}

/// Acquire (load or pin) the scoped view for `model_id` (and optional width).
///
/// Each open graph holds one reference per lane; the underlying `/admin/load`
/// runs only when the first graph asks for that key and `/admin/unload` runs
/// when the last graph releases it.
pub fn acquire_view(host_url: &str, model_id: &str, dim: Option<i64>) -> Result<ViewPin, ViewError> {
    let host = host_url.trim_end_matches('/').to_string();
    let key: ViewKey = (host.clone(), model_id.to_string(), dim);
    let _loading = load_lock().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(cached) = cache().lock().unwrap_or_else(|err| err.into_inner()).get_mut(&key) {
        cached.refs += 1;
        return Ok(ViewPin { key, endpoint: cached.endpoint.clone() });
    }
    let mut request = json!({"model_id": model_id});
    if let Some(dim) = dim {
        request["dim"] = json!(dim);
    }
    let answer = match http::post(&format!("{host}/admin/load"), &request, ADMIN_TIMEOUT) {
        Ok(answer) => answer,
        Err(err) => {
            return Err(ViewError::Failed(format!("POST {host}/admin/load failed: {err}")));
        }
    };
    match answer.status {
        200 => {}
        400 | 404 => {
            return Err(ViewError::Unavailable(format!(
                "POST {host}/admin/load answered {}: {}",
                answer.status, answer.body
            )))
        }
        status => {
            return Err(ViewError::Failed(format!(
                "POST {host}/admin/load answered {status}: {}",
                answer.body
            )))
        }
    }
    let value = answer
        .json()
        .map_err(|err| ViewError::Failed(format!("POST {host}/admin/load answered invalid JSON: {err}")))?;
    let endpoint = value
        .get("endpoint")
        .and_then(Value::as_str)
        .filter(|endpoint| !endpoint.is_empty())
        .ok_or_else(|| ViewError::Failed(format!("POST {host}/admin/load answered 200 without an endpoint")))?
        .to_string();
    let handle_id = value.get("handle_id").and_then(Value::as_str).map(str::to_string);
    let mut guard = cache().lock().unwrap_or_else(|err| err.into_inner());
    let entry = guard.entry(key.clone()).or_insert_with(|| CachedView {
        endpoint: endpoint.clone(),
        handle_id,
        refs: 0,
    });
    entry.refs += 1;
    Ok(ViewPin { key, endpoint: entry.endpoint.clone() })
}

/// Release every pin held by a closing graph; the last reference to a key
/// calls `POST /admin/unload` on the host.
pub fn release_pins(pins: &[ViewPin]) {
    for pin in pins {
        release_pin(&pin.key);
    }
}

fn release_pin(key: &ViewKey) {
    let (host, model_id, dim, handle_id) = {
        let mut guard = cache().lock().unwrap_or_else(|err| err.into_inner());
        let Some(entry) = guard.get_mut(key) else {
            return;
        };
        if entry.refs > 1 {
            entry.refs -= 1;
            return;
        }
        let handle_id = entry.handle_id.clone();
        guard.remove(key);
        (key.0.clone(), key.1.clone(), key.2, handle_id)
    };
    let body = match handle_id {
        Some(handle_id) => json!({"handle_id": handle_id}),
        None => {
            let mut body = json!({"model_id": model_id});
            if let Some(dim) = dim {
                body["dim"] = json!(dim);
            }
            body
        }
    };
    if let Err(err) = http::post(&format!("{host}/admin/unload"), &body, ADMIN_TIMEOUT) {
        eprintln!("brocart: cannot unload embroider view at {host}: {err}");
    }
}

/// Configure one graph's settings to send its text, image and rerank lanes
/// through their scoped embroider endpoints. Omitted optional lanes are
/// disabled explicitly (`"none"`); the base settings object is not mutated.
pub fn apply_settings(
    base: &Settings,
    text: &str,
    image: Option<&str>,
    rerank: Option<&str>,
) -> Result<Settings, String> {
    let mut backend = HttpBackend::new(HttpEndpoint::new(text));
    if let Some(image) = image {
        backend = backend.with_image(HttpEndpoint::new(image));
    }
    if let Some(rerank) = rerank {
        backend = backend.with_rerank(HttpEndpoint::new(rerank));
    }
    backend.apply(base).map_err(|err| format!("graph settings refused: {}", err.message))
}

/// Where the embroider binary is, in order: `BROCART_EMBROIDER`, the installed
/// plugin set (`$WEAVE_USER_PLUGIN_DIR` or `~/.weave/plugins`, plus
/// `opticswolf/embroider/bin/embroider`), next to this binary, then `PATH`.
pub fn find_binary() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "embroider.exe" } else { "embroider" };
    if let Some(raw) = std::env::var_os(EMBROIDER_BIN_ENV).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(raw);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(install) = plugin_common::user_plugin_dir(EMBROIDER_PLUGIN) {
        let installed = install.join("bin").join(exe);
        if installed.is_file() {
            return Some(installed);
        }
    }
    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let beside = dir.join(exe);
            if beside.is_file() {
                return Some(beside);
            }
        }
    }
    find_on_path(exe)
}

fn find_on_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn missing_host_message() -> String {
    format!(
        "embroider is not running and no embroider binary was found. Install the {EMBROIDER_PLUGIN} \
         plugin, put `embroider` on PATH or beside brocart, or set {EMBROIDER_BIN_ENV} to its path."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_settings_selects_the_http_lanes_per_graph() {
        let base = Settings::default();
        let configured = apply_settings(
            &base,
            "http://127.0.0.1:9/views/text/v1",
            Some("http://127.0.0.1:9/views/image/v1"),
            Some("http://127.0.0.1:9/views/rerank/v1"),
        )
        .unwrap();
        assert_eq!(configured.backend, "external");
        assert_eq!(configured.endpoint_url, "http://127.0.0.1:9/views/text/v1");
        assert_eq!(configured.embed_identity, "auto");
        assert_eq!(configured.image_backend, "external");
        assert_eq!(configured.image_endpoint_url, "http://127.0.0.1:9/views/image/v1");
        assert_eq!(configured.rerank_backend, "external");
        assert_eq!(configured.rerank_endpoint_url, "http://127.0.0.1:9/views/rerank/v1");
        assert_eq!(base.backend, "embroider", "the base settings are not mutated");
        let err = apply_settings(&base, "not-a-url", None, None).unwrap_err();
        assert!(err.contains("endpoint_url"), "{err}");

        let text_only = apply_settings(&base, "http://127.0.0.1:9/views/text/v1", None, None).unwrap();
        assert_eq!(text_only.image_backend, "none");
        assert_eq!(text_only.rerank_backend, "none");
    }

    #[test]
    fn stderr_tail_keeps_only_the_bounded_suffix() {
        let mut tail = VecDeque::new();
        push_tail(&mut tail, b"abcdef", 4);
        assert_eq!(tail.iter().copied().collect::<Vec<_>>(), b"cdef");
        push_tail(&mut tail, b"gh", 4);
        assert_eq!(tail.iter().copied().collect::<Vec<_>>(), b"efgh");
        push_tail(&mut tail, b"012345", 4);
        assert_eq!(tail.iter().copied().collect::<Vec<_>>(), b"2345");
    }

    #[test]
    fn missing_host_message_names_embroider_and_the_env() {
        let message = missing_host_message();
        assert!(message.contains(EMBROIDER_PLUGIN), "{message}");
        assert!(message.contains(EMBROIDER_BIN_ENV), "{message}");
    }

    #[test]
    fn cached_view_keys_are_refcounted_and_invalidate_clears_them() {
        let _guard = lock_host_cache_for_test();
        // A cached entry can be exercised without a host: the second acquire
        // of a key whose refcount is already positive never calls /admin/load.
        cache().lock().unwrap_or_else(|err| err.into_inner()).insert(
            ("http://127.0.0.1:1".to_string(), "m".to_string(), Some(32)),
            CachedView {
                endpoint: "http://127.0.0.1:1/views/view-1/v1".to_string(),
                handle_id: Some("view-1".to_string()),
                refs: 1,
            },
        );
        let pin = acquire_view("http://127.0.0.1:1", "m", Some(32)).expect("cached hit");
        assert_eq!(pin.endpoint(), "http://127.0.0.1:1/views/view-1/v1");
        assert_eq!(cached_len(), 1);
        invalidate_cache();
        assert_eq!(cached_len(), 0);
    }

    #[test]
    fn transport_errors_do_not_wipe_other_live_pins_and_host_change_clears_them() {
        let _guard = lock_host_cache_for_test();
        let live_key: ViewKey = ("http://127.0.0.1:2".to_string(), "live".to_string(), Some(512));
        let dying_key: ViewKey = ("http://127.0.0.1:1".to_string(), "dying".to_string(), Some(256));
        {
            let mut guard = cache().lock().unwrap_or_else(|err| err.into_inner());
            guard.insert(
                live_key.clone(),
                CachedView {
                    endpoint: "http://127.0.0.1:2/views/live-1/v1".to_string(),
                    handle_id: Some("live-1".to_string()),
                    refs: 1,
                },
            );
            guard.insert(
                dying_key.clone(),
                CachedView {
                    endpoint: "http://127.0.0.1:1/views/dying-1/v1".to_string(),
                    handle_id: Some("dying-1".to_string()),
                    refs: 1,
                },
            );
        }

        // A failed /admin/load must not wipe unrelated live pins.
        let err = acquire_view("http://127.0.0.1:1", "google/embeddinggemma-2", Some(512))
            .expect_err("nothing listens on port 1");
        assert!(matches!(err, ViewError::Failed(_)), "{err:?}");
        assert!(
            cache().lock().unwrap_or_else(|err| err.into_inner()).contains_key(&live_key),
            "load transport error must keep other live pins"
        );

        // A failed /admin/unload removes only the released key and keeps live pins.
        release_pin(&dying_key);
        let guard = cache().lock().unwrap_or_else(|err| err.into_inner());
        assert!(!guard.contains_key(&dying_key));
        assert!(guard.contains_key(&live_key), "unload transport error must keep other live pins");
        drop(guard);

        // A host identity change in note_host() does clear the cache.
        note_host(&discovery::ServiceRecord {
            url: "http://127.0.0.1:2".to_string(),
            pid: 100,
            version: "0.1.0".to_string(),
            engine_version: None,
            ort_version: None,
            started_at: 1,
        });
        assert_eq!(cached_len(), 1, "first host observation keeps existing cache");
        note_host(&discovery::ServiceRecord {
            url: "http://127.0.0.1:2".to_string(),
            pid: 101,
            version: "0.1.0".to_string(),
            engine_version: None,
            ort_version: None,
            started_at: 2,
        });
        assert_eq!(cached_len(), 0, "changed host identity clears cached endpoints");
    }
}
