//! One gated live test against a locally built `embroider` binary.
//!
//! Off by default. Run with:
//! `BROCART_LIVE_EMBROIDER=1 cargo test -p brocart-plugin --test live -- --nocapture`
//!
//! The binary is found at `BROCART_LIVE_EMBROIDER_BIN`, `BROCART_EMBROIDER`,
//! or `target/{debug,release}/embroider(.exe)`.

mod harness;

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use harness::{Host, StubEmbroider};
use serde_json::{json, Value as Json};

struct LiveEmbroider {
    child: Child,
    url: String,
    pid: u32,
    _state: tempfile::TempDir,
}

impl LiveEmbroider {
    fn start(binary: &PathBuf) -> LiveEmbroider {
        let state = tempfile::tempdir().expect("embroider state dir");
        let mut child = Command::new(binary)
            .args(["--listen", "127.0.0.1:0", "--idle", "0"])
            .env("WEAVE_PLUGINS_STATE_DIR", state.path())
            .env("RUST_BACKTRACE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start locally built embroider");
        let stdout = child.stdout.take().expect("embroider stdout");
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).expect("read embroider announcement");
        let announcement: Json = serde_json::from_str(line.trim())
            .unwrap_or_else(|err| panic!("embroider announcement is not JSON ({err}): {line:?}"));
        let url = announcement["url"].as_str().expect("embroider url").to_string();
        let pid = announcement["pid"].as_u64().expect("embroider pid") as u32;
        // Wait for /health.
        let address = url.trim_start_matches("http://");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(answer) = harness::http_get(address, "/health") {
                if answer.status == 200 {
                    break;
                }
            }
            assert!(std::time::Instant::now() < deadline, "embroider did not answer /health");
            std::thread::sleep(Duration::from_millis(50));
        }
        LiveEmbroider { child, url, pid, _state: state }
    }
}

impl Drop for LiveEmbroider {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_binary() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("BROCART_LIVE_EMBROIDER_BIN")
        .or_else(|| std::env::var_os("BROCART_EMBROIDER"))
        .filter(|value| !value.is_empty())
    {
        let path = PathBuf::from(raw);
        if path.is_file() {
            return Some(path);
        }
    }
    let exe = if cfg!(windows) { "embroider.exe" } else { "embroider" };
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .expect("workspace root")
        .to_path_buf();
    for profile in ["debug", "release"] {
        let candidate = root.join("target").join(profile).join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[test]
fn live_embeddings_come_from_a_locally_built_embroider() {
    let gate = std::env::var("BROCART_LIVE_EMBROIDER").unwrap_or_default();
    if gate.is_empty() || gate == "0" {
        eprintln!("skipping live embroider test: set BROCART_LIVE_EMBROIDER=1 to run it");
        return;
    }
    let binary = find_binary().expect(
        "BROCART_LIVE_EMBROIDER is set but no locally built embroider binary was found \
         (build it with `cargo build -p embroider-plugin` or set BROCART_LIVE_EMBROIDER_BIN)",
    );
    eprintln!("live embroider binary: {}", binary.display());
    let embroider = LiveEmbroider::start(&binary);

    let stub = StubEmbroider::start();
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    // Replace the stub discovery record with the live embroider host's URL.
    let mut record =
        plugin_common::discovery::ServiceRecord::new(embroider.url.clone(), embroider.pid, "0.2.0");
    record.engine_version = Some("0.17.1".to_string());
    plugin_common::discovery::write_record_in(&host.state_dir, "embroider", &record)
        .expect("publish live embroider discovery");

    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("graph.db").to_string_lossy().into_owned();
    let handle = host.post(
        "/graphs/ensure",
        &json!({"db_path": db, "model_id": "google/embeddinggemma-2", "embedding_dim": 512}).to_string(),
    );
    assert_eq!(handle.status, 200, "{}", handle.body);

    let ingest = host.rpc(
        "brocart.ingest",
        json!({
            "db_path": db,
            "kind": "thoughts",
            "thoughts": "Glaciers carve valleys and leave moraines behind.",
            "title": "Glacier",
            "topic": "geology",
        }),
    );
    assert!(ingest["concept_id"].as_str().is_some(), "{ingest}");
    assert_eq!(stub.embed_requests(), 0, "live test must not use the stub");

    let search = host.rpc(
        "brocart.search",
        json!({
            "db_path": db,
            "query": "glaciers carve valleys moraines",
            "target": "chunks",
            "rank": "none",
            "limit": 5,
        }),
    );
    let hits = search.as_array().expect("hits");
    assert!(!hits.is_empty(), "{search}");
    assert!(hits.iter().any(|hit| hit.to_string().to_lowercase().contains("glacier")), "{search}");

    // Rerank goes through embroider's cross-encoder lane (the graph opened
    // with the default mmarco reranker model loaded on the same host).
    let beta = host.rpc(
        "brocart.ingest",
        json!({
            "db_path": db,
            "kind": "thoughts",
            "thoughts": "Rivers meander across floodplains and deposit sediment.",
            "title": "River",
            "topic": "geology",
        }),
    );
    assert!(beta["concept_id"].as_str().is_some(), "{beta}");
    let reranked = host.rpc(
        "brocart.search",
        json!({
            "db_path": db,
            "query": "glaciers carve valleys moraines",
            "target": "concepts",
            "rank": "cross",
            "limit": 5,
        }),
    );
    let rows = reranked.as_array().expect("reranked concepts");
    assert!(!rows.is_empty(), "{reranked}");
    assert!(rows.iter().all(|row| row.get("cross_score").is_some()), "{reranked}");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}
