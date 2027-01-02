// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Paper List, batch Download File and Export BibTeX node tests against
//! local test servers and temporary folders.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use gossamer_plugin::state::PluginState;
use serde_json::{json, Value as Json};
use weave_node::{Ctx, Host, Inputs, Value};

#[derive(Default)]
struct RecordingHost {
    displays: Vec<(String, Value)>,
}

impl Host for RecordingHost {
    fn display(&mut self, name: &str, value: &Value) {
        self.displays.push((name.to_string(), value.clone()));
    }
}

struct CancelAfterFirstSave {
    flag: Arc<AtomicBool>,
    displays: Vec<(String, Value)>,
}

impl Host for CancelAfterFirstSave {
    fn display(&mut self, name: &str, value: &Value) {
        self.displays.push((name.to_string(), value.clone()));
        if name == "status" {
            if let Some(text) = value.to_json().as_str() {
                if text.contains("1 saved") {
                    self.flag.store(true, Ordering::SeqCst);
                }
            }
        }
    }

    fn cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

static TEST_HOME: OnceLock<PathBuf> = OnceLock::new();

extern "C" fn cleanup_test_home() {
    if let Some(path) = TEST_HOME.get() {
        let _ = std::fs::remove_dir_all(path);
    }
}

fn isolated_test_home() -> &'static Path {
    TEST_HOME
        .get_or_init(|| {
            let home = tempfile::Builder::new()
                .prefix("gossamer-plugin-node-tests-home-")
                .tempdir()
                .expect("test home")
                .keep();
            // SAFETY: the callback only reads the process-wide test-home path
            // and removes that temporary folder when the test process exits.
            unsafe {
                libc::atexit(cleanup_test_home);
            }
            std::env::set_var("USERPROFILE", &home);
            std::env::set_var("HOME", &home);
            home
        })
        .as_path()
}

fn make_state(settings: Json) -> (tempfile::TempDir, Arc<PluginState>) {
    isolated_test_home();
    let root = tempfile::Builder::new().prefix("gossamer-plugin-node-tests-").tempdir().expect("state root");
    std::fs::write(root.path().join("settings.json"), settings.to_string()).expect("settings");
    let state = Arc::new(PluginState::at(root.path().to_path_buf()).expect("state"));
    (root, state)
}

fn local_settings(timeout_seconds: f64) -> Json {
    json!({
        "allow_private_addresses": true,
        "timeout_seconds": timeout_seconds,
        "max_output_chars": 1_000_000,
        "max_download_bytes": 1_000_000
    })
}

#[derive(Clone)]
struct Reply {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

struct TestServer {
    base: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start(handler: impl Fn(&str) -> Reply + Send + Sync + 'static) -> TestServer {
        Self::start_with_base(move |_base, path| handler(path))
    }

    fn start_with_base(handler: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let base = format!("http://{address}");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let base_for_handler = base.clone();
        let handler = Arc::new(move |path: &str| handler(&base_for_handler, path));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let handler = Arc::clone(&handler);
                        let seen = Arc::clone(&seen);
                        thread::spawn(move || handle_connection(stream, &*handler, &seen));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        TestServer { base, requests, stop, handle: Some(handle) }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("requests").clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    handler: &(dyn Fn(&str) -> Reply + Send + Sync),
    seen: &Mutex<Vec<String>>,
) {
    // Windows and macOS hand the listener's non-blocking mode on; without this a
    // request that arrives a moment later reads as empty and is answered 404.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut raw = Vec::new();
    let mut buffer = [0u8; 2048];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                raw.extend_from_slice(&buffer[..read]);
                if raw.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    let head = String::from_utf8_lossy(&raw).to_string();
    let first = head.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let path = target.split('?').next().unwrap_or("/").to_string();
    seen.lock().expect("seen").push(format!("{method} {target}"));
    let reply = handler(&path);
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.status,
        reply.reason,
        reply.content_type,
        reply.body.len()
    )
    .into_bytes();
    if method != "HEAD" {
        head.extend_from_slice(&reply.body);
    }
    let _ = stream.write_all(&head);
    let _ = stream.flush();
}

fn pdf_reply(bytes: &[u8]) -> Reply {
    Reply { status: 200, reason: "OK", content_type: "application/pdf", body: bytes.to_vec() }
}

fn robots_allow() -> Reply {
    Reply {
        status: 200,
        reason: "OK",
        content_type: "text/plain",
        body: b"User-agent: *\nAllow: /\n".to_vec(),
    }
}

fn compute_node(
    state: &Arc<PluginState>,
    kind: &str,
    ports: Vec<(&str, Value)>,
    params: Json,
    host: &mut dyn Host,
) -> Result<weave_node::Outputs, String> {
    gossamer_plugin::state::set_thread_state_for_tests(Some(state.clone()));
    let inputs = Inputs::new(
        ports.into_iter().map(|(name, value)| (name.to_string(), value)).collect(),
        params.as_object().cloned().unwrap_or_default(),
    );
    let mut ctx = Ctx::new(host, None);
    let result = gossamer_plugin::WEAVE_NODES.compute(kind, &inputs, &mut ctx);
    gossamer_plugin::state::set_thread_state_for_tests(None);
    result
}

fn run_node(
    state: &Arc<PluginState>,
    kind: &str,
    ports: Vec<(&str, Value)>,
    params: Json,
) -> (Result<weave_node::Outputs, String>, RecordingHost) {
    let mut host = RecordingHost::default();
    let result = compute_node(state, kind, ports, params, &mut host);
    (result, host)
}

fn output(outputs: &weave_node::Outputs, name: &str) -> Json {
    outputs.get(name).map(weave_node::Value::to_json).unwrap_or_else(|| panic!("missing output {name}"))
}

fn last_status(host: &RecordingHost) -> String {
    host.displays
        .iter()
        .rev()
        .find(|(name, _)| name == "status")
        .map(|(_, value)| value.to_json())
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

#[test]
fn paper_records_have_stable_valid_file_names_and_normalised_identities() {
    let root = tempfile::tempdir().expect("tempdir");
    let folder = root.path().join("papers");
    let record = json!({
        "title": "Über Attention: A/B? \"Test\".",
        "authors": "Jörg Müller, Zoë O'Neil",
        "year": 2024,
        "doi": "https://doi.org/10.1234/ABC",
    });
    let filename = gossamer_plugin::papers::record_pdf_filename(&folder, record.as_object().unwrap());
    assert_eq!(filename, "2024 - Müller - Über Attention A B Test.pdf");
    assert!(!filename.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*']));
    assert!(filename.ends_with(".pdf"));

    let long_title = "A very long title with ünicode letters ".repeat(40);
    let long_record = json!({"title": long_title, "authors": "Zoë O'Neil", "year": 2024});
    let long_name = gossamer_plugin::papers::record_pdf_filename(&folder, long_record.as_object().unwrap());
    assert!(long_name.len() <= 240, "{}", long_name.len());
    assert!(long_name.starts_with("2024 - O'Neil - A very long title"));
    assert!(long_name.ends_with(".pdf"));

    let weird = json!({"title": "CON", "authors": "NUL", "year": 2024});
    let weird_name = gossamer_plugin::papers::record_pdf_filename(&folder, weird.as_object().unwrap());
    assert!(weird_name.ends_with(".pdf") && !weird_name.ends_with(" .pdf"));

    let a = json!({
        "title": "Über Attention!", "authors": "Jörg Müller, Zoë O'Neil",
        "published": "2024-02-03", "doi": "https://doi.org/10.1234/ABC"
    });
    let b = json!({
        "title": "Different title", "authors": "Someone Else",
        "published": "2020-01-01", "doi": "doi:10.1234/abc"
    });
    assert!(gossamer_plugin::papers::same_paper(a.as_object().unwrap(), b.as_object().unwrap()));
    assert_eq!(gossamer_plugin::papers::record_doi(a.as_object().unwrap()).as_deref(), Some("10.1234/abc"));
    assert_eq!(gossamer_plugin::papers::record_doi(b.as_object().unwrap()).as_deref(), Some("10.1234/abc"));

    let c = json!({
        "title": "Quantum", "authors": "Jane Doe", "year": 2024,
        "source": "arxiv", "id": "http://arxiv.org/abs/2401.00001v2"
    });
    let d = json!({
        "title": "Other", "authors": "Other", "year": 2025,
        "arxiv_id": "2401.00001v5"
    });
    assert!(gossamer_plugin::papers::same_paper(c.as_object().unwrap(), d.as_object().unwrap()));
    let e = json!({"title": "Hello, World!", "authors": "John Smith, Alice", "year": 2024});
    let f = json!({"title": "hello world", "authors": "Smith, John, Bob", "year": "2024"});
    assert!(gossamer_plugin::papers::same_paper(e.as_object().unwrap(), f.as_object().unwrap()));

    let list = root.path().join("list.json");
    let saved = root.path().join("papers").join("one.pdf");
    assert_eq!(gossamer_plugin::papers::stored_file_path(&list, &saved), "papers/one.pdf");
    // Outside the list's folder the full path is stored, without links in it.
    let outside = tempfile::tempdir().expect("outside");
    let other = outside.path().join("other.pdf");
    std::fs::write(&other, b"%PDF-1.4\n").expect("other");
    let stored = PathBuf::from(gossamer_plugin::papers::stored_file_path(&list, &other));
    assert!(stored.is_absolute(), "{stored:?}");
    assert_eq!(
        std::fs::canonicalize(&stored).expect("stored"),
        std::fs::canonicalize(&other).expect("other")
    );
}

#[test]
fn paper_list_reads_adds_deduplicates_fills_empty_fields_and_keeps_unknown_fields() {
    let (_root, state) = make_state(local_settings(5.0));
    let temp = tempfile::tempdir().expect("tempdir");
    let list = temp.path().join("reading.json");
    let list_text = list.to_string_lossy().into_owned();
    let record = json!({
        "title": "Über Attention",
        "authors": "Jörg Müller, Zoë O'Neil",
        "published": "2023-05-01",
        "doi": "https://doi.org/10.1234/ABC",
        "url": "https://example.org/original",
        "source": "openalex"
    });
    let (result, host) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("records", Value::Json(json!([record]))), ("paper_list_file", Value::Text(list_text.clone()))],
        json!({"tag": "from-search", "note": "check later"}),
    );
    let outputs = result.expect("paper list add");
    assert_eq!(output(&outputs, "number").as_i64(), Some(1));
    assert_eq!(output(&outputs, "list_file").as_str(), Some(list_text.as_str()));
    let papers = output(&outputs, "papers");
    assert_eq!(papers.as_array().map(Vec::len), Some(1), "{papers}");
    assert_eq!(output(&outputs, "added").as_array().map(Vec::len), Some(1));
    assert_eq!(papers[0]["title"], "Über Attention");
    assert_eq!(papers[0]["authors"], "Jörg Müller, Zoë O'Neil");
    assert_eq!(papers[0]["year"], "2023");
    assert_eq!(papers[0]["doi"], "10.1234/abc");
    assert_eq!(papers[0]["address"], "https://example.org/original");
    assert_eq!(papers[0]["source"], "openalex");
    assert_eq!(papers[0]["tags"], json!(["from-search"]));
    assert_eq!(papers[0]["note"], "check later");
    assert_eq!(papers[0]["file"], "");
    assert!(
        papers[0]["date_added"].as_str().is_some_and(|date| date.ends_with('Z') && date.len() >= 20),
        "{}",
        papers[0]["date_added"]
    );
    assert!(last_status(&host).contains("1 paper(s) in list") && last_status(&host).contains("1 added"));

    let document_text = std::fs::read_to_string(&list).expect("list");
    let mut document: Json = serde_json::from_str(&document_text).expect("json");
    assert_eq!(document["format"], "gossamer.paper-list");
    assert_eq!(document["version"], 1);
    document["unknown_top"] = json!({"keep": true});
    document["papers"][0]["custom"] = json!("mine");
    document["papers"][0]["note"] = json!("my note");
    document["papers"][0]["tags"] = json!(["mine"]);
    document["papers"][0]["year"] = json!("");
    document["papers"][0]["address"] = json!("");
    std::fs::write(&list, serde_json::to_string_pretty(&document).unwrap()).expect("write custom");

    let duplicate = json!({
        "title": "Changed title",
        "authors": "Changed author",
        "published": "2023-01-01",
        "doi": "doi:10.1234/ABC",
        "url": "https://example.org/filled",
        "note": "new note"
    });
    let second = json!({
        "title": "Second Paper",
        "authors": ["Ada Lovelace", "Grace Hopper"],
        "year": 2024,
        "doi": "10.1234/two",
        "url": "https://example.org/two",
        "source": "manual"
    });
    let (result, host) = run_node(
        &state,
        "gossamer.paper_list",
        vec![
            ("records", Value::Json(json!([duplicate, second]))),
            ("paper_list_file", Value::Text(list_text.clone())),
        ],
        json!({"tag": "second", "note": "second note"}),
    );
    let outputs = result.expect("second paper list add");
    assert_eq!(output(&outputs, "number").as_i64(), Some(2));
    assert_eq!(output(&outputs, "added").as_array().map(Vec::len), Some(1));
    let papers = output(&outputs, "papers");
    let first = &papers[0];
    assert_eq!(first["title"], "Über Attention");
    assert_eq!(first["authors"], "Jörg Müller, Zoë O'Neil");
    assert_eq!(first["year"], "2023");
    assert_eq!(first["address"], "https://example.org/filled");
    assert_eq!(first["note"], "my note");
    assert_eq!(first["tags"], json!(["mine"]));
    assert_eq!(first["custom"], "mine");
    let stored: Json = serde_json::from_str(&std::fs::read_to_string(&list).unwrap()).unwrap();
    assert_eq!(stored["unknown_top"], json!({"keep": true}));
    assert_eq!(stored["papers"][0]["custom"], "mine");
    assert_eq!(papers[1]["title"], "Second Paper");
    assert_eq!(papers[1]["authors"], json!(["Ada Lovelace", "Grace Hopper"]));
    assert_eq!(papers[1]["tags"], json!(["second"]));
    assert_eq!(papers[1]["note"], "second note");
    assert!(last_status(&host).contains("2 paper(s) in list"));

    let arxiv_list = temp.path().join("arxiv.json");
    let arxiv_a = json!({
        "title": "Quantum One", "authors": "Jane Doe", "year": 2024,
        "source": "arxiv", "id": "http://arxiv.org/abs/2401.00001v1"
    });
    let arxiv_b = json!({
        "title": "Quantum One Revised", "authors": "Jane Doe", "year": 2024,
        "source": "huggingface-papers", "arxiv_id": "2401.00001v4"
    });
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![
            ("records", Value::Json(json!([arxiv_a, arxiv_b]))),
            ("paper_list_file", Value::Text(arxiv_list.to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("arxiv dedupe");
    assert_eq!(output(&outputs, "number").as_i64(), Some(1));
    assert_eq!(output(&outputs, "added").as_array().map(Vec::len), Some(1));
}

#[test]
fn paper_list_refuses_bad_files_without_changing_them_and_marks_missing_pdfs() {
    let (_root, state) = make_state(local_settings(5.0));
    let temp = tempfile::tempdir().expect("tempdir");
    for (name, content) in [
        ("damaged.json", "{ not json".to_string()),
        ("not-list.json", json!({"format": "something-else", "version": 1, "papers": []}).to_string()),
        ("newer.json", json!({"format": "gossamer.paper-list", "version": 2, "papers": []}).to_string()),
        (
            "bad-papers.json",
            json!({"format": "gossamer.paper-list", "version": 1, "papers": "nope"}).to_string(),
        ),
    ] {
        let path = temp.path().join(name);
        std::fs::write(&path, &content).expect("bad list");
        let (result, _) = run_node(
            &state,
            "gossamer.paper_list",
            vec![("paper_list_file", Value::Text(path.to_string_lossy().into_owned()))],
            json!({}),
        );
        let error = result.expect_err("bad list refused");
        assert!(error.contains("gossamer.paper_list"), "{name}: {error}");
        assert_eq!(std::fs::read_to_string(&path).expect("unchanged"), content, "{name}");
    }

    let missing_file = temp.path().join("missing-list.json");
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("paper_list_file", Value::Text(missing_file.to_string_lossy().into_owned()))],
        json!({}),
    );
    assert!(result.expect_err("missing read-only list").contains("does not exist"));

    let list = temp.path().join("with-files.json");
    std::fs::write(temp.path().join("present.pdf"), b"%PDF-1.4\nok\n").expect("present");
    let document = json!({
        "format": "gossamer.paper-list",
        "version": 1,
        "papers": [
            {"title": "Present", "file": "present.pdf"},
            {"title": "Gone", "file": "gone.pdf", "custom": "stay"}
        ]
    });
    let original = serde_json::to_string_pretty(&document).unwrap();
    std::fs::write(&list, &original).expect("list");
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("paper_list_file", Value::Text(list.to_string_lossy().into_owned()))],
        json!({}),
    );
    let outputs = result.expect("read list");
    let papers = output(&outputs, "papers");
    assert_eq!(papers.as_array().map(Vec::len), Some(2));
    assert!(papers[0].get("missing").is_none(), "{papers}");
    assert_eq!(papers[1]["missing"], true, "{papers}");
    assert_eq!(papers[1]["file"], "gone.pdf");
    assert_eq!(papers[1]["custom"], "stay");
    assert_eq!(std::fs::read_to_string(&list).expect("untouched"), original);
}

#[test]
fn paper_list_serialises_concurrent_adds_without_losing_either() {
    let (_root, state) = make_state(local_settings(5.0));
    let temp = tempfile::tempdir().expect("tempdir");
    let list = gossamer_plugin::papers::absolute_path(&temp.path().join("concurrent.json").to_string_lossy());
    let lock_root = state.paths.root.clone();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for index in 0..2 {
        let list = list.clone();
        let lock_root = lock_root.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let record = json!({
                "title": format!("Concurrent Paper {index}"),
                "authors": "Jane Doe",
                "year": 2024,
                "doi": format!("10.5555/concurrent-{index}")
            });
            let map = record.as_object().unwrap().clone();
            barrier.wait();
            gossamer_plugin::papers::add_records(&lock_root, &list, &[map], None, None)
        }));
    }
    for handle in handles {
        handle.join().expect("join").expect("add");
    }
    let loaded = gossamer_plugin::papers::PaperList::load(&list, false).expect("list");
    assert_eq!(loaded.papers.len(), 2);
}

#[test]
fn download_file_batch_handles_records_addresses_failures_and_candidates() {
    let (_root, state) = make_state(local_settings(5.0));
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/bad.pdf" => Reply {
            status: 200,
            reason: "OK",
            content_type: "text/html",
            body: b"<html><body>not a pdf</body></html>".to_vec(),
        },
        "/good.pdf" => pdf_reply(b"%PDF-1.4\nfirst good pdf\n"),
        "/fake.pdf" => pdf_reply(b"<html><body>html sent as pdf</body></html>"),
        "/second.pdf" => pdf_reply(b"%PDF-1.4\nsecond pdf\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let folder = tempfile::tempdir().expect("folder");
    let folder_text = folder.path().to_string_lossy().into_owned();
    let records = json!([
        {
            "title": "Über Attention",
            "authors": "Jörg Müller, Zoë O'Neil",
            "year": 2023,
            "doi": "10.1234/one",
            "pdf_url": format!("{}/bad.pdf", server.base),
            "full_text_url": format!("{}/good.pdf", server.base)
        },
        {
            "title": "Fake Paper",
            "authors": "Jane Doe",
            "year": 2024,
            "doi": "10.1234/two",
            "pdf_url": format!("{}/fake.pdf", server.base)
        },
        {"title": "No Link", "authors": "Nobody", "year": 2020},
        format!("{}/second.pdf", server.base)
    ]);
    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![("address", Value::Json(records.clone())), ("folder", Value::Text(folder_text))],
        json!({}),
    );
    let outputs = result.expect("batch download");
    let files = output(&outputs, "files");
    let files = files.as_array().expect("files");
    assert_eq!(files.len(), 2, "{files:?}");
    let first = output(&outputs, "file").as_str().unwrap_or("").to_string();
    let expected = folder.path().join("2023 - Müller - Über Attention.pdf");
    assert_eq!(std::path::Path::new(&first), expected);
    assert_eq!(std::fs::read(&expected).expect("record pdf"), b"%PDF-1.4\nfirst good pdf\n");
    assert!(folder.path().join("second.pdf").is_file());
    assert!(!folder.path().join("2024 - Doe - Fake Paper.pdf").exists());

    let record_outputs = output(&outputs, "records");
    let record_outputs = record_outputs.as_array().expect("records");
    assert_eq!(record_outputs.len(), 3, "{record_outputs:?}");
    assert_eq!(record_outputs[0]["file"], first);
    assert_eq!(record_outputs[0]["title"], "Über Attention");

    let failures = output(&outputs, "failures");
    let failures = failures.as_array().expect("failures");
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert_eq!(failures[0]["title"], "Fake Paper");
    assert_eq!(failures[0]["doi"], "10.1234/two");
    assert_eq!(failures[0]["reason"], "not a PDF");
    assert_eq!(failures[1]["title"], "No Link");
    assert_eq!(failures[1]["reason"], "no identifier");
    for failure in failures {
        assert!(failure.get("doi").is_some() && failure.get("message").is_some());
    }

    let requests = server.requests();
    let bad = requests.iter().position(|request| request.ends_with("/bad.pdf"));
    let good = requests.iter().position(|request| request.ends_with("/good.pdf"));
    assert!(bad.is_some() && good.is_some() && bad < good, "{requests:?}");
    let statuses: Vec<String> = host
        .displays
        .iter()
        .filter(|(name, _)| name == "status")
        .map(|(_, value)| value.to_json().as_str().unwrap_or("").to_string())
        .collect();
    assert!(statuses.iter().any(|status| status.contains("1 of 4")), "{statuses:?}");
    assert!(statuses.iter().any(|status| status.contains("4 of 4")), "{statuses:?}");
    assert!(
        statuses.last().is_some_and(|status| status.contains("2 saved") && status.contains("2 failed")),
        "{statuses:?}"
    );

    let before = server.requests().len();
    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([records[0].clone()]))),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("skip existing record");
    assert_eq!(output(&outputs, "files"), json!([first]));
    assert_eq!(server.requests().len(), before, "existing paper made a request");
    assert!(last_status(&host).contains("already there"), "{}", last_status(&host));
}

#[test]
fn download_file_falls_back_to_doi_and_reports_no_free_pdf() {
    let server = TestServer::start_with_base(|base, path| match path {
        "/robots.txt" => robots_allow(),
        "/works" => Reply {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            body: json!({
                "results": [{
                    "id": "https://openalex.org/W1",
                    "title": "Lookup Paper",
                    "publication_date": "2024-01-01",
                    "open_access": {"is_oa": true},
                    "best_oa_location": {"pdf_url": format!("{base}/good.pdf")}
                }]
            })
            .to_string()
            .into_bytes(),
        },
        "/good.pdf" => pdf_reply(b"%PDF-1.4\nlooked up pdf\n"),
        "/empty/works" => Reply {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            body: b"{\"results\":[]}".to_vec(),
        },
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let (root, base_state) = make_state(local_settings(5.0));
    let mut state = Arc::try_unwrap(base_state).unwrap_or_else(|_| panic!("unique state"));
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", server.base.clone())
        .without_pacing()
        .with_retry_scale(0.0);
    let state = Arc::new(state);
    let folder = tempfile::tempdir().expect("folder");
    let record = json!({
        "title": "Lookup Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "https://doi.org/10.5555/LOOK"
    });
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([record]))),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("doi lookup download");
    assert_eq!(output(&outputs, "failures"), json!([]));
    let expected = folder.path().join("2024 - Doe - Lookup Paper.pdf");
    assert!(expected.is_file());
    assert_eq!(std::fs::read(&expected).unwrap(), b"%PDF-1.4\nlooked up pdf\n");
    let requests = server.requests();
    assert!(requests.iter().any(|request| request.contains("/works")), "{requests:?}");
    assert!(requests.iter().any(|request| request.ends_with("/good.pdf")), "{requests:?}");
    let first = output(&outputs, "records")[0]["file"].as_str().unwrap_or("").to_string();
    assert_eq!(std::path::Path::new(&first), expected);

    let works_before = server.requests().iter().filter(|request| request.contains("/works")).count();
    let folder2 = tempfile::tempdir().expect("folder2");
    let direct = json!({
        "title": "Direct Paper", "authors": "John Smith", "year": 2024,
        "doi": "10.5555/DIRECT", "pdf_url": format!("{}/good.pdf", server.base)
    });
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([direct]))),
            ("folder", Value::Text(folder2.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let _ = result.expect("direct pdf");
    let works_after = server.requests().iter().filter(|request| request.contains("/works")).count();
    assert_eq!(works_before, works_after, "direct PDF made a DOI lookup request");

    let mut empty_state = PluginState::at(root.path().to_path_buf()).expect("state");
    empty_state.settings.allow_private_addresses = true;
    empty_state.settings.timeout_seconds = 5.0;
    empty_state.settings.max_download_bytes = 1_000_000;
    empty_state.sources = empty_state
        .sources
        .clone()
        .with_base_url("openalex", format!("{}/empty", server.base))
        .without_pacing()
        .with_retry_scale(0.0);
    let empty_state = Arc::new(empty_state);
    let folder3 = tempfile::tempdir().expect("folder3");
    let closed = json!({
        "title": "Closed Paper", "authors": "Jane Doe", "year": 2024,
        "doi": "10.5555/CLOSED"
    });
    let (result, _) = run_node(
        &empty_state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([closed]))),
            ("folder", Value::Text(folder3.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("closed access is a failure output");
    assert_eq!(output(&outputs, "files"), json!([]));
    let failures = output(&outputs, "failures");
    assert_eq!(failures[0]["reason"], "no free PDF", "{failures}");
}

#[test]
fn download_file_uses_a_fresh_time_limit_per_file() {
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/slow.pdf" => {
            thread::sleep(Duration::from_millis(1200));
            pdf_reply(b"%PDF-1.4\nslow pdf\n")
        }
        "/fast.pdf" => pdf_reply(b"%PDF-1.4\nfast pdf\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let (_root, state) = make_state(local_settings(0.25));
    let folder = tempfile::tempdir().expect("folder");
    let addresses = json!([format!("{}/slow.pdf", server.base), format!("{}/fast.pdf", server.base)]);
    let started = Instant::now();
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(addresses)),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("second file still gets its own timeout");
    assert!(started.elapsed() < Duration::from_secs(5), "batch waited too long");
    let failures = output(&outputs, "failures");
    assert_eq!(failures.as_array().map(Vec::len), Some(1), "{failures}");
    assert_eq!(failures[0]["reason"], "timed out");
    assert!(folder.path().join("fast.pdf").is_file());
    assert!(!folder.path().join("slow.pdf").exists());
}

#[test]
fn download_file_cancellation_keeps_finished_files_and_leaves_no_partial_file() {
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/a.pdf" => pdf_reply(b"%PDF-1.4\nfirst file\n"),
        "/b.pdf" => pdf_reply(b"%PDF-1.4\nsecond file\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let (_root, state) = make_state(local_settings(5.0));
    let folder = tempfile::tempdir().expect("folder");
    let flag = Arc::new(AtomicBool::new(false));
    let mut host = CancelAfterFirstSave { flag: Arc::clone(&flag), displays: Vec::new() };
    let result = compute_node(
        &state,
        "gossamer.download_file",
        vec![
            (
                "address",
                Value::Json(json!([format!("{}/a.pdf", server.base), format!("{}/b.pdf", server.base)])),
            ),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
        &mut host,
    );
    let error = result.expect_err("cancelled batch returns an error");
    assert!(error.contains("gossamer.download_file") && error.contains("cancelled"), "{error}");
    assert!(folder.path().join("a.pdf").is_file(), "finished file was removed");
    assert!(!folder.path().join("b.pdf").exists());
    let leftovers: Vec<String> = std::fs::read_dir(folder.path())
        .expect("read folder")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".part") || name.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "partial files left behind: {leftovers:?}");
}

#[test]
fn download_file_stops_at_the_per_run_limit_and_says_so() {
    let (_root, state) = make_state(local_settings(5.0));
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/one.pdf" => pdf_reply(b"%PDF-1.4\none\n"),
        "/two.pdf" => pdf_reply(b"%PDF-1.4\ntwo\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let folder = tempfile::tempdir().expect("folder");
    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            (
                "address",
                Value::Json(json!([format!("{}/one.pdf", server.base), format!("{}/two.pdf", server.base)])),
            ),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({"max_files": 1}),
    );
    let outputs = result.expect("limited batch");
    assert_eq!(output(&outputs, "files").as_array().map(Vec::len), Some(1));
    assert!(folder.path().join("one.pdf").is_file());
    assert!(!folder.path().join("two.pdf").exists());
    assert!(
        server.requests().iter().all(|request| !request.ends_with("/two.pdf")),
        "{:?}",
        server.requests()
    );
    let status = last_status(&host);
    assert!(status.contains("1 of 2"), "{status}");
    assert!(status.contains("limit of 1") && status.contains("1 not attempted"), "{status}");
}

#[test]
fn download_file_batch_names_colliding_papers_differently() {
    let (_root, state) = make_state(local_settings(5.0));
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/one.pdf" => pdf_reply(b"%PDF-1.4\none\n"),
        "/two.pdf" => pdf_reply(b"%PDF-1.4\ntwo\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let folder = tempfile::tempdir().expect("folder");
    let records = json!([
        {
            "title": "Same Title", "authors": "Jane Doe", "year": 2024,
            "doi": "10.1234/first", "pdf_url": format!("{}/one.pdf", server.base)
        },
        {
            "title": "Same Title", "authors": "Jane Doe", "year": 2024,
            "doi": "10.1234/second", "pdf_url": format!("{}/two.pdf", server.base)
        }
    ]);
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(records)),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("colliding names");
    let files = output(&outputs, "files");
    let files = files.as_array().expect("files");
    assert_eq!(files.len(), 2, "{files:?}");
    assert_ne!(files[0], files[1], "different papers share one name: {files:?}");
    for file in files {
        assert!(std::path::Path::new(file.as_str().unwrap()).is_file(), "{file}");
    }
}

#[test]
fn download_file_never_reuses_another_papers_existing_name_across_runs() {
    let (_root, state) = make_state(local_settings(5.0));
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/one.pdf" => pdf_reply(b"%PDF-1.4\nfirst paper\n"),
        "/two.pdf" => pdf_reply(b"%PDF-1.4\nsecond paper\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let folder = tempfile::tempdir().expect("folder");
    let first = json!({
        "title": "Same Title", "authors": "Jane Doe", "year": 2024,
        "doi": "10.1234/first", "pdf_url": format!("{}/one.pdf", server.base)
    });
    let second = json!({
        "title": "Same Title", "authors": "Jane Doe", "year": 2024,
        "doi": "10.1234/second", "pdf_url": format!("{}/two.pdf", server.base)
    });
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([first]))),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let first_out = result.expect("first paper");
    let first_path = output(&first_out, "file").as_str().unwrap_or("").to_string();
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([second]))),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let second_out = result.expect("second paper");
    let second_path = output(&second_out, "file").as_str().unwrap_or("").to_string();
    assert_ne!(first_path, second_path, "two papers share one file");
    assert!(std::path::Path::new(&first_path).is_file());
    assert!(std::path::Path::new(&second_path).is_file());
    assert_eq!(std::fs::read(&first_path).unwrap(), b"%PDF-1.4\nfirst paper\n");
    assert_eq!(std::fs::read(&second_path).unwrap(), b"%PDF-1.4\nsecond paper\n");
}

#[test]
fn paper_list_download_file_wireup_stores_relative_files_and_skips_second_run() {
    let (_root, state) = make_state(local_settings(5.0));
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/paper.pdf" => pdf_reply(b"%PDF-1.4\nworkflow paper\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let work = tempfile::tempdir().expect("work");
    let list = work.path().join("reading.json");
    let folder = work.path().join("papers");
    let record = json!({
        "title": "Workflow Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.1234/workflow",
        "pdf_url": format!("{}/paper.pdf", server.base),
        "source": "openalex"
    });
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![
            ("records", Value::Json(json!([record]))),
            ("paper_list_file", Value::Text(list.to_string_lossy().into_owned())),
        ],
        json!({"tag": "workflow"}),
    );
    let list_outputs = result.expect("paper list");
    let papers = output(&list_outputs, "papers");
    let list_file = output(&list_outputs, "list_file").as_str().unwrap_or("").to_string();
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(papers)),
            ("folder", Value::Text(folder.to_string_lossy().into_owned())),
            ("list_file", Value::Text(list_file.clone())),
        ],
        json!({}),
    );
    let outputs = result.expect("download through list");
    assert_eq!(output(&outputs, "failures"), json!([]));
    let saved = folder.join("2024 - Doe - Workflow Paper.pdf");
    assert!(saved.is_file());
    assert_eq!(output(&outputs, "file"), saved.to_string_lossy().as_ref());

    let stored: Json = serde_json::from_str(&std::fs::read_to_string(&list).unwrap()).unwrap();
    assert_eq!(stored["papers"][0]["file"], "papers/2024 - Doe - Workflow Paper.pdf");
    assert!(stored["papers"][0].get("resolved_file").is_none(), "{stored}");
    assert_eq!(stored["papers"][0]["pdf_url"], format!("{}/paper.pdf", server.base), "{stored}");

    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("paper_list_file", Value::Text(list_file.clone()))],
        json!({}),
    );
    let list_read = result.expect("read workflow list");
    let papers = output(&list_read, "papers");
    assert!(papers[0].get("missing").is_none(), "{papers}");
    assert_eq!(papers[0]["file"], "papers/2024 - Doe - Workflow Paper.pdf");
    let resolved = papers[0]["resolved_file"].as_str().expect("resolved file").to_string();
    assert!(Path::new(&resolved).is_absolute(), "{resolved}");
    // The same file; the temp folder itself may be reached through a link.
    assert_eq!(
        std::fs::canonicalize(&resolved).expect("resolved file"),
        std::fs::canonicalize(&saved).expect("saved file"),
        "{resolved}"
    );
    let (result, _) =
        run_node(&state, "gossamer.export_bibtex", vec![("records", Value::Json(papers.clone()))], json!({}));
    let bib = result.expect("export list papers");
    let text = output(&bib, "text");
    let text = text.as_str().expect("bibtex text");
    assert!(text.contains("Workflow Paper"), "{text}");
    assert!(text.contains("year = {2024}"), "{text}");

    let request_count = server.requests().len();
    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(papers)),
            ("folder", Value::Text(folder.to_string_lossy().into_owned())),
            ("list_file", Value::Text(list_file.clone())),
        ],
        json!({}),
    );
    let outputs = result.expect("second download run");
    assert_eq!(server.requests().len(), request_count, "second run made a request");
    assert_eq!(output(&outputs, "failures"), json!([]));
    assert_eq!(output(&outputs, "files"), json!([saved.to_string_lossy().to_string()]));
    assert!(last_status(&host).contains("0 saved") && last_status(&host).contains("1 already there"));

    std::fs::remove_file(&saved).expect("remove pdf");
    let (result, _) =
        run_node(&state, "gossamer.paper_list", vec![("paper_list_file", Value::Text(list_file))], json!({}));
    let missing = result.expect("read after removing pdf");
    let papers = output(&missing, "papers");
    assert_eq!(papers[0]["missing"], true, "{papers}");
    assert_eq!(papers[0]["file"], "papers/2024 - Doe - Workflow Paper.pdf");
    assert_eq!(papers[0]["resolved_file"], resolved, "{papers}");
}

#[test]
fn export_bibtex_is_offline_marks_its_files_and_guards_other_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let list = temp.path().join("papers.json");
    let list_text = list.to_string_lossy().into_owned();
    let (root, state) = make_state(local_settings(5.0));
    let _ = root;
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![
            (
                "records",
                Value::Json(json!([{
                    "title": "Über {Attention} & Co: 100% Study",
                    "authors": "Jörg Müller, Zoë O'Neil",
                    "year": 2023,
                    "doi": "10.1234/abc",
                    "url": "https://example.org/paper",
                    "source": "openalex"
                }])),
            ),
            ("paper_list_file", Value::Text(list_text)),
        ],
        json!({}),
    );
    let list_outputs = result.expect("paper list for export");
    let records = output(&list_outputs, "papers");
    let (result, host) = run_node(
        &state,
        "gossamer.export_bibtex",
        vec![("records", Value::Json(records.clone()))],
        json!({}),
    );
    let outputs = result.expect("export bibtex");
    let text = output(&outputs, "text").as_str().expect("text").to_string();
    assert!(text.contains("@misc{"), "{text}");
    assert!(text.contains("author = {Jörg Müller and Zoë O'Neil}"), "{text}");
    assert!(text.contains("Über"), "{text}");
    assert!(text.contains("\\&") && text.contains("{Attention}"), "{text}");
    assert!(text.contains("year = {2023}"), "{text}");
    assert!(text.contains("doi = {10.1234/abc}"), "{text}");
    assert!(text.contains("url = {https://example.org/paper}"), "{text}");
    assert_eq!(output(&outputs, "file"), "");
    assert!(!text.starts_with("% Generated"), "{text}");
    assert!(last_status(&host).contains("BibTeX ready"));

    let bib_file = temp.path().join("refs.bib");
    let bib_text = bib_file.to_string_lossy().into_owned();
    let (result, _) = run_node(
        &state,
        "gossamer.export_bibtex",
        vec![("records", Value::Json(records.clone())), ("save_file", Value::Text(bib_text.clone()))],
        json!({}),
    );
    let outputs = result.expect("save bibtex");
    assert_eq!(output(&outputs, "file"), bib_text.as_str());
    let written = std::fs::read_to_string(&bib_file).expect("written bib");
    assert_eq!(written.lines().next(), Some(gossamer_plugin::nodes::BIBTEX_MARKER));
    assert!(written.contains(text.trim()), "{written}");
    assert!(written.ends_with('\n'));

    let (result, _) = run_node(
        &state,
        "gossamer.export_bibtex",
        vec![("records", Value::Json(records.clone())), ("save_file", Value::Text(bib_text))],
        json!({}),
    );
    result.expect("rewrite marked bibtex");

    let other = temp.path().join("mine.bib");
    std::fs::write(&other, "my own notes\n").expect("other bib");
    let other_text = other.to_string_lossy().into_owned();
    let (result, _) = run_node(
        &state,
        "gossamer.export_bibtex",
        vec![("records", Value::Json(records.clone())), ("save_file", Value::Text(other_text.clone()))],
        json!({}),
    );
    let error = result.expect_err("unmarked existing file refused");
    assert!(error.contains("gossamer.export_bibtex") && error.contains("refusing"), "{error}");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "my own notes\n");
    let (result, _) = run_node(
        &state,
        "gossamer.export_bibtex",
        vec![("records", Value::Json(records)), ("save_file", Value::Text(other_text))],
        json!({"allow_overwrite": true}),
    );
    result.expect("allow overwrite setting");
    let replaced = std::fs::read_to_string(&other).unwrap();
    assert_eq!(replaced.lines().next(), Some(gossamer_plugin::nodes::BIBTEX_MARKER));
}

#[test]
fn non_ascii_year_doi_and_arxiv_text_never_panics() {
    let record = json!({
        "title": "Über Text",
        "authors": "Jörg Müller",
        "year": "abcö 2022",
        "doi": "ödoi:10.1234/ABC",
        "arxiv_id": "ö2301.12345"
    });
    let map = record.as_object().expect("record");
    assert_eq!(gossamer_plugin::papers::record_year(map), "");
    assert_eq!(gossamer_plugin::papers::record_doi(map), None);
    assert_eq!(gossamer_plugin::papers::record_arxiv(map), None);
    let entry = gossamer_plugin::papers::canonical_entry(map);
    assert_eq!(entry["year"], "");
    assert_eq!(entry["doi"], "");

    let after_digits = json!({
        "title": "Paper",
        "authors": "Jane Doe",
        "published": "2022ö",
        "url": "öhttps://arxiv.org/abs/2301.12345v2"
    });
    let map = after_digits.as_object().expect("record");
    assert_eq!(gossamer_plugin::papers::record_year(map), "2022");
    assert_eq!(gossamer_plugin::papers::record_doi(map), None);
    assert_eq!(gossamer_plugin::papers::record_arxiv(map).as_deref(), Some("2301.12345"));

    assert_eq!(gossamer_plugin::papers::normalize_doi("https://ö.example/10.1234/ABC"), None);
    assert_eq!(gossamer_plugin::papers::normalize_doi("doi: ö10.1234/x"), None);
    assert_eq!(gossamer_plugin::papers::normalize_doi("ödoi:10.1234/x"), None);
    let versioned = json!({"title": "X", "arxiv_id": "ö2301.12345v2"});
    assert_eq!(gossamer_plugin::papers::record_arxiv(versioned.as_object().expect("record")), None);
}

#[test]
fn first_author_family_handles_trailing_initials_and_particles() {
    let family =
        |value: &str| gossamer_plugin::papers::first_author_family(Some(&Json::String(value.to_string())));
    assert_eq!(family("Vaswani A"), "Vaswani");
    assert_eq!(family("Vaswani A, Shazeer N"), "Vaswani");
    assert_eq!(family("van der Berg JH"), "van der Berg");
    assert_eq!(family("Ashish Vaswani"), "Vaswani");
    assert_eq!(family("Vaswani, Ashish"), "Vaswani");
    assert_eq!(family("Aristotle"), "Aristotle");
    let record = json!({"title": "Attention", "authors": "Vaswani A, Shazeer N", "year": 2017});
    assert_eq!(
        gossamer_plugin::papers::record_pdf_filename(Path::new("folder"), record.as_object().unwrap()),
        "2017 - Vaswani - Attention.pdf"
    );
}

#[test]
fn paper_list_accepts_a_utf8_bom_from_notepad() {
    let (_root, state) = make_state(local_settings(5.0));
    let temp = tempfile::tempdir().expect("tempdir");
    let list = temp.path().join("bom.json");
    let document = json!({
        "format": "gossamer.paper-list",
        "version": 1,
        "papers": [{
            "title": "BOM Paper",
            "authors": "Jane Doe",
            "year": "2024",
            "doi": "10.1234/bom",
            "address": "",
            "source": "manual",
            "date_added": "2026-01-01T00:00:00Z",
            "tags": [],
            "note": "",
            "file": ""
        }]
    });
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend(serde_json::to_vec_pretty(&document).unwrap());
    std::fs::write(&list, &bytes).expect("BOM list");
    let before = bytes.clone();
    let (result, host) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("paper_list_file", Value::Text(list.to_string_lossy().into_owned()))],
        json!({}),
    );
    let outputs = result.expect("BOM list reads");
    let papers = output(&outputs, "papers");
    assert_eq!(papers.as_array().map(Vec::len), Some(1));
    assert_eq!(papers[0]["title"], "BOM Paper");
    assert_eq!(std::fs::read(&list).expect("list bytes"), before, "read-only list changed");
    assert!(last_status(&host).contains("1 paper(s) in list"));

    let extra = json!({"title": "Added", "authors": "Jane Doe", "year": 2025, "doi": "10.1234/added"});
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![
            ("records", Value::Json(json!([extra]))),
            ("paper_list_file", Value::Text(list.to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("add to BOM list");
    assert_eq!(output(&outputs, "number").as_i64(), Some(2));
}

#[test]
fn paper_list_keeps_and_fills_the_first_pdf_address() {
    let (_root, state) = make_state(local_settings(5.0));
    let temp = tempfile::tempdir().expect("tempdir");
    let list = temp.path().join("pdfs.json");
    let list_text = list.to_string_lossy().into_owned();
    let record = json!({
        "title": "PDF Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.1234/pdf",
        "url": "https://example.org/landing",
        "pdf_url": "https://example.org/first.pdf",
        "full_text_url": "https://example.org/secondary.pdf"
    });
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("records", Value::Json(json!([record]))), ("paper_list_file", Value::Text(list_text.clone()))],
        json!({}),
    );
    let outputs = result.expect("paper list keeps pdf url");
    let papers = output(&outputs, "papers");
    assert_eq!(papers[0]["pdf_url"], "https://example.org/first.pdf", "{papers}");
    assert_eq!(papers[0]["address"], "https://example.org/landing", "{papers}");
    let stored: Json = serde_json::from_str(&std::fs::read_to_string(&list).unwrap()).unwrap();
    assert_eq!(stored["papers"][0]["pdf_url"], "https://example.org/first.pdf", "{stored}");

    let mut document = stored;
    document["papers"][0]["pdf_url"] = json!("");
    std::fs::write(&list, serde_json::to_string_pretty(&document).unwrap()).unwrap();
    let incoming = json!({
        "title": "PDF Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "doi:10.1234/PDF",
        "fields": {"openalex": {"open_access_pdf": {"url": "https://example.org/nested.pdf"}}}
    });
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("records", Value::Json(json!([incoming]))), ("paper_list_file", Value::Text(list_text))],
        json!({}),
    );
    let outputs = result.expect("paper list fills pdf url");
    let papers = output(&outputs, "papers");
    assert_eq!(papers[0]["pdf_url"], "https://example.org/nested.pdf", "{papers}");
    let stored: Json = serde_json::from_str(&std::fs::read_to_string(&list).unwrap()).unwrap();
    assert_eq!(stored["papers"][0]["pdf_url"], "https://example.org/nested.pdf", "{stored}");
}

#[test]
fn download_file_limit_counts_only_attempts_and_works_through_growing_list() {
    let (_root, state) = make_state(local_settings(5.0));
    let server = TestServer::start(|path| {
        if path == "/robots.txt" {
            return robots_allow();
        }
        if let Some(rest) = path.strip_prefix("/p").and_then(|rest| rest.strip_suffix(".pdf")) {
            if !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()) {
                return pdf_reply(format!("%PDF-1.4\npaper {rest}\n").as_bytes());
            }
        }
        Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() }
    });
    let folder = tempfile::tempdir().expect("folder");
    let folder_text = folder.path().to_string_lossy().into_owned();
    let records: Vec<Json> = (1..=7)
        .map(|number| {
            json!({
                "title": format!("Paper {number}"),
                "authors": "Jane Doe",
                "year": 2024,
                "doi": format!("10.1234/p{number}"),
                "pdf_url": format!("{}/p{number}.pdf", server.base)
            })
        })
        .collect();
    let run = |expected_files: usize, status_checks: &[&str]| {
        let (result, host) = run_node(
            &state,
            "gossamer.download_file",
            vec![
                ("address", Value::Json(Json::Array(records.clone()))),
                ("folder", Value::Text(folder_text.clone())),
            ],
            json!({"max_files": 3}),
        );
        let outputs = result.expect("limited growing list run");
        assert_eq!(output(&outputs, "failures"), json!([]), "{}", last_status(&host));
        assert_eq!(
            output(&outputs, "files").as_array().map(Vec::len),
            Some(expected_files),
            "{}",
            last_status(&host)
        );
        let status = last_status(&host);
        for check in status_checks {
            assert!(status.contains(check), "missing {check:?} in {status:?}");
        }
    };

    run(3, &["3 of 7", "3 saved", "limit of 3", "4 not attempted"]);
    run(6, &["6 of 7", "3 saved", "3 already there", "limit of 3", "1 not attempted"]);
    run(7, &["7 of 7", "1 saved", "6 already there", "0 failed"]);
    let files: Vec<PathBuf> = std::fs::read_dir(folder.path())
        .expect("read folder")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pdf"))
        .collect();
    assert_eq!(files.len(), 7, "{files:?}");
    for file in &files {
        assert_eq!(std::fs::read(file).unwrap().get(..5), Some(&b"%PDF-"[..]), "{file:?}");
    }
    let requests = server.requests();
    for number in 1..=7 {
        let path = format!("/p{number}.pdf");
        let count = requests.iter().filter(|request| request.ends_with(&path)).count();
        assert_eq!(count, 1, "{path} requested {count} times: {requests:?}");
    }
}

#[test]
fn download_file_limit_still_reports_papers_already_there_after_the_limit() {
    let (_root, state) = make_state(local_settings(5.0));
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/one.pdf" => pdf_reply(b"%PDF-1.4\none\n"),
        "/two.pdf" => pdf_reply(b"%PDF-1.4\ntwo\n"),
        "/three.pdf" => pdf_reply(b"%PDF-1.4\nthree\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let folder = tempfile::tempdir().expect("folder");
    let existing = folder.path().join("2024 - Doe - Fourth Paper.pdf");
    std::fs::write(&existing, b"%PDF-1.4\nfourth already\n").expect("existing pdf");
    let records = json!([
        {"title": "First Paper", "authors": "Jane Doe", "year": 2024, "doi": "10.1234/one",
         "pdf_url": format!("{}/one.pdf", server.base)},
        {"title": "Second Paper", "authors": "Jane Doe", "year": 2024, "doi": "10.1234/two",
         "pdf_url": format!("{}/two.pdf", server.base)},
        {"title": "Third Paper", "authors": "Jane Doe", "year": 2024, "doi": "10.1234/three",
         "pdf_url": format!("{}/three.pdf", server.base)},
        {"title": "Fourth Paper", "authors": "Jane Doe", "year": 2024, "doi": "10.1234/fourth"}
    ]);
    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(records)),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({"max_files": 2}),
    );
    let outputs = result.expect("limit with existing paper after it");
    let files = output(&outputs, "files");
    assert_eq!(files.as_array().map(Vec::len), Some(3), "{files}");
    assert_eq!(std::fs::read(&existing).expect("existing stays"), b"%PDF-1.4\nfourth already\n");
    let status = last_status(&host);
    assert!(status.contains("3 of 4"), "{status}");
    assert!(
        status.contains("2 saved")
            && status.contains("1 already there")
            && status.contains("0 failed")
            && status.contains("1 not attempted"),
        "{status}"
    );
    let requests = server.requests();
    assert!(requests.iter().all(|request| !request.ends_with("/three.pdf")), "{requests:?}");
}

#[test]
fn download_file_keeps_a_papers_base_name_when_another_paper_joins() {
    let (_root, state) = make_state(local_settings(5.0));
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/a.pdf" => pdf_reply(b"%PDF-1.4\nfirst paper\n"),
        "/b.pdf" => pdf_reply(b"%PDF-1.4\nsecond paper\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let folder = tempfile::tempdir().expect("folder");
    let folder_text = folder.path().to_string_lossy().into_owned();
    let first = json!({
        "title": "Same Title",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.1234/first",
        "pdf_url": format!("{}/a.pdf", server.base)
    });
    let second = json!({
        "title": "Same Title",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.1234/second",
        "pdf_url": format!("{}/b.pdf", server.base)
    });
    let base = folder.path().join("2024 - Doe - Same Title.pdf");
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![("address", Value::Json(json!([first.clone()]))), ("folder", Value::Text(folder_text.clone()))],
        json!({}),
    );
    let first_out = result.expect("first paper alone");
    assert_eq!(output(&first_out, "files"), json!([base.to_string_lossy().to_string()]));
    assert_eq!(std::fs::read(&base).unwrap(), b"%PDF-1.4\nfirst paper\n");
    let count_a =
        |server: &TestServer| server.requests().iter().filter(|request| request.ends_with("/a.pdf")).count();
    assert_eq!(count_a(&server), 1);

    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![("address", Value::Json(json!([first, second]))), ("folder", Value::Text(folder_text))],
        json!({}),
    );
    let outputs = result.expect("joined paper keeps base name");
    assert_eq!(output(&outputs, "failures"), json!([]), "{}", last_status(&host));
    let files = output(&outputs, "files");
    let files = files.as_array().expect("files");
    assert_eq!(files.len(), 2, "{files:?}");
    assert_eq!(files[0], base.to_string_lossy().as_ref(), "{files:?}");
    let second_path = PathBuf::from(files[1].as_str().expect("second path"));
    assert_ne!(second_path, base, "{files:?}");
    assert!(second_path.is_file(), "{second_path:?}");
    assert_eq!(std::fs::read(&base).unwrap(), b"%PDF-1.4\nfirst paper\n");
    assert_eq!(std::fs::read(&second_path).unwrap(), b"%PDF-1.4\nsecond paper\n");
    assert_eq!(count_a(&server), 1, "first paper was downloaded again");
    assert_eq!(server.requests().iter().filter(|request| request.ends_with("/b.pdf")).count(), 1);
}

#[test]
fn download_file_tries_arxiv_when_doi_lookup_finds_nothing() {
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/empty/works" => Reply {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            body: b"{\"results\":[]}".to_vec(),
        },
        "/arxiv/2301.12345.pdf" => pdf_reply(b"%PDF-1.4\narxiv fallback\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let (root, base_state) = make_state(local_settings(5.0));
    let _ = root;
    let mut state = Arc::try_unwrap(base_state).unwrap_or_else(|_| panic!("unique state"));
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", format!("{}/empty", server.base))
        .without_pacing()
        .with_retry_scale(0.0);
    let state = Arc::new(state);
    let folder = tempfile::tempdir().expect("folder");
    let record = json!({
        "title": "Arxiv Fallback",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.5555/EMPTY",
        "arxiv_id": "2301.12345"
    });
    gossamer_plugin::downloads::set_arxiv_base_for_tests(Some(format!("{}/arxiv", server.base)));
    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([record]))),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    gossamer_plugin::downloads::set_arxiv_base_for_tests(None);
    let outputs = result.expect("arxiv fallback after empty lookup");
    assert_eq!(output(&outputs, "failures"), json!([]), "{}", last_status(&host));
    let expected = folder.path().join("2024 - Doe - Arxiv Fallback.pdf");
    assert_eq!(std::fs::read(&expected).unwrap(), b"%PDF-1.4\narxiv fallback\n");
    let requests = server.requests();
    let works: Vec<usize> = requests
        .iter()
        .enumerate()
        .filter(|(_, r)| r.starts_with("GET /empty/works"))
        .map(|(i, _)| i)
        .collect();
    let arxiv: Vec<usize> = requests
        .iter()
        .enumerate()
        .filter(|(_, r)| r.ends_with("/arxiv/2301.12345.pdf"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(works.len(), 1, "{requests:?}");
    assert_eq!(arxiv.len(), 1, "{requests:?}");
    assert!(works[0] < arxiv[0], "arxiv was not tried after lookup: {requests:?}");
}

#[test]
fn download_file_tries_doi_lookup_once_and_then_arxiv_after_record_candidates_fail() {
    let server = TestServer::start_with_base(|base, path| match path {
        "/robots.txt" => robots_allow(),
        "/bad.pdf" => {
            Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() }
        }
        "/works" => Reply {
            status: 200,
            reason: "OK",
            content_type: "application/json",
            body: json!({
                "results": [{
                    "id": "https://openalex.org/W2",
                    "title": "Choices",
                    "publication_date": "2024-01-01",
                    "open_access": {"is_oa": true},
                    "best_oa_location": {"pdf_url": format!("{base}/lookup.pdf")}
                }]
            })
            .to_string()
            .into_bytes(),
        },
        "/lookup.pdf" => {
            Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() }
        }
        "/arxiv/2401.00001.pdf" => pdf_reply(b"%PDF-1.4\nfinal arxiv\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let (root, base_state) = make_state(local_settings(5.0));
    let _ = root;
    let mut state = Arc::try_unwrap(base_state).unwrap_or_else(|_| panic!("unique state"));
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", server.base.clone())
        .without_pacing()
        .with_retry_scale(0.0);
    let state = Arc::new(state);
    let folder = tempfile::tempdir().expect("folder");
    let record = json!({
        "title": "Choices",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.5555/CHOICE",
        "pdf_url": format!("{}/bad.pdf", server.base),
        "arxiv_id": "2401.00001v3"
    });
    gossamer_plugin::downloads::set_arxiv_base_for_tests(Some(format!("{}/arxiv", server.base)));
    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([record]))),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    gossamer_plugin::downloads::set_arxiv_base_for_tests(None);
    let outputs = result.expect("lookup then arxiv fallback");
    assert_eq!(output(&outputs, "failures"), json!([]), "{}", last_status(&host));
    let expected = folder.path().join("2024 - Doe - Choices.pdf");
    assert_eq!(std::fs::read(&expected).unwrap(), b"%PDF-1.4\nfinal arxiv\n");
    let requests = server.requests();
    let request_path = |request: &str| {
        request.split_whitespace().nth(1).unwrap_or("").split('?').next().unwrap_or("").to_string()
    };
    let position = |suffix: &str| {
        requests
            .iter()
            .position(|request| request_path(request) == suffix)
            .unwrap_or_else(|| panic!("missing {suffix}: {requests:?}"))
    };
    let bad = position("/bad.pdf");
    let works = position("/works");
    let lookup = position("/lookup.pdf");
    let arxiv = position("/arxiv/2401.00001.pdf");
    assert!(bad < works && works < lookup && lookup < arxiv, "{requests:?}");
    assert_eq!(requests.iter().filter(|request| request_path(request) == "/works").count(), 1);
}

#[test]
fn download_file_arxiv_fallback_stays_within_the_file_time_limit() {
    let server = TestServer::start(|path| match path {
        "/robots.txt" => robots_allow(),
        "/slow/works" => {
            thread::sleep(Duration::from_millis(900));
            Reply {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: b"{\"results\":[]}".to_vec(),
            }
        }
        "/arxiv/2501.00002.pdf" => pdf_reply(b"%PDF-1.4\narxiv too late\n"),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let (root, base_state) = make_state(local_settings(0.25));
    let _ = root;
    let mut state = Arc::try_unwrap(base_state).unwrap_or_else(|_| panic!("unique state"));
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", format!("{}/slow", server.base))
        .without_pacing()
        .with_retry_scale(0.0);
    let state = Arc::new(state);
    let folder = tempfile::tempdir().expect("folder");
    let record = json!({
        "title": "Too Slow",
        "authors": "Jane Doe",
        "year": 2025,
        "doi": "10.5555/SLOW",
        "arxiv_id": "2501.00002"
    });
    gossamer_plugin::downloads::set_arxiv_base_for_tests(Some(format!("{}/arxiv", server.base)));
    let started = Instant::now();
    let (result, _) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([record]))),
            ("folder", Value::Text(folder.path().to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    gossamer_plugin::downloads::set_arxiv_base_for_tests(None);
    assert!(started.elapsed() < Duration::from_secs(3), "fallback exceeded the file limit");
    let outputs = result.expect("timeout is a failure output");
    let failures = output(&outputs, "failures");
    assert_eq!(failures[0]["reason"], "timed out", "{failures}");
    assert!(
        server.requests().iter().all(|request| !request.ends_with("/arxiv/2501.00002.pdf")),
        "{:?}",
        server.requests()
    );
    assert!(!folder.path().join("2025 - Doe - Too Slow.pdf").exists());
}

#[test]
fn download_file_reports_list_update_failures_without_double_counting_failed() {
    let (_root, state) = make_state(local_settings(5.0));
    let work = tempfile::tempdir().expect("work");
    let folder = work.path().join("pdfs");
    std::fs::create_dir_all(&folder).expect("folder");
    let list = work.path().join("reading.json");
    let empty = json!({"format": "gossamer.paper-list", "version": 1, "papers": []});
    std::fs::write(&list, serde_json::to_string_pretty(&empty).unwrap()).expect("list");
    let existing = folder.join("2024 - Doe - Existing Paper.pdf");
    std::fs::write(&existing, b"%PDF-1.4\nexisting\n").expect("existing pdf");

    let list_for_server = list.clone();
    let server = TestServer::start(move |path| match path {
        "/robots.txt" => robots_allow(),
        "/new.pdf" => {
            std::fs::write(&list_for_server, "{ damaged").expect("corrupt list");
            pdf_reply(b"%PDF-1.4\nnew paper\n")
        }
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let new_record = json!({
        "title": "New Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.1234/new",
        "pdf_url": format!("{}/new.pdf", server.base)
    });
    let existing_record = json!({
        "title": "Existing Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.1234/existing"
    });
    let (result, host) = run_node(
        &state,
        "gossamer.download_file",
        vec![
            ("address", Value::Json(json!([new_record, existing_record]))),
            ("folder", Value::Text(folder.to_string_lossy().into_owned())),
            ("list_file", Value::Text(list.to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("downloads continue when the list update fails");
    let files = output(&outputs, "files");
    assert_eq!(files.as_array().map(Vec::len), Some(2), "{files}");
    assert_eq!(std::fs::read(folder.join("2024 - Doe - New Paper.pdf")).unwrap(), b"%PDF-1.4\nnew paper\n");
    assert_eq!(std::fs::read(&existing).unwrap(), b"%PDF-1.4\nexisting\n");
    let failures = output(&outputs, "failures");
    let failures = failures.as_array().expect("failures");
    assert_eq!(failures.len(), 2, "{failures:?}");
    let mut titles: Vec<&str> = failures.iter().filter_map(|f| f["title"].as_str()).collect();
    titles.sort_unstable();
    assert_eq!(titles, vec!["Existing Paper", "New Paper"], "{failures:?}");
    for failure in failures {
        assert_eq!(failure["reason"], "list update failed", "{failures:?}");
        assert!(failure.get("message").is_some(), "{failures:?}");
    }
    let status = last_status(&host);
    assert!(status.contains("2 of 2"), "{status}");
    assert!(
        status.contains("1 saved")
            && status.contains("1 already there")
            && status.contains("0 failed")
            && status.contains("2 list updates failed"),
        "{status}"
    );
}

#[test]
fn paper_list_missing_file_error_uses_the_current_input_name() {
    let (_root, state) = make_state(local_settings(5.0));
    let (result, host) = run_node(&state, "gossamer.paper_list", vec![], json!({}));
    let error = result.expect_err("paper list needs its file");
    assert!(error.contains("paper_list_file"), "{error}");
    assert!(!error.contains("'list_file'"), "{error}");
    assert!(last_status(&host).contains("paper list"));
}

#[test]
fn paper_list_stores_citation_venue_kind_and_publisher_and_only_fills_empty_fields() {
    let (_root, state) = make_state(local_settings(5.0));
    let temp = tempfile::tempdir().expect("tempdir");
    let list = temp.path().join("citations.json");
    let list_text = list.to_string_lossy().into_owned();

    let first = json!({
        "title": "Filled Fields Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.1234/filled",
        "source": "crossref",
        "raw": r#"{"message":{"type":"journal-article"}}"#
    });
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("records", Value::Json(json!([first]))), ("paper_list_file", Value::Text(list_text.clone()))],
        json!({}),
    );
    let outputs = result.expect("first paper with citation metadata");
    let papers = output(&outputs, "papers");
    assert_eq!(papers[0]["kind"], "journal-article", "{papers}");
    assert!(papers[0].get("venue").is_none(), "{papers}");
    assert!(papers[0].get("publisher").is_none(), "{papers}");

    let second = json!({
        "title": "Filled Fields Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "doi:10.1234/FILLED",
        "source": "crossref",
        "raw": r#"{"message":{"type":"proceedings-article","container-title":["Journal of Filled Fields"],"publisher":"Filled Press"}}"#
    });
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("records", Value::Json(json!([second]))), ("paper_list_file", Value::Text(list_text.clone()))],
        json!({}),
    );
    let outputs = result.expect("duplicate fills empty metadata");
    assert_eq!(output(&outputs, "number").as_i64(), Some(1));
    assert_eq!(output(&outputs, "added").as_array().map(Vec::len), Some(0));
    let papers = output(&outputs, "papers");
    assert_eq!(papers[0]["venue"], "Journal of Filled Fields", "{papers}");
    assert_eq!(papers[0]["kind"], "journal-article", "{papers}");
    assert_eq!(papers[0]["publisher"], "Filled Press", "{papers}");

    let third = json!({
        "title": "Filled Fields Paper",
        "authors": "Jane Doe",
        "year": 2024,
        "doi": "10.1234/filled",
        "source": "crossref",
        "raw": r#"{"message":{"type":"article","container-title":["Other Journal"],"publisher":"Other Press"}}"#
    });
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![("records", Value::Json(json!([third]))), ("paper_list_file", Value::Text(list_text.clone()))],
        json!({}),
    );
    let outputs = result.expect("known metadata is never overwritten");
    let papers = output(&outputs, "papers");
    assert_eq!(papers[0]["venue"], "Journal of Filled Fields", "{papers}");
    assert_eq!(papers[0]["kind"], "journal-article", "{papers}");
    assert_eq!(papers[0]["publisher"], "Filled Press", "{papers}");

    let unreadable = json!({
        "title": "Unreadable Citation Record",
        "authors": "John Smith",
        "year": 2025,
        "doi": "10.1234/unreadable",
        "source": "crossref",
        "raw": "[1, 2]"
    });
    let (result, _) = run_node(
        &state,
        "gossamer.paper_list",
        vec![
            ("records", Value::Json(json!([unreadable]))),
            ("paper_list_file", Value::Text(list_text.clone())),
        ],
        json!({}),
    );
    let outputs = result.expect("unreadable record is still stored");
    let papers = output(&outputs, "papers");
    assert_eq!(papers.as_array().map(Vec::len), Some(2), "{papers}");
    assert_eq!(papers[1]["title"], "Unreadable Citation Record", "{papers}");
    assert_eq!(papers[1]["doi"], "10.1234/unreadable", "{papers}");
    assert!(papers[1].get("venue").is_none(), "{papers}");
    assert!(papers[1].get("kind").is_none(), "{papers}");
    assert!(papers[1].get("publisher").is_none(), "{papers}");

    let stored: Json = serde_json::from_str(&std::fs::read_to_string(&list).unwrap()).unwrap();
    assert_eq!(stored["papers"][0]["venue"], "Journal of Filled Fields", "{stored}");
    assert_eq!(stored["papers"][0]["kind"], "journal-article", "{stored}");
    assert_eq!(stored["papers"][0]["publisher"], "Filled Press", "{stored}");
    assert!(stored["papers"][1].get("venue").is_none(), "{stored}");
    assert!(stored["papers"][1].get("kind").is_none(), "{stored}");
    assert!(stored["papers"][1].get("publisher").is_none(), "{stored}");
}

struct ScholarlyFixture {
    id: &'static str,
    query: &'static str,
    env: &'static [(&'static str, &'static str)],
    content_type: &'static str,
    body: &'static str,
}

const SEVEN_SCHOLARLY_FIXTURES: [ScholarlyFixture; 7] = [
    ScholarlyFixture {
        id: "openalex",
        query: "quantum",
        env: &[
            ("GOSSAMER_OPENALEX_KEY", "sk-openalex-test"),
            ("GOSSAMER_OPENALEX_EMAIL", "dev@example.test"),
        ],
        content_type: "application/json",
        body: r#"{"results":[{"id":"https://openalex.org/W1","display_name":"Quantum Paper","publication_year":2024,"doi":"https://doi.org/10.1234/q","cited_by_count":3,"authorships":[{"author":{"display_name":"Jane Doe"}}]}]}"#,
    },
    ScholarlyFixture {
        id: "crossref",
        query: "quantum",
        env: &[],
        content_type: "application/json",
        body: r#"{"message":{"items":[{"DOI":"10.1234/q","title":["Quantum Paper"],"published":{"date-parts":[[2024,1,1]]},"author":[{"family":"Doe","given":"Jane"}]}]}}"#,
    },
    ScholarlyFixture {
        id: "arxiv",
        query: "all:quantum",
        env: &[],
        content_type: "application/atom+xml",
        body: r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom"><entry><id>http://arxiv.org/abs/2401.00001v1</id><title>Quantum Paper</title><summary>An abstract.</summary><published>2024-01-01T00:00:00Z</published><author><name>Jane Doe</name></author><arxiv:primary_category term="cs.AI"/></entry></feed>"#,
    },
    ScholarlyFixture {
        id: "semanticscholar",
        query: "quantum",
        env: &[("GOSSAMER_SEMANTICSCHOLAR_API_KEY", "sk-s2-test")],
        content_type: "application/json",
        body: r#"{"data":[{"paperId":"p1","title":"Quantum Paper","abstract":"An abstract.","year":2024,"publicationDate":"2024-01-01","authors":[{"name":"Jane Doe"}],"citationCount":4,"referenceCount":2,"venue":"Journal","externalIds":{"DOI":"10.1234/q"},"url":"https://www.semanticscholar.org/paper/p1","openAccessPdf":{"url":"https://example.test/p1.pdf"},"fieldsOfStudy":["Computer Science"],"publicationTypes":["JournalArticle"]}],"next":null}"#,
    },
    ScholarlyFixture {
        id: "zenodo",
        query: "dataset",
        env: &[("GOSSAMER_ZENODO_TOKEN", "sk-zenodo-test")],
        content_type: "application/json",
        body: r#"{"hits":{"hits":[{"id":123,"metadata":{"title":"Quantum Dataset","publication_date":"2024-01-01","description":"<p>Dataset</p>","resource_type":{"id":"dataset"},"creators":[{"name":"Jane Doe"}]},"links":{"html":"https://zenodo.org/records/123"}}]}}"#,
    },
    ScholarlyFixture {
        id: "huggingface",
        query: "bert",
        env: &[("GOSSAMER_HF_TOKEN", "sk-hf-test")],
        content_type: "application/json",
        body: r#"[{"id":"org/model","modelId":"org/model","author":"org","pipeline_tag":"text-generation","library_name":"transformers","likes":1,"downloads":10,"tags":["arxiv:2401.00001"],"createdAt":"2024-01-01T00:00:00Z","lastModified":"2024-01-02T00:00:00Z"}]"#,
    },
    ScholarlyFixture {
        id: "huggingface-papers",
        query: "quantum",
        env: &[("GOSSAMER_HF_TOKEN", "sk-hf-test")],
        content_type: "application/json",
        body: r#"[{"paper":{"id":"2401.00001","title":"Quantum Paper","summary":"An abstract.","authors":[{"name":"Jane Doe"}],"publishedAt":"2024-01-01T00:00:00Z","upvotes":5}}]"#,
    },
];

fn bibtex_entry_parts(text: &str) -> (String, BTreeMap<String, String>) {
    let trimmed = text.trim();
    let after_at = trimmed.strip_prefix('@').unwrap_or_else(|| panic!("no entry type in {text:?}"));
    let open = after_at.find('{').unwrap_or_else(|| panic!("no brace in {text:?}"));
    let entry_type = after_at[..open].to_string();
    let body = &after_at[open + 1..];
    let (_, after_key) = body.split_once(',').unwrap_or_else(|| panic!("no key comma in {text:?}"));
    let mut fields = BTreeMap::new();
    for line in after_key.lines() {
        let line = line.trim().trim_end_matches(',');
        if line.is_empty() || line == "}" {
            continue;
        }
        let (name, value) =
            line.split_once(" = ").unwrap_or_else(|| panic!("bad field {line:?} in {text:?}"));
        let value =
            value.strip_prefix('{').and_then(|inner| inner.strip_suffix('}')).unwrap_or(value).to_string();
        fields.insert(name.to_string(), value);
    }
    (entry_type, fields)
}

#[test]
fn export_bibtex_from_paper_list_matches_direct_export_for_all_seven_scholarly_sources() {
    let (_root, state) = make_state(local_settings(5.0));
    let temp = tempfile::tempdir().expect("tempdir");
    for fixture in &SEVEN_SCHOLARLY_FIXTURES {
        let content_type = fixture.content_type;
        let body = fixture.body.to_string();
        let server = TestServer::start(move |_path| Reply {
            status: 200,
            reason: "OK",
            content_type,
            body: body.as_bytes().to_vec(),
        });
        let env: BTreeMap<String, String> =
            fixture.env.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect();
        let ctx = gossamer::sources::SourceContext::for_local_tests()
            .with_base_url(fixture.id, &server.base)
            .with_env_map(env);
        let records = gossamer::sources::search(
            &ctx,
            fixture.id,
            &gossamer::sources::SourceRequest::new(fixture.query, 5),
        )
        .unwrap_or_else(|error| panic!("{} recorded answer failed: {error}", fixture.id));
        assert_eq!(records.len(), 1, "{} returned {records:?}", fixture.id);

        let (direct_result, _) = run_node(
            &state,
            "gossamer.export_bibtex",
            vec![("records", Value::Json(Json::Array(records.clone())))],
            json!({}),
        );
        let direct_text = output(&direct_result.expect("direct export"), "text");
        let direct_text = direct_text.as_str().expect("direct bibtex");

        let list_path = temp.path().join(format!("{}.json", fixture.id));
        let (list_result, _) = run_node(
            &state,
            "gossamer.paper_list",
            vec![
                ("records", Value::Json(Json::Array(records))),
                ("paper_list_file", Value::Text(list_path.to_string_lossy().into_owned())),
            ],
            json!({}),
        );
        let list_outputs = list_result.unwrap_or_else(|error| panic!("{} paper list: {error}", fixture.id));
        let papers = output(&list_outputs, "papers");
        let (listed_result, _) =
            run_node(&state, "gossamer.export_bibtex", vec![("records", Value::Json(papers))], json!({}));
        let listed_text = output(&listed_result.expect("listed export"), "text");
        let listed_text = listed_text.as_str().expect("listed bibtex");

        let (direct_type, direct_fields) = bibtex_entry_parts(direct_text);
        let (listed_type, listed_fields) = bibtex_entry_parts(listed_text);
        assert_eq!(listed_type, direct_type, "{} entry type\n{direct_text}\n{listed_text}", fixture.id);
        for field in ["journal", "booktitle", "publisher", "year", "doi", "eprint", "archiveprefix"] {
            assert_eq!(
                listed_fields.get(field),
                direct_fields.get(field),
                "{} field {field}\ndirect:\n{direct_text}\nlisted:\n{listed_text}",
                fixture.id
            );
        }
        if fixture.id == "semanticscholar" {
            assert_eq!(direct_fields.get("journal").map(String::as_str), Some("Journal"));
        }
        if fixture.id == "zenodo" {
            assert_eq!(direct_type, "misc");
        }
    }
}
