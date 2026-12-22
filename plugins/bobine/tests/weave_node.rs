//! weave-node 2.0 service tests: handshake, declarations, compute (sync and
//! detached), the loopback HTTP wire and clean shutdown with discovery cleanup.

mod harness;

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value as Json};
use tempfile::TempDir;
use weave_node::wire::{self, Outgoing};
use weave_node::Value;

struct Service {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<(Json, Vec<u8>)>,
    state_dir: PathBuf,
    _temp: TempDir,
    stderr: Arc<Mutex<Vec<String>>>,
}

impl Service {
    fn start() -> Service {
        let temp = tempfile::tempdir().expect("tempdir");
        let state_dir = temp.path().join("state");
        let dummy_ort = temp.path().join("ort-dummy");
        std::fs::write(&dummy_ort, b"not a real ONNX Runtime library").unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_bobine-plugin"))
            .arg("--weave-node")
            .env("RUST_BACKTRACE", "1")
            .env("WEAVE_PLUGINS_STATE_DIR", &state_dir)
            .env("ORT_DYLIB_PATH", &dummy_ort)
            .env_remove("BOBINE_PLUGIN_TOKEN")
            .env_remove("SILK_ONNX_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cannot start bobine-plugin --weave-node");
        let stdin = child.stdin.take().expect("no stdin pipe");
        let stdout = child.stdout.take().expect("no stdout pipe");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(frame)) = wire::read_frame(&mut reader as &mut dyn Read) {
                if tx.send(frame).is_err() {
                    break;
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
        Service { child, stdin: Some(stdin), frames: rx, state_dir, _temp: temp, stderr }
    }

    fn send(&mut self, header: Json, payload: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin is closed");
        wire::write_frame(stdin, &header, payload).expect("cannot write frame");
    }

    fn send_frame(&mut self, header: Json) {
        self.send(header, &[]);
    }

    fn recv(&self, timeout: Duration) -> (Json, Vec<u8>) {
        match self.frames.recv_timeout(timeout) {
            Ok(frame) => frame,
            Err(err) => {
                let tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
                panic!("no frame from the service within {timeout:?} ({err}); stderr:\n{tail}");
            }
        }
    }

    fn discovery_path(&self) -> PathBuf {
        self.state_dir.join("bobine.json")
    }

    fn discovery(&self) -> Json {
        let text = std::fs::read_to_string(self.discovery_path()).expect("discovery record");
        serde_json::from_str(&text).expect("discovery record is JSON")
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
        panic!("the service did not exit within {timeout:?}; stderr:\n{tail}");
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn output<'a>(outputs: &'a [(String, Value)], name: &str) -> &'a Value {
    outputs.iter().find(|(key, _)| key == name).map(|(_, value)| value).unwrap_or_else(|| {
        panic!("no output {name:?} in {:?}", outputs.iter().map(|(k, _)| k).collect::<Vec<_>>())
    })
}

fn compute_values(path: &Path, output_dir: &str) -> (Json, Vec<u8>) {
    let mut outgoing = Outgoing::new();
    let inputs = vec![
        ("path".to_string(), Value::Text(path.to_string_lossy().into_owned())),
        ("output_dir".to_string(), Value::Text(output_dir.to_string())),
    ];
    let values = outgoing.values(&inputs).expect("encode inputs");
    (values, outgoing.payload)
}

#[test]
fn service_handshakes_describes_and_publishes_discovery() {
    let mut service = Service::start();
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello", "{hello}");
    assert_eq!(hello["revision"], "weave-node 2.0", "{hello}");
    assert_eq!(hello["crate"], "bobine-plugin", "{hello}");
    assert_eq!(hello["version"], "0.2.0", "{hello}");
    assert_eq!(hello["pid"], service.child.id(), "{hello}");
    assert_eq!(hello["contracts"], json!({}), "{hello}");

    service.send_frame(json!({"op": "describe"}));
    let (declarations, _) = service.recv(Duration::from_secs(30));
    assert_eq!(declarations["op"], "declarations", "{declarations}");
    let list = declarations["declarations"].as_array().expect("declarations[]");
    assert_eq!(list.len(), 1, "{declarations}");
    let decl = &list[0];
    assert_eq!(decl["format"], "weave-declaration-2");
    assert_eq!(decl["kind"], "bobine.convert");
    assert_eq!(decl["module"], "bobine-plugin");
    assert_eq!(decl["execution"], "threaded");
    assert_eq!(decl["capabilities"], json!(["fs", "threads", "gpu"]));
    assert_eq!(decl["state"]["api"], 2);
    let inputs: Vec<&str> =
        decl["ports"]["inputs"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(inputs, ["path", "output_dir", "settings"]);
    let outputs: Vec<&str> =
        decl["ports"]["outputs"].as_array().unwrap().iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(
        outputs,
        ["markdown", "md_path", "assets_dir", "assets", "data_files", "page_count", "image_count"]
    );
    assert_eq!(decl["ports"]["inputs"][0]["type"], "filepath");
    assert_eq!(decl["ports"]["outputs"][1]["type"], "filepath");
    let controls = decl["controls"].as_array().expect("controls[]");
    assert!(controls.iter().any(|c| c["name"] == "path" && c["kind"] == "path"));
    assert!(controls.iter().any(|c| c["name"] == "output_dir" && c["mode"] == "folder"));
    assert!(controls.iter().any(|c| c["name"] == "settings" && c["multiline"] == true));
    assert!(controls.iter().any(|c| c["name"] == "preview" && c["format"] == "markdown"));
    assert!(controls.iter().any(|c| c["name"] == "progress" && c["kind"] == "progress"));

    // The discovery record is published after the bind and before the loop
    // answers, and the loopback HTTP host answers `/health`.
    let record = service.discovery();
    assert_eq!(record["pid"], service.child.id());
    assert_eq!(record["version"], "0.2.0");
    let url = record["url"].as_str().expect("discovery url");
    assert!(url.starts_with("http://127.0.0.1:"), "{record}");
    let address = url.trim_start_matches("http://");
    let answer = harness::http_get(address, "/health").expect("GET /health");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let health = answer.json();
    assert_eq!(health["engine"], "bobine", "{health}");
    assert_eq!(health["ort_source"], "env", "{health}");
    assert_eq!(health["auth"], "none", "{health}");
    assert_eq!(health["exposed"], false, "{health}");

    // Weave owns the process lifetime in service mode: `/admin/shutdown` is
    // refused and the service keeps serving until `bye`.
    let refused = harness::http_post(address, "/admin/shutdown", "{}").expect("POST /admin/shutdown");
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert!(
        refused.json()["error"].as_str().unwrap_or_default().contains("service mode"),
        "{}",
        refused.body
    );
    assert_eq!(harness::http_get(address, "/health").expect("health after refusal").status, 200);

    service.send_frame(json!({"op": "bye"}));
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
    assert!(!service.discovery_path().exists(), "discovery is removed on a clean exit");
}

#[test]
fn service_runs_sync_and_detached_compute_and_serves_http() {
    let mut service = Service::start();
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let fixture = harness::fixture("notes.md");
    let expected = std::fs::read_to_string(&fixture).expect("fixture");
    let out_root = tempfile::tempdir().expect("tempdir");

    // Sync compute: progress/display frames precede the result.
    let sync_dir = out_root.path().join("sync");
    let (inputs, payload) = compute_values(&fixture, &sync_dir.to_string_lossy());
    service.send(
        json!({
            "op": "compute",
            "kind": "bobine.convert",
            "inputs": inputs,
            "params": {"settings": "{\"routing_mode\":\"never\"}"},
            "state": null,
        }),
        &payload,
    );
    let (result, payload) = loop {
        let frame = service.recv(Duration::from_secs(60));
        if frame.0["op"] == "result" || frame.0["op"] == "error" {
            break frame;
        }
        assert!(
            matches!(
                frame.0["op"].as_str(),
                Some("progress" | "display" | "status" | "stream" | "pulse" | "set_state")
            ),
            "unexpected frame before result: {}",
            frame.0
        );
    };
    assert_eq!(result["op"], "result", "{result}");
    let outputs = wire::read_values(&result["outputs"], &payload).expect("result outputs");
    assert_eq!(output(outputs.as_slice(), "markdown"), &Value::Text(expected.clone()));
    let md_path = match output(outputs.as_slice(), "md_path") {
        Value::Text(path) => PathBuf::from(path),
        other => panic!("md_path: {other:?}"),
    };
    assert_eq!(md_path, sync_dir.join("notes.md"));
    assert!(md_path.is_file());
    assert_eq!(output(outputs.as_slice(), "page_count"), &Value::Int(0));
    assert_eq!(output(outputs.as_slice(), "image_count"), &Value::Int(0));
    assert!(matches!(output(outputs.as_slice(), "assets"), Value::Json(Json::Array(_))));
    assert!(matches!(output(outputs.as_slice(), "data_files"), Value::Json(Json::Array(_))));

    // Detached compute: detached, then instance-tagged progress/display, then
    // finished with outputs.
    let detached_dir = out_root.path().join("detached");
    let (inputs, payload) = compute_values(&fixture, &detached_dir.to_string_lossy());
    service.send(
        json!({
            "op": "compute",
            "kind": "bobine.convert",
            "instance": 7,
            "can_detach": true,
            "inputs": inputs,
            "params": {"settings": "{\"routing_mode\":\"never\"}"},
            "state": null,
        }),
        &payload,
    );
    let (detached, _) = service.recv(Duration::from_secs(30));
    assert_eq!(detached["op"], "detached", "{detached}");
    assert_eq!(detached["instance"], 7);
    let mut saw_progress = false;
    let (finished, payload) = loop {
        let frame = service.recv(Duration::from_secs(60));
        assert_eq!(frame.0["instance"], 7, "detached frames are instance-tagged: {}", frame.0);
        if frame.0["op"] == "finished" {
            break frame;
        }
        if frame.0["op"] == "progress" {
            saw_progress = true;
        }
    };
    assert!(saw_progress, "the detached run reported progress");
    assert!(finished.get("error").is_none(), "detached failed: {finished}");
    let outputs = wire::read_values(&finished["outputs"], &payload).expect("finished outputs");
    assert_eq!(output(outputs.as_slice(), "markdown"), &Value::Text(expected.clone()));
    let md_path = match output(outputs.as_slice(), "md_path") {
        Value::Text(path) => PathBuf::from(path),
        other => panic!("md_path: {other:?}"),
    };
    assert_eq!(md_path, detached_dir.join("notes.md"));
    assert!(md_path.is_file());

    // The same service's loopback HTTP wire converts too.
    let record = service.discovery();
    let address = record["url"].as_str().expect("url").trim_start_matches("http://").to_string();
    let http_dir = out_root.path().join("http");
    let request = format!(
        r#"{{"path": "{}", "output_dir": "{}", "settings": {{"routing_mode": "never"}}}}"#,
        fixture.display().to_string().replace('\\', "\\\\"),
        http_dir.display().to_string().replace('\\', "\\\\")
    );
    let answer = harness::http_post(&address, "/v1/convert", &request).expect("POST /v1/convert");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let last: Json = serde_json::from_str(answer.body.lines().rfind(|l| !l.trim().is_empty()).unwrap())
        .expect("last line is JSON");
    assert_eq!(last["document"], true, "{last}");
    assert_eq!(PathBuf::from(last["md_path"].as_str().unwrap()), http_dir.join("notes.md"));

    service.send_frame(json!({"op": "bye"}));
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
    assert!(!service.discovery_path().exists());
}

#[test]
fn service_exits_cleanly_on_stdin_eof_and_removes_discovery() {
    let mut service = Service::start();
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    assert!(service.discovery_path().is_file(), "discovery is published before the loop answers");
    service.close_stdin();
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
    assert!(!service.discovery_path().exists(), "EOF is a clean stop");
}
