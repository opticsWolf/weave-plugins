//! Test harness: a stub `embroider` host on loopback, the real `brocart`
//! binary spawned as a standalone host or weave-node service child, and a
//! hand-rolled HTTP client on `std::net` so tests add no HTTP dependency.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value as Json};
use tempfile::TempDir;

/// `graph.db` in `dir`, spelled the way brocart reports it: the directory is
/// canonical (macOS' temp dir is a symlink) and has no `\\?\` prefix.
pub fn db_path(dir: &TempDir) -> String {
    let real = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
    let text = real.join("graph.db").to_string_lossy().into_owned();
    text.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(text)
}

/// One view loaded on the stub host: a model, an optional width and its kind.
#[derive(Clone, Debug)]
pub struct StubView {
    pub handle: String,
    pub model_id: String,
    pub dim: Option<i64>,
    pub kind: &'static str,
}

/// What the stub embroider host has been asked for.
#[derive(Default)]
pub struct StubState {
    pub views: Vec<StubView>,
    pub fallback: Option<(String, i64)>,
    pub allowed_models: Option<HashSet<String>>,
    pub next_view: usize,
    pub admin_loads: usize,
    pub admin_unloads: usize,
    pub embed_requests: usize,
    pub image_requests: usize,
    pub rerank_requests: usize,
    pub tokenize_requests: usize,
    pub models_requests: usize,
    pub fail_load: bool,
    pub fail_load_status: u16,
    pub fail_embed: bool,
    pub disallowed_status: u16,
    pub embed_batches: Vec<usize>,
    pub rerank_bodies: Vec<Json>,
}

/// A loopback stand-in for `opticswolf/embroider`'s HTTP wire: `/health`,
/// `/admin/load`, the unscoped `/v1/models`, and per-view `/views/<handle>/v1`
/// routes for text embeddings, image embeddings, rerank and tokenize.
pub struct StubEmbroider {
    pub url: String,
    state: Arc<Mutex<StubState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl StubEmbroider {
    pub fn start() -> StubEmbroider {
        StubEmbroider::start_with("google/embeddinggemma-2", 512, false)
    }

    pub fn start_with(model_id: &str, dim: i64, fail_load: bool) -> StubEmbroider {
        let fail_status = if fail_load { 401 } else { 0 };
        StubEmbroider::start_config(model_id, dim, fail_status, None, 400)
    }

    /// A host that serves only the default text model; image and rerank loads
    /// are refused with HTTP 400 so the optional lanes are disabled.
    pub fn start_text_only() -> StubEmbroider {
        StubEmbroider::start_text_only_with_status(400)
    }

    /// Like [`StubEmbroider::start_text_only`] but missing optional models are
    /// refused with *status* (for example 500 to check it is not swallowed).
    pub fn start_text_only_with_status(status: u16) -> StubEmbroider {
        let allowed = HashSet::from(["google/embeddinggemma-2".to_string()]);
        StubEmbroider::start_config("google/embeddinggemma-2", 512, 0, Some(allowed), status)
    }

    /// A host whose `/admin/load` answers *status* (non-zero fails every load).
    pub fn start_failing_admin(status: u16) -> StubEmbroider {
        StubEmbroider::start_config("google/embeddinggemma-2", 512, status, None, 400)
    }

    fn start_config(
        model_id: &str,
        dim: i64,
        fail_load_status: u16,
        allowed_models: Option<HashSet<String>>,
        disallowed_status: u16,
    ) -> StubEmbroider {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind stub embroider");
        let address = listener.local_addr().expect("stub address");
        listener.set_nonblocking(true).expect("stub nonblocking");
        let url = format!("http://{address}");
        let state = Arc::new(Mutex::new(StubState {
            fallback: Some((model_id.to_string(), dim)),
            fail_load: fail_load_status != 0,
            fail_load_status,
            disallowed_status,
            allowed_models,
            ..StubState::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let thread_url = url.clone();
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                        handle_connection(stream, &thread_url, &thread_state);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        StubEmbroider { url, state, stop, handle: Some(handle) }
    }

    /// Publish this host's discovery record into *state_dir* so `brocart`
    /// finds it through `plugin-common` discovery.
    pub fn publish_discovery(&self, state_dir: &Path) {
        let mut record =
            plugin_common::discovery::ServiceRecord::new(self.url.clone(), std::process::id(), "0.2.0");
        record.engine_version = Some("0.17.2".to_string());
        plugin_common::discovery::write_record_in(state_dir, "embroider", &record)
            .expect("publish stub embroider discovery");
    }

    pub fn admin_loads(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).admin_loads
    }

    pub fn admin_unloads(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).admin_unloads
    }

    pub fn embed_requests(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).embed_requests
    }

    pub fn image_requests(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).image_requests
    }

    pub fn rerank_requests(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).rerank_requests
    }

    pub fn rerank_bodies(&self) -> Vec<Json> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).rerank_bodies.clone()
    }

    pub fn tokenize_requests(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).tokenize_requests
    }

    pub fn models_requests(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).models_requests
    }

    pub fn loaded(&self) -> Option<(String, i64)> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .views
            .iter()
            .find(|view| view.kind == "embed")
            .map(|view| (view.model_id.clone(), view.dim.unwrap_or(0)))
            .or_else(|| state.fallback.clone())
    }

    pub fn set_fail_embed(&self, fail: bool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).fail_embed = fail;
    }

    pub fn embed_batches(&self) -> Vec<usize> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).embed_batches.clone()
    }
}

impl Drop for StubEmbroider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(mut stream: TcpStream, base_url: &str, state: &Arc<Mutex<StubState>>) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(0) | Err(_) => return,
            Ok(_) => head.push(byte[0]),
        }
        if head.len() > 64 * 1024 {
            return;
        }
    }
    let head_text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head_text.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let content_length = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; content_length];
    if content_length > 0 && stream.read_exact(&mut body).is_err() {
        return;
    }
    let request: Json =
        if body.is_empty() { Json::Null } else { serde_json::from_slice(&body).unwrap_or(Json::Null) };

    let (status, answer) = route(&method, &path, &request, base_url, state);
    let text = answer.to_string();
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn route(
    method: &str,
    path: &str,
    request: &Json,
    base_url: &str,
    state: &Arc<Mutex<StubState>>,
) -> (u16, Json) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    let (handle, rest) = match path.strip_prefix("/views/") {
        Some(after) => match after.split_once('/') {
            Some((handle, tail)) => (Some(handle.to_string()), format!("/{tail}")),
            None => (Some(after.to_string()), "/".to_string()),
        },
        None => (None, path.to_string()),
    };
    let view = match &handle {
        Some(handle) => match st.views.iter().find(|view| view.handle == *handle).cloned() {
            Some(view) => Some(view),
            None => return (404, json!({"error": {"message": format!("unknown view {handle}")}})),
        },
        None => None,
    };
    match (method, rest.as_str()) {
        ("GET", "/health") => {
            (200, json!({"ok": true, "status": "ok", "engine": "embroider", "version": "0.17.2"}))
        }
        ("POST", "/admin/load") => {
            st.admin_loads += 1;
            if st.fail_load {
                let status = st.fail_load_status;
                return (status, json!({"error": {"message": "valid bearer token required"}}));
            }
            let model_id = request
                .get("model_id")
                .and_then(Json::as_str)
                .unwrap_or("google/embeddinggemma-2")
                .to_string();
            if let Some(allowed) = &st.allowed_models {
                if !allowed.contains(&model_id) {
                    let status = st.disallowed_status;
                    return (
                        status,
                        json!({"error": {"message": format!("model '{model_id}' is not available on this host")}}),
                    );
                }
            }
            let dim = request.get("dim").and_then(Json::as_i64);
            if let Some(existing) = st.views.iter().find(|view| view.model_id == model_id && view.dim == dim)
            {
                return (
                    200,
                    json!({
                        "handle_id": existing.handle,
                        "endpoint": format!("{base_url}/views/{}/v1", existing.handle),
                        "model_id": model_id,
                        "dim": dim,
                    }),
                );
            }
            st.next_view += 1;
            let handle = format!("view-{}", st.next_view);
            let kind = kind_for_model(&model_id);
            st.views.push(StubView { handle: handle.clone(), model_id: model_id.clone(), dim, kind });
            (
                200,
                json!({
                    "handle_id": handle,
                    "endpoint": format!("{base_url}/views/{handle}/v1"),
                    "model_id": model_id,
                    "dim": dim,
                }),
            )
        }
        ("POST", "/admin/unload") => {
            st.admin_unloads += 1;
            let handle = request.get("handle_id").and_then(Json::as_str);
            if let Some(handle) = handle {
                st.views.retain(|view| view.handle != handle);
            } else if let Some(model_id) = request.get("model_id").and_then(Json::as_str) {
                let dim = request.get("dim").and_then(Json::as_i64);
                st.views.retain(|view| !(view.model_id == model_id && view.dim == dim));
            }
            (200, json!({"ok": true, "unloaded": true}))
        }
        ("GET", "/v1/models") | ("GET", "/models") => {
            if let Some(view) = &view {
                (200, json!({"object": "list", "data": [model_row(view, &st)]}))
            } else {
                st.models_requests += 1;
                let rows: Vec<Json> = if st.views.is_empty() {
                    st.fallback
                        .as_ref()
                        .map(|(model_id, dim)| {
                            model_row(
                                &StubView {
                                    handle: String::new(),
                                    model_id: model_id.clone(),
                                    dim: Some(*dim),
                                    kind: kind_for_model(model_id),
                                },
                                &st,
                            )
                        })
                        .into_iter()
                        .collect()
                } else {
                    st.views.iter().map(|view| model_row(view, &st)).collect()
                };
                (200, json!({"object": "list", "data": rows}))
            }
        }
        ("POST", "/v1/embeddings") | ("POST", "/embeddings") => {
            st.embed_requests += 1;
            if st.fail_embed {
                return (500, json!({"error": {"message": "stub embedder is down"}}));
            }
            let (model_id, dim) = match &view {
                Some(view) if view.kind == "embed" => {
                    (view.model_id.clone(), view.dim.unwrap_or(512).max(1) as usize)
                }
                Some(view) => {
                    return (
                        501,
                        json!({"error": {"message": format!("{} is a {} model", view.model_id, view.kind)}}),
                    )
                }
                None => st
                    .views
                    .iter()
                    .find(|view| view.kind == "embed")
                    .map(|view| (view.model_id.clone(), view.dim.unwrap_or(512)))
                    .or_else(|| st.fallback.clone())
                    .map(|(model_id, dim)| (model_id, dim.max(1) as usize))
                    .unwrap_or_else(|| ("google/embeddinggemma-2".to_string(), 512)),
            };
            let inputs: Vec<String> = match request.get("input") {
                Some(Json::String(text)) => vec![text.clone()],
                Some(Json::Array(items)) => {
                    items.iter().map(|item| item.as_str().unwrap_or_default().to_string()).collect()
                }
                _ => Vec::new(),
            };
            st.embed_batches.push(inputs.len());
            let data: Vec<Json> = inputs
                .iter()
                .enumerate()
                .map(|(index, text)| {
                    json!({"object": "embedding", "index": index, "embedding": vector(text, dim)})
                })
                .collect();
            (
                200,
                json!({
                    "object": "list",
                    "model": model_id,
                    "data": data,
                    "usage": {"prompt_tokens": inputs.len() * 4, "total_tokens": inputs.len() * 4},
                }),
            )
        }
        ("POST", "/v1/images/embeddings") | ("POST", "/images/embeddings") => {
            let (model_id, dim) = match &view {
                Some(view) if view.kind == "vision" => {
                    (view.model_id.clone(), view.dim.unwrap_or(512).max(1) as usize)
                }
                Some(view) => {
                    return (
                        501,
                        json!({"error": {"message": format!("{} is a {} model", view.model_id, view.kind)}}),
                    )
                }
                None => ("google/embeddinggemma-2-vision".to_string(), 512),
            };
            st.image_requests += 1;
            let count = match request.get("image").or_else(|| request.get("input")) {
                Some(Json::Array(items)) => items.len(),
                Some(_) => 1,
                None => 0,
            };
            let data: Vec<Json> = (0..count)
                .map(
                    |index| json!({"object": "embedding", "index": index, "embedding": vector("image", dim)}),
                )
                .collect();
            (
                200,
                json!({
                    "object": "list",
                    "model": model_id,
                    "data": data,
                    "usage": {"prompt_tokens": 0, "total_tokens": 0},
                }),
            )
        }
        ("POST", "/v1/rerank") | ("POST", "/rerank") => {
            let model_id = match &view {
                Some(view) if view.kind == "rerank" => view.model_id.clone(),
                Some(view) => {
                    return (
                        501,
                        json!({"error": {"message": format!("{} is a {} model", view.model_id, view.kind)}}),
                    )
                }
                None => "cross-encoder/mmarco-mMiniLMv2-L12-H384-v1".to_string(),
            };
            st.rerank_requests += 1;
            st.rerank_bodies.push(request.clone());
            let docs: Vec<&str> = request
                .get("documents")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(Json::as_str)
                .collect();
            let results: Vec<Json> = docs
                .iter()
                .enumerate()
                .map(|(index, doc)| {
                    let lower = doc.to_lowercase();
                    let score = if lower.contains("beta") {
                        0.9
                    } else if lower.contains("alpha") {
                        0.1
                    } else {
                        0.5
                    };
                    json!({"index": index, "relevance_score": score})
                })
                .collect();
            (200, json!({"model": model_id, "results": results}))
        }
        ("POST", "/tokenize") | ("POST", "/v1/tokenize") => {
            st.tokenize_requests += 1;
            let content = request.get("content").and_then(Json::as_str).unwrap_or("");
            let count = (content.chars().count() / 4).max(1);
            (200, json!({"count": count}))
        }
        _ => (404, json!({"error": {"message": format!("no stub route {method} {path}")}})),
    }
}

fn kind_for_model(model_id: &str) -> &'static str {
    if model_id.contains("vision") {
        "vision"
    } else if model_id.contains("rerank") || model_id.starts_with("cross-encoder/") {
        "rerank"
    } else {
        "embed"
    }
}

fn model_row(view: &StubView, st: &StubState) -> Json {
    let dim = view.dim.unwrap_or(0);
    let family = match view.kind {
        "vision" => "embeddinggemma-2-vision",
        "rerank" => "rerank",
        _ => "embeddinggemma-2",
    };
    let space = match view.kind {
        "vision" => format!("embroider/{}@{}:vision", view.model_id, dim),
        "rerank" => format!("embroider/{}@rerank", view.model_id),
        _ => format!("embroider/{}@{}", view.model_id, dim),
    };
    let mut row = json!({
        "engine": "embroider",
        "kind": view.kind,
        "id": view.model_id,
        "max_length": if view.kind == "vision" { 0 } else { 512 },
        "family": family,
        "precision": "fp32",
        "space": space,
        "device": "cpu",
        "engine_version": "0.17.2",
        "contract": "embroider/1",
        "revision": "stub-rev-1",
    });
    if view.kind != "rerank" {
        row["dim"] = json!(dim);
    }
    if view.kind == "vision" {
        let (partner, partner_dim) = st
            .views
            .iter()
            .find(|view| view.kind == "embed")
            .map(|view| (view.model_id.clone(), view.dim.unwrap_or(512)))
            .or_else(|| st.fallback.clone())
            .unwrap_or_else(|| ("google/embeddinggemma-2".to_string(), 512));
        row["text_partner"] = json!(partner);
        row["text_partner_space"] = json!(format!("embroider/{partner}@{partner_dim}"));
    }
    row
}

/// Deterministic bag-of-words hashed vector, unit length. Texts sharing words
/// share direction, so a query finds the concept or chunk that carries them.
fn vector(text: &str, dim: usize) -> Vec<f64> {
    let mut buckets: HashMap<usize, f64> = HashMap::new();
    for word in
        text.split(|c: char| !c.is_alphanumeric()).map(str::to_lowercase).filter(|word| !word.is_empty())
    {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in word.as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let bucket = (hash as usize) % dim;
        let sign = if (hash >> 32) & 1 == 0 { 1.0 } else { -1.0 };
        *buckets.entry(bucket).or_insert(0.0) += sign;
    }
    let mut out = vec![0.0f64; dim];
    for (bucket, value) in buckets {
        out[bucket] = value;
    }
    let norm: f64 = out.iter().map(|value| value * value).sum::<f64>().sqrt();
    if norm > 0.0 {
        for value in &mut out {
            *value /= norm;
        }
    } else if dim > 0 {
        out[0] = 1.0;
    }
    out
}

/// One HTTP answer.
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Answer {
    pub fn json(&self) -> Json {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|err| panic!("answer is not JSON ({err}): {}\n{}", self.status, self.body))
    }
}

/// A running `brocart` standalone host.
pub struct Host {
    child: Child,
    pub url: String,
    pub pid: u32,
    pub state_dir: PathBuf,
    _temp: TempDir,
    stdout: Receiver<String>,
    stderr: Arc<Mutex<Vec<String>>>,
}

impl Host {
    /// Start standalone with *args* and a stub embroider published in the
    /// isolated discovery directory. Returns the host and the stub.
    pub fn start_with_embroider(args: &[&str], stub: &StubEmbroider) -> Host {
        Host::spawn(args, &[], &[], Some(stub))
    }

    pub fn start(args: &[&str]) -> Host {
        Host::spawn(args, &[], &[], None)
    }

    pub fn spawn(
        args: &[&str],
        env: &[(&str, &str)],
        removed: &[&str],
        stub: Option<&StubEmbroider>,
    ) -> Host {
        let temp = tempfile::tempdir().expect("tempdir");
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        if let Some(stub) = stub {
            stub.publish_discovery(&state_dir);
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_brocart"));
        command
            .args(args)
            .env("RUST_BACKTRACE", "1")
            .env("WEAVE_PLUGINS_STATE_DIR", &state_dir)
            .env_remove("BROCART_EMBROIDER")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null());
        for key in removed {
            command.env_remove(key);
        }
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("cannot start brocart");
        let stdout = child.stdout.take().expect("no stdout pipe");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let stderr = Arc::new(Mutex::new(Vec::new()));
        if let Some(stream) = child.stderr.take() {
            let sink = Arc::clone(&stderr);
            thread::spawn(move || {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                    let mut kept = sink.lock().unwrap_or_else(|e| e.into_inner());
                    kept.push(line.trim_end().to_string());
                    if kept.len() > 80 {
                        kept.remove(0);
                    }
                    line.clear();
                }
            });
        }
        let line = match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(line) => line,
            Err(_) => {
                let tail = stderr.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
                panic!("brocart printed no announcement line; stderr:\n{tail}");
            }
        };
        let announcement: Json = serde_json::from_str(line.trim())
            .unwrap_or_else(|err| panic!("announcement is not JSON ({err}): {line}"));
        let url = announcement["url"]
            .as_str()
            .unwrap_or_else(|| panic!("announcement has no url: {line}"))
            .to_string();
        let pid =
            announcement["pid"].as_u64().unwrap_or_else(|| panic!("announcement has no pid: {line}")) as u32;
        let host = Host { child, url, pid, state_dir, _temp: temp, stdout: rx, stderr };
        host.wait_ready();
        host
    }

    fn wait_ready(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Ok(answer) = self.try_get("/health") {
                if answer.status == 200 {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        let tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
        panic!("{} did not answer /health within 30s; stderr:\n{tail}", self.url);
    }

    pub fn address(&self) -> String {
        self.url.trim_start_matches("http://").trim_end_matches('/').to_string()
    }

    pub fn get(&self, path: &str) -> Answer {
        http_request(&self.address(), &self.address(), "GET", path, None)
            .unwrap_or_else(|err| panic!("GET {path} failed: {err}"))
    }

    fn try_get(&self, path: &str) -> std::io::Result<Answer> {
        http_request(&self.address(), &self.address(), "GET", path, None)
    }

    pub fn post(&self, path: &str, body: &str) -> Answer {
        http_request(&self.address(), &self.address(), "POST", path, Some(body))
            .unwrap_or_else(|err| panic!("POST {path} failed: {err}"))
    }

    /// A JSON-RPC call over `POST /rpc`, returning the `result` or panicking
    /// with the error object.
    pub fn rpc(&self, method: &str, params: Json) -> Json {
        let answer = self.post(
            "/rpc",
            &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string(),
        );
        assert_eq!(answer.status, 200, "{}", answer.body);
        let body = answer.json();
        if let Some(error) = body.get("error") {
            panic!("{method} failed: {error}");
        }
        body["result"].clone()
    }

    /// A JSON-RPC call returning the whole answer (error or result).
    pub fn rpc_answer(&self, method: &str, params: Json) -> Json {
        let answer = self.post(
            "/rpc",
            &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string(),
        );
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()
    }

    pub fn discovery_path(&self) -> PathBuf {
        self.state_dir.join("brocart.json")
    }

    pub fn discovery(&self) -> Option<Json> {
        let text = std::fs::read_to_string(self.discovery_path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr.lock().unwrap_or_else(|e| e.into_inner()).join("\n")
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(_) => return None,
            }
        }
        None
    }

    pub fn extra_stdout(&self) -> Vec<String> {
        let mut lines = Vec::new();
        while let Ok(line) = self.stdout.try_recv() {
            if !line.trim().is_empty() {
                lines.push(line);
            }
        }
        lines
    }

    pub fn shutdown(&mut self) -> Option<std::process::ExitStatus> {
        let _ = self.post("/admin/shutdown", "{}");
        self.wait_exit(Duration::from_secs(30))
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A raw HTTP request against *address* (`127.0.0.1:<port>`).
pub fn http_request(
    address: &str,
    host: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> std::io::Result<Answer> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(600)))?;
    let body = body.unwrap_or("");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    request.push_str(body);
    stream.write_all(request.as_bytes())?;
    read_answer(&mut stream)
}

pub fn http_get(address: &str, path: &str) -> std::io::Result<Answer> {
    http_request(address, address, "GET", path, None)
}

pub fn http_post(address: &str, path: &str, body: &str) -> std::io::Result<Answer> {
    http_request(address, address, "POST", path, Some(body))
}

fn read_answer(stream: &mut TcpStream) -> std::io::Result<Answer> {
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| std::io::Error::other("no header terminator"))?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let body = &raw[split + 4..];
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| std::io::Error::other(format!("bad status line in {head}")))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect();
    let chunked = headers.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("transfer-encoding") && value.to_ascii_lowercase().contains("chunked")
    });
    let text = if chunked { dechunk(body) } else { String::from_utf8_lossy(body).into_owned() };
    Ok(Answer { status, headers, body: text })
}

fn dechunk(mut raw: &[u8]) -> String {
    let mut out = Vec::new();
    while let Some(end) = raw.windows(2).position(|window| window == b"\r\n") {
        let size_line = String::from_utf8_lossy(&raw[..end]).into_owned();
        let size_text = size_line.split(';').next().unwrap_or("").trim().to_string();
        let Ok(size) = usize::from_str_radix(&size_text, 16) else {
            break;
        };
        raw = &raw[end + 2..];
        if size == 0 {
            break;
        }
        let take = size.min(raw.len());
        out.extend_from_slice(&raw[..take]);
        raw = &raw[take..];
        if raw.starts_with(b"\r\n") {
            raw = &raw[2..];
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
