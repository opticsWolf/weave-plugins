//! weave-node 2.0 service tests: handshake, declarations, every `brocart.*`
//! kind, detached re-embed, RPC frames and clean shutdown with discovery
//! cleanup.

mod harness;

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use harness::{db_path, StubEmbroider};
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
    fn start(stub: &StubEmbroider) -> Service {
        Service::start_with_env(stub, &[])
    }

    fn start_with_env(stub: &StubEmbroider, env: &[(&str, &str)]) -> Service {
        let temp = tempfile::tempdir().expect("tempdir");
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        stub.publish_discovery(&state_dir);
        let mut command = Command::new(env!("CARGO_BIN_EXE_brocart"));
        command
            .arg("--weave-node")
            .arg("--idle-exit")
            .arg("0")
            .env("RUST_BACKTRACE", "1")
            .env("WEAVE_PLUGINS_STATE_DIR", &state_dir)
            .env_remove("BROCART_EMBROIDER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("cannot start brocart --weave-node");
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
                    if kept.len() > 80 {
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
        self.state_dir.join("brocart.json")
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

    /// Send a compute frame and read until its terminal `result`/`error`.
    fn compute(
        &mut self,
        kind: &str,
        inputs: Vec<(String, Value)>,
        params: Json,
        instance: u64,
        can_detach: bool,
    ) -> (Json, Vec<u8>) {
        let mut outgoing = Outgoing::new();
        let encoded = outgoing.values(&inputs).expect("encode inputs");
        self.send(
            json!({
                "op": "compute",
                "kind": kind,
                "inputs": encoded,
                "params": params,
                "state": null,
                "instance": instance,
                "can_detach": can_detach,
            }),
            &outgoing.payload,
        );
        loop {
            let frame = self.recv(Duration::from_secs(120));
            if matches!(frame.0["op"].as_str(), Some("result" | "error" | "detached")) {
                return frame;
            }
            assert!(
                matches!(
                    frame.0["op"].as_str(),
                    Some("progress" | "display" | "status" | "stream" | "pulse" | "set_state")
                ),
                "unexpected frame before result: {}",
                frame.0
            );
        }
    }

    fn compute_ok(&mut self, kind: &str, inputs: Vec<(String, Value)>, params: Json) -> Vec<(String, Value)> {
        let (frame, payload) = self.compute(kind, inputs, params, 0, false);
        assert_eq!(frame["op"], "result", "{kind} failed: {frame}");
        wire::read_values(&frame["outputs"], &payload).expect("result outputs")
    }

    fn compute_ok_with_displays(
        &mut self,
        kind: &str,
        inputs: Vec<(String, Value)>,
        params: Json,
    ) -> (Vec<(String, Value)>, Vec<Json>) {
        let mut outgoing = Outgoing::new();
        let encoded = outgoing.values(&inputs).expect("encode inputs");
        self.send(
            json!({
                "op": "compute",
                "kind": kind,
                "inputs": encoded,
                "params": params,
                "state": null,
                "instance": 0,
                "can_detach": false,
            }),
            &outgoing.payload,
        );
        let mut displays = Vec::new();
        loop {
            let (frame, payload) = self.recv(Duration::from_secs(120));
            match frame["op"].as_str() {
                Some("result") => {
                    let outputs = wire::read_values(&frame["outputs"], &payload).expect("result outputs");
                    return (outputs, displays);
                }
                Some("display") => displays.push(frame),
                Some("progress" | "status" | "stream" | "pulse" | "set_state") => {}
                _ => panic!("{kind} failed or sent unexpected frame: {frame}"),
            }
        }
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

fn output_json(outputs: &[(String, Value)], name: &str) -> Json {
    output(outputs, name).to_json()
}

#[test]
fn service_handshakes_describes_and_publishes_discovery() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello", "{hello}");
    assert_eq!(hello["revision"], "weave-node 2.0", "{hello}");
    assert_eq!(hello["crate"], "brocart-plugin", "{hello}");
    assert_eq!(hello["version"], env!("CARGO_PKG_VERSION"), "{hello}");
    assert_eq!(hello["pid"], service.child.id(), "{hello}");
    assert_eq!(hello["contracts"], json!({"okf-ops": "1"}), "{hello}");

    service.send_frame(json!({"op": "describe"}));
    let (declarations, _) = service.recv(Duration::from_secs(30));
    assert_eq!(declarations["op"], "declarations", "{declarations}");
    let list = declarations["declarations"].as_array().expect("declarations[]");
    let kinds: Vec<&str> = list.iter().filter_map(|d| d["kind"].as_str()).collect();
    assert_eq!(
        kinds,
        [
            "brocart.knowledge_graph",
            "brocart.okf_query",
            "brocart.okf_ingest",
            "brocart.search",
            "brocart.concepts",
            "brocart.chunks",
            "brocart.reembed",
        ]
    );
    for decl in list {
        let kind = decl["kind"].as_str().unwrap();
        assert_eq!(decl["format"], "weave-declaration-2", "{kind}");
        assert_eq!(decl["module"], "brocart-plugin", "{kind}");
        assert_eq!(decl["execution"], "threaded", "{kind}");
        assert_eq!(decl["state"]["api"], 2, "{kind}");
        assert!(decl["state"]["signature"].as_str().unwrap_or_default().starts_with("sha256:"), "{kind}");
        assert!(decl["effects"].is_object(), "{kind}: effects");
        let controls = decl["controls"].as_array().expect("controls[]");
        for control in controls {
            if control["kind"] == "choice" {
                let options = control["options"].as_array().expect("choice options");
                assert!(!options.is_empty(), "{kind}: choice without options");
                for option in options {
                    let value = option["value"].as_str().expect("option token");
                    assert!(
                        value.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                        "{kind}: option {value:?} is not a token"
                    );
                }
            }
        }
    }

    // The discovery record is published after the bind and before the loop
    // answers; the loopback HTTP host answers `/health`.
    let record = service.discovery();
    assert_eq!(record["pid"], service.child.id());
    assert_eq!(record["version"], env!("CARGO_PKG_VERSION"));
    let url = record["url"].as_str().expect("discovery url");
    assert!(url.starts_with("http://127.0.0.1:"), "{record}");
    let address = url.trim_start_matches("http://");
    let answer = harness::http_get(address, "/health").expect("GET /health");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let health = answer.json();
    assert_eq!(health["engine"], "brocart", "{health}");
    assert_eq!(health["exposed"], false, "{health}");

    // Weave owns the process lifetime in service mode: an HTTP shutdown is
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
fn every_kind_computes_through_the_graph_owner_and_stub_embroider() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);

    // brocart.knowledge_graph opens and serves the graph.
    let graph = service.compute_ok(
        "brocart.knowledge_graph",
        vec![],
        json!({
            "db_path": db,
            "embedding_dim": "512",
            "model_id": "google/embeddinggemma-2",
        }),
    );
    let handle = output_json(&graph, "knowledge");
    assert_eq!(handle["db_path"], Json::String(db.clone()), "{handle}");
    assert_eq!(handle["embedding_dim"], 512, "{handle}");
    assert_eq!(handle["model_id"], "google/embeddinggemma-2", "{handle}");
    let url = output_json(&graph, "url");
    assert!(url.as_str().unwrap_or("").starts_with("http://127.0.0.1:"), "{url}");
    assert_eq!(stub.admin_loads(), 3, "one /admin/load per lane: text, image, rerank");

    // brocart.okf_ingest stores text and reports what it took.
    let ingest = service.compute_ok(
        "brocart.okf_ingest",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            (
                "sources".to_string(),
                Value::Json(json!([{
                    "text": "Sea otters float on their backs and eat sea urchins.",
                    "title": "Sea Otter",
                    "tags": ["sea", "otter"]
                }])),
            ),
        ],
        json!({"tags": "wildlife", "namespace": "animals"}),
    );
    assert_eq!(output(&ingest, "ingested_count"), &Value::Int(1));
    let report = output_json(&ingest, "job_report");
    assert_eq!(report["mode"], "live", "{report}");
    assert_eq!(report["ingested"], 1, "{report}");
    assert_eq!(report["refused"], 0, "{report}");
    let concept_id =
        report["sources"][0]["answer"]["concept_id"].as_str().expect("ingested concept_id").to_string();
    assert!(concept_id.starts_with("thoughts/animals/"), "{concept_id}");
    assert!(stub.embed_requests() >= 1);
    let returned_handle = output_json(&ingest, "knowledge_graph");
    assert_eq!(returned_handle, handle, "the full knowledge_graph handle passes through");

    // brocart.okf_query returns hits and a readable context block.
    let query = service.compute_ok(
        "brocart.okf_query",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("query".to_string(), Value::Text("sea otters sea urchins".to_string())),
        ],
        json!({"mode": "vector", "top_k": 5}),
    );
    let count = output(&query, "count").to_json().as_i64().unwrap_or(0);
    assert!(count >= 1, "query count: {count}");
    let context = output_json(&query, "context_text");
    assert!(context.as_str().unwrap_or("").to_lowercase().contains("sea otter"), "{context}");
    assert!(output(&query, "results").to_json().as_array().is_some_and(|rows| !rows.is_empty()));

    // brocart.search returns raw hits.
    let search = service.compute_ok(
        "brocart.search",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("query".to_string(), Value::Text("sea otters urchins".to_string())),
        ],
        json!({"target": "chunks", "rank": "none", "limit": 5}),
    );
    let hits = output(&search, "hits").to_json();
    assert!(hits.as_array().is_some_and(|rows| !rows.is_empty()), "{hits}");
    assert!(output(&search, "count").to_json().as_i64().unwrap_or(0) >= 1);

    // brocart.concepts reads one concept or lists a directory.
    let concept = service.compute_ok(
        "brocart.concepts",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("concept_id".to_string(), Value::Text(concept_id.clone())),
        ],
        json!({}),
    );
    let concept_json = output(&concept, "concept").to_json();
    assert_eq!(concept_json["title"], "Sea Otter", "{concept_json}");
    assert_eq!(output(&concept, "count"), &Value::Int(1));

    let listing = service.compute_ok(
        "brocart.concepts",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("directory_id".to_string(), Value::Text("thoughts/animals".to_string())),
        ],
        json!({}),
    );
    let listed = output(&listing, "concepts").to_json();
    assert!(listed.as_array().is_some_and(|rows| !rows.is_empty()), "{listed}");

    // brocart.chunks reads the concept's stored chunks.
    let chunks = service.compute_ok(
        "brocart.chunks",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("concept_id".to_string(), Value::Text(concept_id.clone())),
        ],
        json!({}),
    );
    let chunk_rows = output(&chunks, "chunks").to_json();
    assert!(chunk_rows.as_array().is_some_and(|rows| !rows.is_empty()), "{chunk_rows}");
    assert!(output(&chunks, "count").to_json().as_i64().unwrap_or(0) >= 1);

    // brocart.reembed runs OKFgraph's reembed op (dry run here).
    let reembed = service.compute_ok(
        "brocart.reembed",
        vec![("knowledge_graph".to_string(), Value::Json(handle.clone()))],
        json!({"dry_run": true, "images": "strict"}),
    );
    let report = output_json(&reembed, "report");
    assert_eq!(report["dry_run"], true, "{report}");
    assert!(output(&reembed, "concepts").to_json().as_i64().unwrap_or(0) >= 1);
    assert!(output(&reembed, "chunks").to_json().as_i64().unwrap_or(0) >= 1);

    service.send_frame(json!({"op": "bye"}));
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
    assert!(!service.discovery_path().exists());
}

/// Open a graph in *service* and import *files* (name, markdown) in order, so
/// a link resolves when its target is listed before the file that names it.
fn graph_with_files(service: &mut Service, dir: &TempDir, files: &[(&str, &str)]) -> Json {
    let graph = service.compute_ok(
        "brocart.knowledge_graph",
        vec![],
        json!({"db_path": db_path(dir), "embedding_dim": "512"}),
    );
    let handle = output_json(&graph, "knowledge");
    let paths: Vec<String> = files
        .iter()
        .map(|(name, text)| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).expect("write source");
            path.to_string_lossy().into_owned()
        })
        .collect();
    let ingest = service.compute_ok(
        "brocart.okf_ingest",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("sources".to_string(), Value::Json(json!(paths))),
        ],
        json!({}),
    );
    assert_eq!(output(&ingest, "ingested_count"), &Value::Int(files.len() as i64));
    handle
}

fn ids(rows: &Json) -> Vec<&str> {
    rows.as_array().expect("rows").iter().filter_map(|row| row["id"].as_str()).collect()
}

#[test]
fn graph_mode_returns_the_best_hit_and_the_concepts_it_is_linked_with() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = graph_with_files(
        &mut service,
        &dir,
        &[
            ("urchin.md", "---\ntitle: Urchin\n---\n\nSpiny echinoderm grazing kelp.\n"),
            ("otter.md", "---\ntitle: Otter\n---\n\nFurry mammal floating, eating [shellfish](urchin.md).\n"),
            ("volcano.md", "---\ntitle: Volcano\n---\n\nMolten basalt erupting.\n"),
        ],
    );
    let mut ask = |query: &str, top_k: i64| {
        service.compute_ok(
            "brocart.okf_query",
            vec![
                ("knowledge_graph".to_string(), Value::Json(handle.clone())),
                ("query".to_string(), Value::Text(query.to_string())),
            ],
            json!({"mode": "graph", "top_k": top_k}),
        )
    };

    // Outgoing link: the hit comes first, then what it links to.
    let outputs = ask("furry mammal floating", 5);
    let rows = output_json(&outputs, "results");
    assert_eq!(ids(&rows), ["otter", "urchin"], "{rows}");
    assert_eq!(output(&outputs, "count"), &Value::Int(2));
    assert_eq!(rows[1]["title"], "Urchin", "{rows}");
    assert_eq!(rows[1]["concept_id"], "urchin", "{rows}");
    assert!(rows[1].get("embedding").is_none(), "no vectors in the results");
    let context = output_json(&outputs, "context_text");
    let context = context.as_str().unwrap_or("");
    assert!(context.starts_with("- Otter: "), "{context}");
    assert!(context.contains("- Urchin: Spiny echinoderm grazing kelp."), "{context}");

    // Incoming link.
    let rows = output_json(&ask("spiny echinoderm grazing kelp", 5), "results");
    assert_eq!(ids(&rows), ["urchin", "otter"], "{rows}");

    // top_k bounds the whole list.
    let rows = output_json(&ask("furry mammal floating", 1), "results");
    assert_eq!(ids(&rows), ["otter"], "{rows}");

    // No links: the hit alone.
    let rows = output_json(&ask("molten basalt erupting", 5), "results");
    assert_eq!(ids(&rows), ["volcano"], "{rows}");
}

#[test]
fn cross_rank_reranks_chunks_and_concepts_and_names_the_fix_for_images() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = graph_with_files(
        &mut service,
        &dir,
        &[("alpha.md", "Shared words alpha.\n"), ("beta.md", "Shared words beta.\n")],
    );
    let inputs = vec![
        ("knowledge_graph".to_string(), Value::Json(handle)),
        ("query".to_string(), Value::Text("shared words".to_string())),
    ];

    for target in ["chunks", "concepts"] {
        let before = stub.rerank_requests();
        let outputs = service.compute_ok(
            "brocart.search",
            inputs.clone(),
            json!({"target": target, "rank": "cross", "limit": 5}),
        );
        let hits = output_json(&outputs, "hits");
        assert_eq!(ids(&hits), ["beta", "alpha"], "{target}: {hits}");
        assert!(hits[0]["cross_score"].is_number(), "{target}: {hits}");
        assert_eq!(stub.rerank_requests(), before + 1, "{target}");
    }

    let (frame, _) =
        service.compute("brocart.search", inputs, json!({"target": "images", "rank": "cross"}), 0, false);
    assert_eq!(frame["op"], "error", "{frame}");
    let text = frame.to_string();
    assert!(text.contains("set 'rank' to 'auto' or 'none'"), "{text}");
    assert!(!text.contains("search was refused"), "refused before the op: {text}");
}

#[test]
fn ingest_only_counts_files_that_were_stored() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let dir = tempfile::tempdir().expect("tempdir");
    let graph = service.compute_ok(
        "brocart.knowledge_graph",
        vec![],
        json!({"db_path": db_path(&dir), "embedding_dim": "512"}),
    );
    let handle = output_json(&graph, "knowledge");

    // (file name, bytes, stored, what the refusal says)
    let cases: [(&str, &[u8], bool, &str); 10] = [
        ("latin1.txt", b"caf\xe9\n", false, "UTF-8"),
        ("front.md", b"---\ntitle: 5\n---\n\nbody\n", false, "front matter"),
        ("binary.pdf", b"%PDF-1.7\n%\xe2\xe3\n\x00\xff", false, "convert it to Markdown"),
        ("renamed.md", b"%PDF-1.4\n%%EOF\n", false, "convert it to Markdown"),
        ("letter.DOCX", b"plain words", false, "convert it to Markdown"),
        ("sheet.txt", b"PK\x03\x04\x14\x00", false, "convert it to Markdown"),
        ("about.md", b"%PDF is how a PDF file starts.\n", true, ""),
        ("empty.md", b"", true, ""),
        ("refs.bib", b"@book{key, title = {A Book}}\n", true, ""),
        ("good.md", b"A plain note.\n", true, ""),
    ];
    let mut paths: Vec<String> = cases
        .iter()
        .map(|(name, bytes, ..)| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("write source");
            path.to_string_lossy().into_owned()
        })
        .collect();
    // The same file again: unchanged since the import just before.
    paths.push(paths[9].clone());

    let outputs = service.compute_ok(
        "brocart.okf_ingest",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle)),
            ("sources".to_string(), Value::Json(json!(paths))),
        ],
        json!({}),
    );
    let report = output_json(&outputs, "job_report");
    let rows = report["sources"].as_array().expect("rows");
    assert_eq!(rows.len(), 11, "{report}");
    for (row, (name, _, stored, says)) in rows.iter().zip(&cases) {
        assert_eq!(row["ok"], *stored, "{name}: {row}");
        if !stored {
            assert!(row["error"].as_str().unwrap_or_default().contains(says), "{name}: {row}");
        }
        // A file refused before the import says so; the rest were imported.
        let refused_first = *says == "convert it to Markdown";
        assert_eq!(row["would"], if refused_first { "refuse" } else { "import" }, "{name}: {row}");
        assert_eq!(row.get("op").is_none(), refused_first, "{name}: {row}");
    }
    assert!(
        rows[0]["error"].as_str().unwrap_or_default().contains("stream did not contain valid UTF-8"),
        "latin1.txt keeps upstream reason: {}",
        rows[0]
    );
    assert!(
        rows[1]["error"].as_str().unwrap_or_default().contains("title must be a string or null, got 5"),
        "front.md keeps upstream reason: {}",
        rows[1]
    );
    assert_eq!(rows[10]["ok"], true, "unchanged file: {report}");
    assert_eq!(output(&outputs, "ingested_count"), &Value::Int(5), "{report}");
    assert_eq!(report["ingested"], 5, "{report}");
    assert_eq!(report["refused"], 6, "{report}");
}

#[test]
fn keyword_query_and_search_retrieval_send_no_embedding_requests() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let dir = tempfile::tempdir().expect("tempdir");
    let handle = graph_with_files(
        &mut service,
        &dir,
        &[
            ("narwhal.md", "---\ntitle: Narwhal\n---\n\nArctic whale with a spiral tusk.\n"),
            ("desert.md", "---\ntitle: Desert\n---\n\nDry sand dunes under the sun.\n"),
        ],
    );

    // Fail every embedding request from here on so keyword mode proves it never
    // calls Embroider during the query.
    stub.set_fail_embed(true);
    let before = stub.embed_requests();

    let query = service.compute_ok(
        "brocart.okf_query",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("query".to_string(), Value::Text("narwhal".to_string())),
        ],
        json!({"mode": "keyword", "top_k": 5}),
    );
    let rows = output_json(&query, "results");
    assert_eq!(ids(&rows), ["narwhal"], "{rows}");
    assert_eq!(stub.embed_requests(), before, "keyword query must not call Embroider");

    let search = service.compute_ok(
        "brocart.search",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("query".to_string(), Value::Text("spiral tusk".to_string())),
        ],
        json!({"target": "concepts", "retrieval": "keyword", "rank": "none", "limit": 5}),
    );
    let hits = output_json(&search, "hits");
    assert_eq!(ids(&hits), ["narwhal"], "{hits}");
    assert_eq!(stub.embed_requests(), before, "keyword search must not call Embroider");

    // Re-enable Embroider to check default hybrid and vector retrieval.
    stub.set_fail_embed(false);
    let before_default = stub.embed_requests();
    let default_search = service.compute_ok(
        "brocart.search",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("query".to_string(), Value::Text("arctic whale".to_string())),
        ],
        json!({"target": "chunks", "limit": 5}),
    );
    assert!(
        !output_json(&default_search, "hits").as_array().unwrap().is_empty(),
        "saved graph without retrieval control defaults to hybrid"
    );
    assert!(stub.embed_requests() > before_default, "default hybrid embeds the query");

    let before_vector = stub.embed_requests();
    let vector_search = service.compute_ok(
        "brocart.search",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            ("query".to_string(), Value::Text("sand dunes".to_string())),
        ],
        json!({"target": "chunks", "retrieval": "vector", "limit": 5}),
    );
    let vector_hits = output_json(&vector_search, "hits");
    assert!(!vector_hits.as_array().unwrap().is_empty(), "{vector_hits}");
    assert!(stub.embed_requests() > before_vector, "vector search embeds the query");

    for bad in ["vector", "keyword"] {
        let (frame, _) = service.compute(
            "brocart.search",
            vec![
                ("knowledge_graph".to_string(), Value::Json(handle.clone())),
                ("query".to_string(), Value::Text("whale".to_string())),
            ],
            json!({"target": "images", "retrieval": bad}),
            0,
            false,
        );
        assert_eq!(frame["op"], "error", "{bad}: {frame}");
        let text = frame.to_string();
        assert!(text.contains("set 'retrieval' to 'hybrid'"), "{bad}: {text}");
        assert!(!text.contains("search was refused"), "refused before the op: {bad}: {text}");
    }

    service.send_frame(json!({"op": "bye"}));
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
}

#[test]
fn ingest_reports_skipped_pictures_and_warnings() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let dir = tempfile::tempdir().expect("tempdir");
    let graph = service.compute_ok(
        "brocart.knowledge_graph",
        vec![],
        json!({"db_path": db_path(&dir), "embedding_dim": "512"}),
    );
    let handle = output_json(&graph, "knowledge");
    let note = dir.path().join("illustrated.md");
    std::fs::write(&note, "# Illustrated\n\nSee ![diagram](missing.png) for details.\n").expect("write note");

    let (outputs, displays) = service.compute_ok_with_displays(
        "brocart.okf_ingest",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle)),
            ("sources".to_string(), Value::Json(json!([note.to_string_lossy()]))),
        ],
        json!({}),
    );
    assert_eq!(output(&outputs, "ingested_count"), &Value::Int(1));
    let report = output_json(&outputs, "job_report");
    assert_eq!(report["skipped_images"], 1, "{report}");
    let row = &report["sources"][0];
    assert_eq!(row["ok"], true, "{report}");
    assert_eq!(row["skipped_images"], 1, "{row}");
    assert_eq!(row["answer"]["skipped_images"], 1, "{row}");
    let warnings = row["warnings"].as_array().expect("source warnings");
    assert_eq!(warnings.len(), 1, "{row}");
    assert!(warnings[0].as_str().unwrap_or_default().contains("missing.png"), "{row}");
    assert_eq!(row["answer"]["warnings"], json!(warnings), "{row}");

    let status_text = displays.iter().map(Json::to_string).collect::<Vec<_>>().join(" ");
    assert!(
        status_text.contains("1 picture(s) skipped"),
        "status line should mention skipped pictures: {status_text}"
    );

    service.send_frame(json!({"op": "bye"}));
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
}

#[test]
fn detached_reembed_and_rpc_frames_share_the_service() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);

    let graph =
        service.compute_ok("brocart.knowledge_graph", vec![], json!({"db_path": db, "embedding_dim": "512"}));
    let handle = output_json(&graph, "knowledge");
    let ingest = service.compute_ok(
        "brocart.okf_ingest",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            (
                "sources".to_string(),
                Value::Json(json!([{
                    "text": "A red fox crosses the meadow at dusk.",
                    "title": "Red Fox"
                }])),
            ),
        ],
        json!({}),
    );
    assert_eq!(output(&ingest, "ingested_count"), &Value::Int(1));

    // RPC frames over the service pipe answer independently.
    service.send_frame(json!({
        "op": "rpc",
        "id": 11,
        "method": "brocart.graphs",
        "params": {},
    }));
    let (rpc, _) = loop {
        let frame = service.recv(Duration::from_secs(30));
        if frame.0["op"] == "rpc_result" {
            break frame;
        }
        assert!(
            matches!(
                frame.0["op"].as_str(),
                Some("progress" | "display" | "status" | "stream" | "pulse" | "set_state")
            ),
            "unexpected frame: {}",
            frame.0
        );
    };
    assert_eq!(rpc["id"], 11, "{rpc}");
    let graphs = rpc["result"].as_array().expect("rpc result graphs");
    assert_eq!(graphs.len(), 1, "{rpc}");
    assert_eq!(graphs[0]["db_path"], Json::String(db.clone()));

    service.send_frame(json!({
        "op": "rpc",
        "id": 12,
        "method": "brocart.nope",
        "params": {},
    }));
    let (error, _) = service.recv(Duration::from_secs(30));
    assert_eq!(error["op"], "rpc_result", "{error}");
    assert_eq!(error["id"], 12);
    assert_eq!(error["error"]["code"], -32601, "{error}");

    // Detached compute: detached, then finished with instance-tagged outputs.
    let mut outgoing = Outgoing::new();
    let inputs = vec![("knowledge_graph".to_string(), Value::Json(handle.clone()))];
    let encoded = outgoing.values(&inputs).expect("encode inputs");
    service.send(
        json!({
            "op": "compute",
            "kind": "brocart.reembed",
            "inputs": encoded,
            "params": {"dry_run": true, "images": "strict"},
            "state": null,
            "instance": 7,
            "can_detach": true,
        }),
        &outgoing.payload,
    );
    let (detached, _) = service.recv(Duration::from_secs(30));
    assert_eq!(detached["op"], "detached", "{detached}");
    assert_eq!(detached["instance"], 7);
    let (finished, payload) = loop {
        let frame = service.recv(Duration::from_secs(120));
        assert_eq!(frame.0["instance"], 7, "detached frames are instance-tagged: {}", frame.0);
        if frame.0["op"] == "finished" {
            break frame;
        }
    };
    assert!(finished.get("error").is_none(), "detached failed: {finished}");
    let outputs = wire::read_values(&finished["outputs"], &payload).expect("finished outputs");
    assert_eq!(output_json(&outputs, "report")["dry_run"], true);
    assert!(output(&outputs, "concepts").to_json().as_i64().unwrap_or(0) >= 1);

    service.send_frame(json!({"op": "bye"}));
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
    assert!(!service.discovery_path().exists());
}

#[test]
fn rpc_cancel_cancels_a_reembed_job_and_frees_the_graph() {
    let stub = StubEmbroider::start();
    let mut service = Service::start_with_env(&stub, &[("OKFGRAPH_JOB_TEST_DELAY_MS", "800")]);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);

    let graph =
        service.compute_ok("brocart.knowledge_graph", vec![], json!({"db_path": db, "embedding_dim": "512"}));
    let handle = output_json(&graph, "knowledge");
    let ingest = service.compute_ok(
        "brocart.okf_ingest",
        vec![
            ("knowledge_graph".to_string(), Value::Json(handle.clone())),
            (
                "sources".to_string(),
                Value::Json(json!([{"text": "A heron waits beside the pond.", "title": "Heron"}])),
            ),
        ],
        json!({}),
    );
    assert_eq!(output(&ingest, "ingested_count"), &Value::Int(1));

    // `brocart.reembed` runs as an OKFgraph `/jobs/reembed` job; `rpc_cancel`
    // sets its flag and the service posts `/jobs/{id}/cancel`.
    service.send_frame(json!({
        "op": "rpc",
        "id": 31,
        "method": "brocart.reembed",
        "params": {"db_path": db, "images": "strict"},
    }));
    std::thread::sleep(Duration::from_millis(150));
    service.send_frame(json!({"op": "rpc_cancel", "id": 31}));
    let (cancelled, _) = loop {
        let frame = service.recv(Duration::from_secs(30));
        if frame.0["op"] == "rpc_result" && frame.0["id"] == 31 {
            break frame;
        }
    };
    assert!(cancelled.get("error").is_some(), "cancelled reembed reports an error: {cancelled}");
    assert!(cancelled["error"]["message"].as_str().unwrap_or_default().contains("cancelled"), "{cancelled}");

    // The graph's op lock is free again: a write op succeeds afterwards.
    service.send_frame(json!({
        "op": "rpc",
        "id": 32,
        "method": "brocart.ingest",
        "params": {
            "db_path": db,
            "kind": "thoughts",
            "thoughts": "The heron is a patient wading bird.",
            "title": "Heron II",
            "topic": "birds",
        },
    }));
    let (after, _) = loop {
        let frame = service.recv(Duration::from_secs(30));
        if frame.0["op"] == "rpc_result" && frame.0["id"] == 32 {
            break frame;
        }
    };
    assert!(after.get("error").is_none(), "op lock after cancel: {after}");
    assert!(after["result"]["concept_id"].as_str().is_some(), "{after}");

    service.send_frame(json!({"op": "bye"}));
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
}

#[test]
fn service_exits_cleanly_on_stdin_eof_and_removes_discovery() {
    let stub = StubEmbroider::start();
    let mut service = Service::start(&stub);
    let (hello, _) = service.recv(Duration::from_secs(30));
    assert_eq!(hello["op"], "hello");
    assert!(service.discovery_path().is_file(), "discovery is published before the loop answers");
    service.close_stdin();
    assert_eq!(service.wait_exit(Duration::from_secs(30)).code(), Some(0));
    assert!(!service.discovery_path().exists(), "EOF is a clean stop");
}
