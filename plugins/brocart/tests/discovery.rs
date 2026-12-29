//! Discovery tests: a second standalone start finds the first and exits; a
//! service-mode host publishes the same record for standalone clients.

mod harness;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use harness::{Host, StubEmbroider};
use serde_json::{json, Value as Json};

#[test]
fn a_second_standalone_start_reuses_the_first_and_exits() {
    let stub = StubEmbroider::start();
    let mut first = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);

    let mut second = Command::new(env!("CARGO_BIN_EXE_brocart"))
        .args(["--listen", "127.0.0.1:0"])
        .env("WEAVE_PLUGINS_STATE_DIR", &first.state_dir)
        .env("RUST_BACKTRACE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start second brocart");
    let mut line = String::new();
    let stdout = second.stdout.take().expect("second stdout");
    BufReader::new(stdout).read_line(&mut line).expect("read second announcement");
    let announcement: Json = serde_json::from_str(line.trim())
        .unwrap_or_else(|err| panic!("second announcement is not JSON ({err}): {line:?}"));
    assert_eq!(announcement["url"], Json::String(first.url.clone()), "{announcement}");
    assert_eq!(announcement["pid"], first.pid, "{announcement}");

    let status = second.wait().expect("wait second");
    assert_eq!(status.code(), Some(0), "second start exits cleanly after announcing the first");

    // The first host is still the owner and still answers.
    let health = first.get("/health").json();
    assert_eq!(health["ok"], true, "{health}");
    assert_eq!(first.discovery().expect("record")["pid"], first.pid);

    // An explicit port with --reuse also finds the first.
    let output = Command::new(env!("CARGO_BIN_EXE_brocart"))
        .args(["--listen", "127.0.0.1:0", "--reuse"])
        .env("WEAVE_PLUGINS_STATE_DIR", &first.state_dir)
        .stdin(Stdio::null())
        .output()
        .expect("run --reuse");
    assert_eq!(output.status.code(), Some(0));
    let reused: Json = serde_json::from_slice(&output.stdout).expect("--reuse announcement");
    assert_eq!(reused["url"], Json::String(first.url.clone()), "{reused}");
    assert_eq!(reused["pid"], first.pid, "{reused}");

    let status = first.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
    assert!(!first.discovery_path().exists());
}

#[test]
fn a_service_child_publishes_the_same_discovery_record() {
    mod service {
        use std::io::{BufReader, Read};
        use std::process::{Child, ChildStdin, Command, Stdio};
        use std::sync::mpsc::{self, Receiver};
        use std::thread;
        use std::time::Duration;

        use serde_json::Value as Json;
        use weave_node::wire;

        pub struct Service {
            pub child: Child,
            pub stdin: Option<ChildStdin>,
            frames: Receiver<(Json, Vec<u8>)>,
        }

        impl Service {
            pub fn start(state_dir: &std::path::Path) -> Service {
                let mut child = Command::new(env!("CARGO_BIN_EXE_brocart"))
                    .arg("--weave-node")
                    .env("RUST_BACKTRACE", "1")
                    .env("WEAVE_PLUGINS_STATE_DIR", state_dir)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .expect("start brocart --weave-node");
                let stdin = child.stdin.take().expect("stdin");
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
                Service { child, stdin: Some(stdin), frames: rx }
            }

            pub fn recv(&self, timeout: Duration) -> (Json, Vec<u8>) {
                self.frames.recv_timeout(timeout).expect("service frame")
            }

            pub fn send(&mut self, header: Json) {
                let stdin = self.stdin.as_mut().expect("stdin");
                wire::write_frame(stdin, &header, &[]).expect("write frame");
            }
        }

        impl Drop for Service {
            fn drop(&mut self) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let state_dir = temp.path().join("state");
    let mut service = service::Service::start(&state_dir);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello", "{hello}");

    let record_path = state_dir.join("brocart.json");
    let record: Json =
        serde_json::from_str(&std::fs::read_to_string(&record_path).expect("service publishes brocart.json"))
            .expect("record JSON");
    assert_eq!(record["pid"], service.child.id(), "{record}");
    assert_eq!(record["version"], env!("CARGO_PKG_VERSION"), "{record}");
    assert_eq!(record["engine_version"], "0.21.5", "{record}");
    let url = record["url"].as_str().expect("record url");
    let address = url.trim_start_matches("http://");
    let answer = harness::http_get(address, "/health").expect("GET service /health");
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(answer.json()["engine"], "brocart");

    // A standalone start with the same state dir finds the service and exits.
    let output = Command::new(env!("CARGO_BIN_EXE_brocart"))
        .args(["--listen", "127.0.0.1:0"])
        .env("WEAVE_PLUGINS_STATE_DIR", &state_dir)
        .stdin(Stdio::null())
        .output()
        .expect("run standalone against service");
    assert_eq!(output.status.code(), Some(0));
    let reused: Json = serde_json::from_slice(&output.stdout).expect("standalone announcement");
    assert_eq!(reused["url"], Json::String(url.to_string()), "{reused}");
    assert_eq!(reused["pid"], service.child.id(), "{reused}");

    service.send(json!({"op": "bye"}));
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = service.child.try_wait().expect("try_wait") {
            assert_eq!(status.code(), Some(0));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "service did not exit");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!record_path.exists(), "discovery is removed on a clean service exit");
}
