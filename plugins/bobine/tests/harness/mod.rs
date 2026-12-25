//! Test harness: spawn the real binary, read its `{url, pid}` line, talk HTTP.
//!
//! Same shape a manager uses: the process prints one JSON line on stdout with
//! the bound URL and its pid, and nothing else on stdout. The HTTP client is
//! hand-rolled on `std::net` so the tests bring no HTTP dependency into the
//! workspace's lock file.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// A stand-in for ONNX Runtime 1.28, built once per test program: the hosts
/// check the library's version before they start, and these tests open no
/// session.
pub fn stub_ort() -> &'static std::path::Path {
    static STUB: std::sync::OnceLock<(tempfile::TempDir, PathBuf)> = std::sync::OnceLock::new();
    let (_, library) = STUB.get_or_init(|| {
        let dir = tempfile::tempdir().expect("tempdir");
        let library = plugin_common::test_support::stub_onnx_runtime(dir.path(), "1.28.0");
        (dir, library)
    });
    library
}

/// A running `bobine-plugin` standalone host.
pub struct Host {
    child: Child,
    pub url: String,
    pub pid: u32,
    pub state_dir: PathBuf,
    _temp: TempDir,
    stdout: Receiver<String>,
    stderr: Arc<Mutex<Vec<String>>>,
    /// The write end of the host's stdin, when it was started with
    /// `--token-stdin`: the manager keeps it open for the host's whole life,
    /// and so must the harness, because EOF on it is how the host is told its
    /// parent is gone.
    stdin: Option<ChildStdin>,
}

/// One HTTP answer.
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Answer {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|err| panic!("answer is not JSON ({err}): {}\n{}", self.status, self.body))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

impl Host {
    /// Start the binary with *args*, waiting for its announcement line.
    pub fn start(args: &[&str]) -> Host {
        Host::spawn(args, &[], &[], None)
    }

    /// Start it with extra environment (`BOBINE_PLUGIN_TOKEN`, …).
    pub fn start_with(args: &[&str], env: &[(&str, &str)]) -> Host {
        Host::spawn(args, env, &[], None)
    }

    /// Start it with one line on stdin, for `--token-stdin`.
    pub fn start_with_stdin(args: &[&str], token: &str) -> Host {
        Host::spawn(args, &[], &[], Some(token))
    }

    /// Start with explicit environment overrides and removals.
    pub fn start_custom(
        args: &[&str],
        env: &[(&str, &str)],
        removed: &[&str],
        stdin_line: Option<&str>,
    ) -> Host {
        Host::spawn(args, env, removed, stdin_line)
    }

    fn spawn(args: &[&str], env: &[(&str, &str)], removed: &[&str], stdin_line: Option<&str>) -> Host {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut state_dir = temp.path().join("state");
        for (key, value) in env {
            if *key == "WEAVE_PLUGINS_STATE_DIR" {
                state_dir = PathBuf::from(value);
            }
        }
        let mut command = Command::new(env!("CARGO_BIN_EXE_bobine-plugin"));
        command
            .args(args)
            .env("RUST_BACKTRACE", "1")
            .env("WEAVE_PLUGINS_STATE_DIR", &state_dir)
            .env("ORT_DYLIB_PATH", stub_ort())
            .env_remove("BOBINE_PLUGIN_TOKEN")
            .env_remove("SILK_ONNX_TOKEN")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for key in removed {
            command.env_remove(key);
        }
        for (key, value) in env {
            command.env(key, value);
        }
        if stdin_line.is_some() {
            command.stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }
        let mut child = command.spawn().expect("cannot start bobine-plugin");
        let stdin = if let Some(line) = stdin_line {
            let mut stdin = child.stdin.take().expect("no stdin pipe");
            // The token line, and the pipe stays open: EOF is the stop signal.
            stdin.write_all(format!("{line}\n").as_bytes()).expect("cannot write the token line");
            stdin.flush().expect("cannot flush the token line");
            Some(stdin)
        } else {
            None
        };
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
                    if kept.len() > 50 {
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
                panic!("bobine-plugin printed no announcement line; stderr:\n{tail}");
            }
        };
        let announcement: serde_json::Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|err| panic!("announcement is not JSON ({err}): {line}"));
        let url = announcement["url"]
            .as_str()
            .unwrap_or_else(|| panic!("announcement has no url: {line}"))
            .to_string();
        let pid =
            announcement["pid"].as_u64().unwrap_or_else(|| panic!("announcement has no pid: {line}")) as u32;
        let host = Host { child, url, pid, state_dir, _temp: temp, stdout: rx, stderr, stdin };
        host.wait_ready();
        host
    }

    /// Poll `/health` until the router answers (binding already succeeded, so
    /// this is a handful of milliseconds).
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
        http_request(&self.address(), &self.address(), "GET", path, None, None)
            .unwrap_or_else(|err| panic!("GET {path} failed: {err}"))
    }

    fn try_get(&self, path: &str) -> std::io::Result<Answer> {
        http_request(&self.address(), &self.address(), "GET", path, None, None)
    }

    pub fn post(&self, path: &str, body: &str) -> Answer {
        http_request(&self.address(), &self.address(), "POST", path, Some(body), None)
            .unwrap_or_else(|err| panic!("POST {path} failed: {err}"))
    }

    /// A POST carrying `Authorization: Bearer <token>` (the admin routes).
    pub fn post_with_token(&self, path: &str, body: &str, token: &str) -> Answer {
        http_request(&self.address(), &self.address(), "POST", path, Some(body), Some(token))
            .unwrap_or_else(|err| panic!("POST {path} failed: {err}"))
    }

    /// A POST that names another `Host` (the DNS-rebinding shape).
    pub fn post_as(&self, host: &str, path: &str, body: &str) -> Answer {
        http_request(&self.address(), host, "POST", path, Some(body), None)
            .unwrap_or_else(|err| panic!("POST {path} failed: {err}"))
    }

    /// Wait for the process to exit on its own.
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

    /// Close the stdin pipe (the parent-gone signal for `--token-stdin`).
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Anything else the process printed on stdout after the announcement.
    pub fn extra_stdout(&self) -> Vec<String> {
        let mut lines = Vec::new();
        while let Ok(line) = self.stdout.try_recv() {
            if !line.trim().is_empty() {
                lines.push(line);
            }
        }
        lines
    }

    /// Where the discovery record is published.
    pub fn discovery_path(&self) -> PathBuf {
        self.state_dir.join("bobine.json")
    }

    /// The published discovery record, when present and parseable.
    pub fn discovery(&self) -> Option<serde_json::Value> {
        let text = std::fs::read_to_string(self.discovery_path()).ok()?;
        serde_json::from_str(&text).ok()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A raw HTTP request against *address* (`127.0.0.1:<port>`), naming *host* in
/// the `Host` header.
pub fn http_request(
    address: &str,
    host: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    token: Option<&str>,
) -> std::io::Result<Answer> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(600)))?;
    let body = body.unwrap_or("");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes())?;
    read_answer(&mut stream)
}

pub fn http_get(address: &str, path: &str) -> std::io::Result<Answer> {
    http_request(address, address, "GET", path, None, None)
}

pub fn http_post(address: &str, path: &str, body: &str) -> std::io::Result<Answer> {
    http_request(address, address, "POST", path, Some(body), None)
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

/// Decode a chunked body (axum streams the NDJSON answer that way).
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

/// A path under `tests/fixtures/`.
pub fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)
}
