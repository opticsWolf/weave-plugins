// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures for Craie's integration tests: a small Git repository, a
//! `craie serve` client, a `craie --weave-node` client and an embroider stub.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use coderadar::api::{Project, ProjectConfig};
use craie::registry::{Opened, Registry};
use serde_json::{json, Value as Json};
use tempfile::TempDir;
use weave_node::wire::{self, Outgoing};

pub const CORE: &str = "\
def helper(x):
    return x + 1


def compute(values):
    total = 0
    for value in values:
        total += helper(value)
    return total


class Engine:
    def run(self, data):
        return compute(data)

    def twice(self, data):
        return compute(data) + compute(data)
";

pub const UTIL: &str = "\
def summarize_a(rows):
    count = 0
    total = 0
    for row in rows:
        if row is None:
            continue
        count += 1
        total += row
    if count == 0:
        return 0
    mean = total / count
    return mean


def summarize_b(items):
    count = 0
    total = 0
    for row in items:
        if row is None:
            continue
        count += 1
        total += row
    if count == 0:
        return 0
    mean = total / count
    return mean


def never_called():
    return 42
";

pub const CYCLE_A: &str = "\
from pkg import cycle_b


def ping(n):
    if n <= 0:
        return 0
    return cycle_b.pong(n - 1)
";

pub const CYCLE_B: &str = "\
from pkg import cycle_a


def pong(n):
    if n <= 0:
        return 1
    return cycle_a.ping(n - 1)
";

pub fn git_available() -> bool {
    Command::new("git").arg("--version").output().map(|out| out.status.success()).unwrap_or(false)
}

pub fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Craie Test")
        .env("GIT_AUTHOR_EMAIL", "craie@example.invalid")
        .env("GIT_COMMITTER_NAME", "Craie Test")
        .env("GIT_COMMITTER_EMAIL", "craie@example.invalid")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

/// A small Python repository (with one Git commit when git is available).
pub struct Fixture {
    pub dir: TempDir,
    pub git: bool,
}

impl Fixture {
    pub fn new() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("pkg")).unwrap();
        std::fs::write(root.join("pkg/__init__.py"), "").unwrap();
        std::fs::write(root.join("pkg/core.py"), CORE).unwrap();
        std::fs::write(root.join("pkg/util.py"), UTIL).unwrap();
        std::fs::write(root.join("pkg/cycle_a.py"), CYCLE_A).unwrap();
        std::fs::write(root.join("pkg/cycle_b.py"), CYCLE_B).unwrap();
        std::fs::write(root.join(".gitignore"), ".coderadar/\n").unwrap();
        let has_git = git_available();
        if has_git {
            git(root, &["init", "-q"]);
            git(root, &["add", "."]);
            git(root, &["commit", "-q", "-m", "fixture"]);
        }
        Fixture { dir, git: has_git }
    }

    pub fn root(&self) -> PathBuf {
        core_indexer::engine::canonical_root(self.dir.path())
    }

    pub fn root_text(&self) -> String {
        self.root().to_string_lossy().into_owned()
    }

    /// The scratch directory for discovery records and overlay configs.
    pub fn state_dir(&self) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("craie-state-{}", self.dir.path().file_name().unwrap().to_string_lossy()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

/// Open *root* the way Craie does with no embroider running.
pub fn open_direct(root: &Path) -> Project {
    Project::open(root, ProjectConfig::default()).expect("project opens")
}

/// A registry whose opener matches [`open_direct`] (no embroider), leaked so
/// it can serve `&'static` callers.
pub fn registry(idle: Duration) -> &'static Registry {
    Box::leak(Box::new(Registry::new(
        idle,
        false,
        Box::new(|root| {
            Ok(Opened { project: Project::open(root, ProjectConfig::default())?, embedding_endpoint: None })
        }),
    )))
}

/// The id of the first row `search` returns for *name*.
pub fn entity_id(project: &Project, name: &str) -> String {
    let rows = project
        .search(coderadar::api::SearchParams { query: name.to_string(), kind: None, top_k: 5 })
        .expect("search works");
    let row =
        rows.iter().find(|row| row.get("name").and_then(Json::as_str) == Some(name)).unwrap_or(&rows[0]);
    row.get("id")
        .or_else(|| row.get("entity_id"))
        .and_then(Json::as_str)
        .unwrap_or_else(|| panic!("search row has no id: {row:?}"))
        .to_string()
}

/// The parity cases: `(method, params)` in the order they run. Read-only
/// methods first, dry-run mutations next, writes (reindex) last.
pub fn cases(project: &Project, git: bool) -> Vec<(&'static str, Json)> {
    let helper = entity_id(project, "helper");
    let compute = entity_id(project, "compute");
    let mut cases = vec![
        ("craie.status", json!({})),
        ("craie.search", json!({"query": "helper"})),
        ("craie.search", json!({"query": "compute", "kind": "function", "top_k": 3})),
        ("craie.search_similar", json!({"query": "add one"})),
        ("craie.search_hybrid", json!({"query": "add one"})),
        ("craie.explore", json!({"query": "compute total"})),
        ("craie.explore", json!({"symbols": ["helper"], "direction": "upstream"})),
        ("craie.node", json!({"entity_id": helper})),
        ("craie.resolve", json!({"name": "helper"})),
        ("craie.query", json!({"query": "functions"})),
        ("craie.module_children", json!({"module_id": "pkg/core.py::module"})),
        ("craie.callers", json!({"entity_id": helper})),
        ("craie.callees", json!({"entity_id": compute})),
        ("craie.affected", json!({"entity_id": helper})),
        ("craie.traverse", json!({"entity_id": compute})),
        ("craie.diagnose", json!({})),
        ("craie.smells", json!({})),
        ("craie.smells", json!({"strictness": "strict"})),
        ("craie.dead_code", json!({})),
        ("craie.clones", json!({"min_lines": 4})),
        ("craie.scaffolding", json!({})),
        ("craie.cycles", json!({})),
        ("craie.cycles", json!({"level": "function"})),
        ("craie.coupling", json!({"min_fanout": 1, "min_complexity": 1})),
        ("craie.annotations", json!({"target": helper})),
        ("craie.comments", json!({"target": helper})),
        ("craie.annotation_history", json!({"id": "missing"})),
        ("craie.comment_history", json!({"id": "missing"})),
        ("craie.open_items", json!({})),
        ("craie.as_of", json!({"timestamp": "2026-01-01T00:00:00Z", "query": "helper"})),
        ("craie.changes_between", json!({"t1": "2026-01-01T00:00:00Z", "t2": "2026-12-31T00:00:00Z"})),
        (
            "craie.replace_body",
            json!({"entity_id": helper, "new_body": "def helper(x):\n    return x + 2\n"}),
        ),
        ("craie.rename", json!({"entity_id": helper, "new_name": "helper_one", "session_id": "parity"})),
        ("craie.update_signature", json!({"entity_id": helper, "new_signature": "def helper(x, y=0):"})),
        (
            "craie.create_entity",
            json!({"file_path": "pkg/core.py", "language": "python", "kind": "function", "name": "extra",
                   "body": "def extra():\n    return 1\n"}),
        ),
        ("craie.compute_embeddings", json!({})),
        ("craie.reindex", json!({})),
        ("craie.status", json!({})),
    ];
    if git {
        cases.insert(1, ("craie.history", json!({"file": "pkg/core.py"})));
        cases.insert(2, ("craie.blame", json!({"file": "pkg/core.py"})));
        cases.insert(3, ("craie.head", json!({})));
        cases.insert(4, ("craie.is_clean", json!({})));
        cases.insert(5, ("craie.diff", json!({})));
        cases.insert(6, ("craie.branches", json!({})));
    }
    cases
}

/// Call the same method on CodeRadar directly (the parity oracle).
pub fn direct(project: &Project, method: &str, params: &Json) -> Result<Json, String> {
    let spec = craie::rpc::method(method).unwrap_or_else(|| panic!("{method} is in the table"));
    (spec.call)(project, params.clone(), &|| false)
}

/// Drop fields that differ between two runs of the same call (clock time,
/// durations and generation counters), recursively.
pub fn normalize(value: &Json) -> Json {
    const VOLATILE: [&str; 12] = [
        "elapsed_ms",
        "duration_ms",
        "took_ms",
        "elapsed",
        "duration",
        "timing",
        "timings",
        "generated_at",
        "loaded_at",
        "indexed_at",
        "last_indexed",
        "age_seconds",
    ];
    match value {
        Json::Object(object) => Json::Object(
            object
                .iter()
                .filter(|(key, _)| {
                    !VOLATILE.contains(&key.as_str()) && !key.ends_with("_ms") && !key.ends_with("_secs")
                })
                .map(|(key, value)| (key.clone(), normalize(value)))
                .collect(),
        ),
        Json::Array(items) => Json::Array(items.iter().map(normalize).collect()),
        // Mutation plans get a fresh ULID per call.
        Json::String(text) if is_ulid(text) => Json::String("<ulid>".into()),
        other => other.clone(),
    }
}

fn is_ulid(text: &str) -> bool {
    text.len() == 26 && text.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

/// [`normalize`], with every array sorted by its items' JSON text: some
/// CodeRadar results come in hash order, which differs between processes.
pub fn canonical(value: &Json) -> Json {
    match normalize(value) {
        Json::Object(object) => {
            // Keys sorted, so the text used to sort arrays is stable even
            // with serde_json's `preserve_order` enabled in the tree.
            let sorted: std::collections::BTreeMap<String, Json> =
                object.iter().map(|(key, value)| (key.clone(), canonical(value))).collect();
            Json::Object(sorted.into_iter().collect())
        }
        Json::Array(items) => {
            let mut items: Vec<Json> = items.iter().map(canonical).collect();
            items.sort_by_cached_key(|item| item.to_string());
            Json::Array(items)
        }
        other => other,
    }
}

fn clip(text: String) -> String {
    if text.len() > 2000 {
        format!("{}... ({} bytes)", &text[..text.floor_char_boundary(2000)], text.len())
    } else {
        text
    }
}

/// Assert one craie answer matches the direct result (errors by message).
pub fn assert_parity(
    mode: &str,
    method: &str,
    params: &Json,
    direct: &Result<Json, String>,
    craie: &Result<Json, Json>,
) {
    match (direct, craie) {
        (Ok(expected), Ok(actual)) => {
            let (actual, expected) = (canonical(actual), canonical(expected));
            assert!(
                actual == expected,
                "{mode}: {method} {params} differs from coderadar::api\n craie: {}\ndirect: {}",
                clip(actual.to_string()),
                clip(expected.to_string())
            )
        }
        (Err(expected), Err(actual)) => assert_eq!(
            actual["message"].as_str(),
            Some(expected.as_str()),
            "{mode}: {method} {params}: error differs from coderadar::api ({actual})"
        ),
        (expected, actual) => {
            panic!("{mode}: {method} {params}: coderadar::api gave {expected:?}, craie gave {actual:?}")
        }
    }
}

fn stderr_sink(child: &mut Child) -> Arc<Mutex<Vec<String>>> {
    let lines = Arc::new(Mutex::new(Vec::new()));
    if let Some(stream) = child.stderr.take() {
        let sink = Arc::clone(&lines);
        thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                let mut kept = sink.lock().unwrap_or_else(|e| e.into_inner());
                kept.push(line);
                if kept.len() > 200 {
                    kept.remove(0);
                }
            }
        });
    }
    lines
}

/// `craie serve --root <root>` driven over stdio.
pub struct ServeClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Json>,
    next_id: u64,
    pub stderr: Arc<Mutex<Vec<String>>>,
    pub progress: Vec<Json>,
}

impl ServeClient {
    pub fn start(root: &Path, state_dir: &Path, extra: &[&str], env: &[(&str, &str)]) -> ServeClient {
        ServeClient::start_with_env_removed(root, state_dir, extra, env, &[])
    }

    /// [`ServeClient::start`] with extra environment variables removed from
    /// the child, for tests that isolate or clear the user's Git settings.
    pub fn start_with_env_removed(
        root: &Path,
        state_dir: &Path,
        extra: &[&str],
        env: &[(&str, &str)],
        remove: &[&str],
    ) -> ServeClient {
        let mut command = Command::new(env!("CARGO_BIN_EXE_craie"));
        command
            .arg("serve")
            .arg("--root")
            .arg(root)
            .args(extra)
            .env("WEAVE_PLUGINS_STATE_DIR", state_dir)
            .env("CRAIE_EMBROIDER_URL", "off")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in env {
            command.env(key, value);
        }
        for key in remove {
            command.env_remove(key);
        }
        let mut child = command.spawn().expect("craie serve starts");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let value: Json = serde_json::from_str(&line).unwrap_or_else(|_| json!({"unparsed": line}));
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        let stderr = stderr_sink(&mut child);
        ServeClient { child, stdin, lines: rx, next_id: 1, stderr, progress: Vec::new() }
    }

    pub fn send(&mut self, message: &Json) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").expect("write request");
        stdin.flush().expect("flush");
    }

    /// Send a request and return its id.
    pub fn request(&mut self, method: &str, params: Json) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    /// Wait for the reply to *id*, collecting progress notifications.
    pub fn wait(&mut self, id: u64, timeout: Duration) -> Result<Json, Json> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let message = self.lines.recv_timeout(left).unwrap_or_else(|_| {
                panic!("no reply to {id} within {timeout:?}; stderr: {:?}", self.stderr.lock().unwrap())
            });
            if message["method"] == "craie.progress" {
                self.progress.push(message);
                continue;
            }
            assert_eq!(message["jsonrpc"], "2.0", "{message}");
            if message["id"] == json!(id) {
                return match message.get("error") {
                    Some(error) => Err(error.clone()),
                    None => Ok(message["result"].clone()),
                };
            }
            panic!("unexpected reply {message} while waiting for {id}");
        }
    }

    pub fn call(&mut self, method: &str, params: Json) -> Result<Json, Json> {
        let id = self.request(method, params);
        self.wait(id, Duration::from_secs(120))
    }

    /// Close stdin and wait for a clean exit.
    pub fn finish(mut self) -> std::process::ExitStatus {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "craie serve did not exit; stderr: {:?}",
                self.stderr.lock().unwrap()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ServeClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `craie --weave-node` driven over weave-node 2.0 frames.
pub struct NodeClient {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<(Json, Vec<u8>)>,
    next_id: u64,
    pub hello: Json,
    pub stderr: Arc<Mutex<Vec<String>>>,
    /// Every display the computes set, as `(name, value)`.
    pub displays: Vec<(String, Json)>,
}

impl NodeClient {
    pub fn start(state_dir: &Path, extra: &[&str]) -> NodeClient {
        NodeClient::start_with_env(state_dir, extra, &[])
    }

    pub fn start_with_env(state_dir: &Path, extra: &[&str], env: &[(&str, &str)]) -> NodeClient {
        let mut child = Command::new(env!("CARGO_BIN_EXE_craie"))
            .arg("--weave-node")
            .args(extra)
            .env("WEAVE_PLUGINS_STATE_DIR", state_dir)
            .env("CRAIE_EMBROIDER_URL", "off")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("craie --weave-node starts");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(frame)) = wire::read_frame(&mut reader as &mut dyn Read) {
                if tx.send(frame).is_err() {
                    break;
                }
            }
        });
        let stderr = stderr_sink(&mut child);
        let displays = Vec::new();
        let mut client =
            NodeClient { child, stdin, frames: rx, next_id: 1, hello: Json::Null, stderr, displays };
        let (hello, _) = client.next_frame(Duration::from_secs(30));
        assert_eq!(hello["op"], "hello", "{hello}");
        client.hello = hello;
        client
    }

    pub fn send(&mut self, header: &Json, payload: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        wire::write_frame(stdin, header, payload).expect("write frame");
        stdin.flush().expect("flush");
    }

    pub fn next_frame(&mut self, timeout: Duration) -> (Json, Vec<u8>) {
        self.frames.recv_timeout(timeout).unwrap_or_else(|_| {
            panic!("no frame within {timeout:?}; stderr: {:?}", self.stderr.lock().unwrap())
        })
    }

    pub fn rpc_send(&mut self, method: &str, params: Json) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"op": "rpc", "id": id, "method": method, "params": params}), &[]);
        id
    }

    pub fn rpc_wait(&mut self, id: u64, timeout: Duration) -> Result<Json, Json> {
        let deadline = Instant::now() + timeout;
        loop {
            let (frame, _) = self.next_frame(deadline.saturating_duration_since(Instant::now()));
            if frame["op"] == "rpc_result" && frame["id"] == json!(id) {
                return match frame.get("error").filter(|e| !e.is_null()) {
                    Some(error) => Err(error.clone()),
                    None => Ok(frame["result"].clone()),
                };
            }
            assert_ne!(frame["op"], "error", "{frame}");
        }
    }

    pub fn rpc(&mut self, method: &str, params: Json) -> Result<Json, Json> {
        let id = self.rpc_send(method, params);
        self.rpc_wait(id, Duration::from_secs(120))
    }

    /// One ordinary compute: returns the output values as JSON by port name,
    /// or the error message; progress frames are collected into *progress*.
    pub fn compute(
        &mut self,
        kind: &str,
        instance: u64,
        params: Json,
        progress: &mut Vec<Json>,
    ) -> Result<serde_json::Map<String, Json>, String> {
        let outgoing = Outgoing::new();
        self.send(
            &json!({"op": "compute", "kind": kind, "instance": instance, "inputs": [], "params": params}),
            &outgoing.payload,
        );
        loop {
            let (frame, payload) = self.next_frame(Duration::from_secs(120));
            match frame["op"].as_str() {
                Some("result") => {
                    let values = wire::read_values(&frame["outputs"], &payload).expect("decode outputs");
                    return Ok(values.into_iter().map(|(name, value)| (name, value.to_json())).collect());
                }
                Some("error") => return Err(frame["message"].as_str().unwrap_or_default().to_string()),
                Some("progress") => progress.push(frame),
                Some("display") => {
                    let named = json!([[frame["name"], frame["value"]]]);
                    let values = wire::read_values(&named, &payload).expect("decode display");
                    self.displays.extend(values.into_iter().map(|(name, v)| (name, v.to_json())));
                }
                _ => {}
            }
        }
    }

    pub fn describe(&mut self) -> Vec<Json> {
        self.send(&json!({"op": "describe"}), &[]);
        loop {
            let (frame, _) = self.next_frame(Duration::from_secs(30));
            if frame["op"] == "declarations" {
                return frame["declarations"].as_array().cloned().unwrap_or_default();
            }
        }
    }

    /// Send `bye` and wait for a clean exit.
    pub fn finish(mut self) -> std::process::ExitStatus {
        self.send(&json!({"op": "bye"}), &[]);
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "craie --weave-node did not exit; stderr: {:?}",
                self.stderr.lock().unwrap()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for NodeClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A minimal embroider host: `GET /health`, `GET /v1/models` and
/// `POST /v1/embeddings` with deterministic vectors.
pub struct StubEmbroider {
    pub url: String,
    pub embed_requests: Arc<AtomicUsize>,
    pub embedded_texts: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl StubEmbroider {
    pub fn start() -> StubEmbroider {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let embed_requests = Arc::new(AtomicUsize::new(0));
        let embedded_texts = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (requests, texts, stopping) =
            (Arc::clone(&embed_requests), Arc::clone(&embedded_texts), Arc::clone(&stop));
        thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let (requests, texts) = (Arc::clone(&requests), Arc::clone(&texts));
                        thread::spawn(move || handle(stream, &requests, &texts));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        StubEmbroider { url, embed_requests, embedded_texts, stop }
    }

    /// Publish a discovery record for this stub (owned by this test process).
    pub fn publish_discovery(&self, state_dir: &Path) {
        let record =
            plugin_common::discovery::ServiceRecord::new(self.url.clone(), std::process::id(), "0.2.0");
        plugin_common::discovery::write_record_in(state_dir, "embroider", &record).expect("write record");
    }
}

impl Drop for StubEmbroider {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn handle(mut stream: TcpStream, requests: &AtomicUsize, texts: &AtomicUsize) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; length];
    let _ = reader.read_exact(&mut body);
    let path = request_line.split_whitespace().nth(1).unwrap_or("/").to_string();
    let answer = if path.ends_with("/health") {
        json!({"ok": true, "engine": "embroider-stub"})
    } else if path.ends_with("/v1/models") {
        json!({"object": "list", "data": [{"id": "google/embeddinggemma-2", "object": "model"}]})
    } else if path.ends_with("/embeddings") {
        requests.fetch_add(1, Ordering::SeqCst);
        let request: Json = serde_json::from_slice(&body).unwrap_or(Json::Null);
        let inputs: Vec<String> = match &request["input"] {
            Json::Array(items) => {
                items.iter().map(|item| item.as_str().unwrap_or_default().to_string()).collect()
            }
            Json::String(text) => vec![text.clone()],
            _ => Vec::new(),
        };
        texts.fetch_add(inputs.len(), Ordering::SeqCst);
        let dimension = request["dimensions"].as_u64().unwrap_or(512) as usize;
        let data: Vec<Json> = inputs
            .iter()
            .enumerate()
            .map(|(index, text)| json!({"object": "embedding", "index": index, "embedding": vector(text, dimension)}))
            .collect();
        json!({"object": "list", "model": request["model"], "data": data})
    } else {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let body = answer.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// A deterministic unit vector derived from the text's bytes.
fn vector(text: &str, dimension: usize) -> Vec<f64> {
    let mut values = vec![0.0f64; dimension.max(1)];
    for (i, byte) in text.bytes().enumerate() {
        let len = values.len();
        values[(i * 31 + byte as usize) % len] += 1.0 + (byte % 7) as f64;
    }
    let norm = values.iter().map(|v| v * v).sum::<f64>().sqrt().max(1e-9);
    values.iter().map(|v| v / norm).collect()
}
