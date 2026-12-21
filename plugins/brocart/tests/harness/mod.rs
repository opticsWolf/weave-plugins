//! Test harness: a stub `embroider` host on loopback, the real `brocart`
//! binary spawned as a standalone host or weave-node service child, and a
//! hand-rolled HTTP client on `std::net` so tests add no HTTP dependency.

#![allow(dead_code)]

use std::collections::HashMap;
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

/// What the stub embroider host has been asked for.
#[derive(Default)]
pub struct StubState {
    pub loaded: Option<(String, i64)>,
    pub admin_loads: usize,
    pub embed_requests: usize,
    pub tokenize_requests: usize,
    pub models_requests: usize,
    pub fail_load: bool,
    pub embed_batches: Vec<usize>,
}

/// A loopback stand-in for `opticswolf/embroider`'s HTTP wire: `/health`,
/// `/admin/load`, the unscoped `/v1/models`, and a scoped view's
/// `/views/view-1/v1/models`, `/views/view-1/v1/embeddings` and
/// `/views/view-1/tokenize`.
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
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind stub embroider");
        let address = listener.local_addr().expect("stub address");
        listener.set_nonblocking(true).expect("stub nonblocking");
        let url = format!("http://{address}");
        let state = Arc::new(Mutex::new(StubState {
            loaded: Some((model_id.to_string(), dim)),
            fail_load,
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
        record.engine_version = Some("0.17.1".to_string());
        plugin_common::discovery::write_record_in(state_dir, "embroider", &record)
            .expect("publish stub embroider discovery");
    }

    pub fn admin_loads(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).admin_loads
    }

    pub fn embed_requests(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).embed_requests
    }

    pub fn tokenize_requests(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).tokenize_requests
    }

    pub fn models_requests(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).models_requests
    }

    pub fn loaded(&self) -> Option<(String, i64)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).loaded.clone()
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
    match (method, path) {
        ("GET", "/health") => {
            (200, json!({"ok": true, "status": "ok", "engine": "embroider", "version": "0.17.1"}))
        }
        ("POST", "/admin/load") => {
            st.admin_loads += 1;
            if st.fail_load {
                return (401, json!({"error": {"message": "valid bearer token required"}}));
            }
            let model_id = request
                .get("model_id")
                .and_then(Json::as_str)
                .unwrap_or("google/embeddinggemma-2")
                .to_string();
            let dim = request.get("dim").and_then(Json::as_i64).unwrap_or(512);
            st.loaded = Some((model_id.clone(), dim));
            (
                200,
                json!({
                    "handle_id": "view-1",
                    "endpoint": format!("{base_url}/views/view-1/v1"),
                    "model_id": model_id,
                    "dim": dim,
                }),
            )
        }
        ("GET", "/v1/models") | ("GET", "/views/view-1/v1/models") => {
            st.models_requests += 1;
            let (model_id, dim) =
                st.loaded.clone().unwrap_or_else(|| ("google/embeddinggemma-2".to_string(), 512));
            (200, json!({"object": "list", "data": [model_row(&model_id, dim)]}))
        }
        ("POST", "/v1/embeddings") | ("POST", "/views/view-1/v1/embeddings") => {
            st.embed_requests += 1;
            let (model_id, dim) =
                st.loaded.clone().unwrap_or_else(|| ("google/embeddinggemma-2".to_string(), 512));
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
                    json!({"object": "embedding", "index": index, "embedding": vector(text, dim as usize)})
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
        ("POST", "/tokenize") | ("POST", "/views/view-1/tokenize") => {
            st.tokenize_requests += 1;
            let content = request.get("content").and_then(Json::as_str).unwrap_or("");
            let count = (content.chars().count() / 4).max(1);
            (200, json!({"count": count}))
        }
        _ => (404, json!({"error": {"message": format!("no stub route {method} {path}")}})),
    }
}

fn model_row(model_id: &str, dim: i64) -> Json {
    json!({
        "engine": "embroider",
        "kind": "embed",
        "id": model_id,
        "dim": dim,
        "max_length": 512,
        "family": "embeddinggemma-2",
        "precision": "fp32",
        "space": format!("embroider/{model_id}@{dim}"),
        "device": "cpu",
        "engine_version": "0.17.1",
        "contract": "embroider/1",
        "revision": "stub-rev-1",
    })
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
