//! weave-node 2.0 service-mode tests: the handshake, discovery file, HTTP wire
//! and clean shutdown on `bye` and on closed stdin.

mod harness;

use std::io::{BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// One weave-node frame: 4-byte LE header length, header JSON, 8-byte LE
/// payload length, payload.
fn read_frame(reader: &mut BufReader<ChildStdout>) -> Value {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len).expect("frame header length");
    let mut header = vec![0u8; u32::from_le_bytes(len) as usize];
    reader.read_exact(&mut header).expect("frame header");
    let mut plen = [0u8; 8];
    reader.read_exact(&mut plen).expect("frame payload length");
    let mut payload = vec![0u8; u64::from_le_bytes(plen) as usize];
    reader.read_exact(&mut payload).expect("frame payload");
    serde_json::from_slice(&header).expect("frame header JSON")
}

fn write_frame(stdin: &mut ChildStdin, header: &Value) {
    let text = header.to_string();
    stdin.write_all(&(text.len() as u32).to_le_bytes()).expect("write header length");
    stdin.write_all(text.as_bytes()).expect("write header");
    stdin.write_all(&0u64.to_le_bytes()).expect("write payload length");
    stdin.flush().expect("flush frame");
}

struct Service {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    state: tempfile::TempDir,
}

impl Service {
    fn start() -> Service {
        Service::spawn(env!("CARGO_BIN_EXE_embroider").as_ref(), |command| {
            command.env("ORT_DYLIB_PATH", harness::stub_ort());
        })
    }

    fn spawn(program: &std::path::Path, set: impl FnOnce(&mut Command)) -> Service {
        let state = tempfile::tempdir().expect("state tempdir");
        let mut command = Command::new(program);
        set(&mut command);
        let mut child = command
            .arg("--weave-node")
            .env("WEAVE_PLUGINS_STATE_DIR", state.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cannot start embroider --weave-node");
        let stdin = child.stdin.take().expect("stdin pipe");
        let stdout = BufReader::new(child.stdout.take().expect("stdout pipe"));
        Service { child, stdin: Some(stdin), stdout, state }
    }

    fn record_path(&self) -> std::path::PathBuf {
        self.state.path().join("embroider.json")
    }

    fn wait_for_record(&self) -> Value {
        let path = self.record_path();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(bytes) = std::fs::read(&path) {
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    return value;
                }
            }
            assert!(Instant::now() < deadline, "service never wrote {}", path.display());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait().expect("try_wait") {
                Some(status) => return status,
                None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                None => panic!("embroider --weave-node did not exit within {timeout:?}"),
            }
        }
    }
}

fn get_health(url: &str) -> (u16, String) {
    let addr = url.strip_prefix("http://").expect("http url");
    let mut stream = std::net::TcpStream::connect(addr).expect("connect service");
    stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
    stream
        .write_all(format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes())
        .expect("write request");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("read answer");
    let status = raw
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    (status, raw)
}

/// The program alone in a folder, as Weave 0.3.0 starts it, with no plugin
/// installed in *home* and nothing set that leads to a library.
fn lone_copy(home: &std::path::Path) -> (std::path::PathBuf, impl Fn(&mut Command) + '_) {
    let original = std::path::Path::new(env!("CARGO_BIN_EXE_embroider"));
    let folder = home.join("cache");
    std::fs::create_dir_all(&folder).unwrap();
    let copy = folder.join(original.file_name().unwrap());
    std::fs::copy(original, &copy).unwrap();
    let bare = move |command: &mut Command| {
        command.env("HOME", home).env("USERPROFILE", home);
        for name in ["ORT_DYLIB_PATH", "WEAVE_PLUGIN_DIR", "WEAVE_USER_PLUGIN_DIR"] {
            command.env_remove(name);
        }
    };
    (copy, bare)
}

/// What Weave is told in answer to `describe` by a service that cannot run.
fn refusal(mut service: Service) -> String {
    assert_eq!(read_frame(&mut service.stdout)["op"], "hello");
    write_frame(service.stdin.as_mut().expect("stdin"), &json!({"op": "describe"}));
    let reply = read_frame(&mut service.stdout);
    assert_eq!(reply["op"], "error", "{reply}");
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(3));
    reply["message"].as_str().expect("a message").to_string()
}

#[test]
fn a_copy_of_the_program_uses_the_library_of_the_installed_plugin() {
    let home = tempfile::tempdir().expect("tempdir");
    let (copy, bare) = lone_copy(home.path());
    let install = home.path().join(".weave/plugins/opticswolf/embroider");
    let shipped = plugin_common::test_support::stub_onnx_runtime(&install.join("bin"), "1.28.0");
    let elsewhere = home.path().join("elsewhere");
    let told = plugin_common::test_support::stub_onnx_runtime(&elsewhere.join("bin"), "1.29.0");

    let served = |service: Service| {
        let record = service.wait_for_record();
        let (_, raw) = get_health(record["url"].as_str().expect("url"));
        let body = raw.split_once("\r\n\r\n").expect("a body").1;
        let health: Value = serde_json::from_str(body).expect("health is JSON");
        assert_eq!(record["ort_version"], health["ort_version"]);
        let library = health["ort_dylib"].as_str().expect("ort_dylib").to_string();
        (std::fs::canonicalize(library).unwrap(), health["ort_version"].clone())
    };
    let found = served(Service::spawn(&copy, &bare));
    assert_eq!(found, (std::fs::canonicalize(shipped).unwrap(), json!("1.28.0")));
    // Where Weave says the plugin is comes before the install layout.
    let found = served(Service::spawn(&copy, |command| {
        bare(command);
        command.env("WEAVE_PLUGIN_DIR", &elsewhere);
    }));
    assert_eq!(found, (std::fs::canonicalize(told).unwrap(), json!("1.29.0")));
}

/// Windows 11 has an ONNX Runtime 1.17 in `System32`, which the system's own
/// search finds: this must not get that far.
#[test]
fn without_a_usable_library_weave_is_told_why() {
    let home = tempfile::tempdir().expect("tempdir");
    let (copy, bare) = lone_copy(home.path());
    let message = refusal(Service::spawn(&copy, &bare));
    assert!(message.contains("ONNX Runtime not found"), "{message}");
    assert!(message.contains("Install the plugin again"), "{message}");

    let old = plugin_common::test_support::stub_onnx_runtime(&home.path().join("old"), "1.17.1");
    let message = refusal(Service::spawn(&copy, |command| {
        bare(command);
        command.env("ORT_DYLIB_PATH", &old);
    }));
    assert!(message.contains("1.17.1") && message.contains("1.28 or newer"), "{message}");
    assert!(message.contains("ORT_DYLIB_PATH"), "{message}");
}

#[test]
fn service_answers_the_weave_node_handshake_serves_http_and_stops_on_bye() {
    let mut service = Service::start();
    let hello = read_frame(&mut service.stdout);
    assert_eq!(hello["op"], "hello", "{hello}");
    assert_eq!(hello["revision"], "weave-node 2.0", "{hello}");
    assert_eq!(hello["pid"], service.child.id(), "{hello}");
    assert_eq!(hello["crate"], env!("CARGO_PKG_NAME"), "{hello}");
    assert_eq!(hello["version"], env!("CARGO_PKG_VERSION"), "{hello}");
    assert_eq!(hello["contracts"], json!({}), "{hello}");

    // No node kinds: `describe` answers an empty declarations list.
    {
        let stdin = service.stdin.as_mut().expect("stdin");
        write_frame(stdin, &json!({"op": "describe"}));
    }
    let declarations = read_frame(&mut service.stdout);
    assert_eq!(declarations["op"], "declarations", "{declarations}");
    assert_eq!(declarations["declarations"], json!([]), "{declarations}");

    // The service binds a loopback port itself and publishes it in discovery.
    let record = service.wait_for_record();
    let url = record["url"].as_str().expect("record url").to_string();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert_eq!(record["pid"], service.child.id());
    assert_eq!(record["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(record["engine_version"], "0.17.1");

    let (status, answer) = get_health(&url);
    assert_eq!(status, 200, "{answer}");
    assert!(answer.contains("\"engine\":\"embroider\""), "{answer}");

    // The host unloading the set sends `bye`: clean exit, record removed.
    {
        let stdin = service.stdin.as_mut().expect("stdin");
        write_frame(stdin, &json!({"op": "bye"}));
    }
    let status = service.wait_exit(Duration::from_secs(30));
    assert_eq!(status.code(), Some(0), "bye is a clean stop");
    assert!(!service.record_path().exists(), "clean stop removes the discovery record");
}

#[test]
fn service_stops_cleanly_when_its_stdin_closes() {
    let mut service = Service::start();
    let hello = read_frame(&mut service.stdout);
    assert_eq!(hello["op"], "hello", "{hello}");
    let _ = service.wait_for_record();
    // Closing the pipe is how a crashed or unloaded host goes away.
    drop(service.stdin.take());
    let status = service.wait_exit(Duration::from_secs(30));
    assert_eq!(status.code(), Some(0), "closed stdin is a clean stop");
    assert!(!service.record_path().exists(), "clean stop removes the discovery record");
}
