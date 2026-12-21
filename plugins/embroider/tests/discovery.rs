//! Discovery-file tests: a standalone host publishes a record, a stale record
//! is ignored, `--reuse` joins a healthy host, and a clean exit removes it.

mod harness;

use std::time::Duration;

use harness::Host;

const EMBED: &str = "google/embeddinggemma-2";

/// Wait for *path* to exist and parse it as JSON.
fn wait_for_record(path: &std::path::Path) -> serde_json::Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(bytes) = std::fs::read(path) {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                return value;
            }
        }
        assert!(std::time::Instant::now() < deadline, "discovery record {} never appeared", path.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_standalone_host_publishes_a_discovery_record_and_removes_it_on_exit() {
    let dir = tempfile::tempdir().expect("state tempdir");
    let state = dir.path().to_string_lossy().into_owned();
    let mut host = Host::start_with(
        &["--listen", "127.0.0.1:0", "--device", "cpu", "--model", EMBED],
        &[("WEAVE_PLUGINS_STATE_DIR", &state)],
    );

    let path = dir.path().join("embroider.json");
    let record = wait_for_record(&path);
    assert_eq!(record["url"], host.url);
    assert_eq!(record["pid"], host.pid);
    assert_eq!(record["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(record["engine_version"], "0.17.1");
    assert!(record.as_object().expect("object").contains_key("ort_version"), "{record}");
    assert!(record["started_at"].as_u64().unwrap_or(0) > 0, "{record}");

    let answer = host.post("/admin/shutdown", "{}");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let status = host.wait_exit(Duration::from_secs(30)).expect("host did not stop");
    assert_eq!(status.code(), Some(0));
    assert!(!path.exists(), "clean exit removes the discovery record");
}

#[test]
fn a_second_reuse_start_prints_the_first_hosts_line_and_exits_zero() {
    let dir = tempfile::tempdir().expect("state tempdir");
    let state = dir.path().to_string_lossy().into_owned();
    let host = Host::start_with(
        &["--listen", "127.0.0.1:0", "--device", "cpu", "--model", EMBED],
        &[("WEAVE_PLUGINS_STATE_DIR", &state)],
    );
    let record = wait_for_record(&dir.path().join("embroider.json"));
    assert_eq!(record["url"], host.url);

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_embroider"))
        .args(["--reuse", "--listen", "127.0.0.1:0", "--device", "cpu", "--model", EMBED])
        .env("WEAVE_PLUGINS_STATE_DIR", &state)
        .output()
        .expect("cannot run the second start");
    assert_eq!(output.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|line| !line.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "one announcement line on stdout: {stdout:?}");
    let announcement: serde_json::Value = serde_json::from_str(lines[0]).expect("announcement JSON");
    assert_eq!(announcement, serde_json::json!({"url": host.url, "pid": host.pid}));
}

#[test]
fn a_stale_record_does_not_stop_a_reuse_start() {
    let dir = tempfile::tempdir().expect("state tempdir");
    let state = dir.path().to_string_lossy().into_owned();
    // A pid that is certainly not alive.
    std::fs::write(
        dir.path().join("embroider.json"),
        r#"{"url":"http://127.0.0.1:1","pid":4294967295,"version":"0.0.0","ort_version":null,"started_at":1}"#,
    )
    .expect("write stale record");

    let host = Host::start_with(
        &["--reuse", "--listen", "127.0.0.1:0", "--device", "cpu", "--model", EMBED],
        &[("WEAVE_PLUGINS_STATE_DIR", &state)],
    );
    assert_ne!(host.url, "http://127.0.0.1:1");
    let record = wait_for_record(&dir.path().join("embroider.json"));
    assert_eq!(record["url"], host.url);
    assert_eq!(record["pid"], host.pid);
}

#[test]
fn a_live_pid_whose_health_does_not_answer_is_stale() {
    let dir = tempfile::tempdir().expect("state tempdir");
    let state = dir.path().to_string_lossy().into_owned();
    // A closed loopback port: the test process's own pid is alive, but nothing
    // answers `/health` there.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let closed = listener.local_addr().expect("addr");
    drop(listener);
    let stale = serde_json::json!({
        "url": format!("http://{closed}"),
        "pid": std::process::id(),
        "version": "0.0.0",
        "ort_version": null,
        "started_at": 1,
    });
    std::fs::write(dir.path().join("embroider.json"), stale.to_string()).expect("write stale record");

    let host = Host::start_with(
        &["--reuse", "--listen", "127.0.0.1:0", "--device", "cpu", "--model", EMBED],
        &[("WEAVE_PLUGINS_STATE_DIR", &state)],
    );
    assert_ne!(host.url, format!("http://{closed}"));
    let record = wait_for_record(&dir.path().join("embroider.json"));
    assert_eq!(record["pid"], host.pid);
}
