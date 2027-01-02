// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! General node tests against local test servers, in-process through the same
//! node table Weave runs.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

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

struct ThreadTestEnv {
    _home: tempfile::TempDir,
    root: tempfile::TempDir,
    state: Arc<PluginState>,
}

thread_local! {
    static TEST_ENV: RefCell<Option<ThreadTestEnv>> = const { RefCell::new(None) };
}

/// Keep key discovery inside a temporary home, never the person's own folder.
/// The folder belongs to this test thread and deletes itself when the test
/// thread ends.
fn isolated_test_home() -> PathBuf {
    let _ = ensure_test_env();
    TEST_ENV.with(|slot| slot.borrow().as_ref().map(|env| env._home.path().to_path_buf()).expect("test home"))
}

fn ensure_test_env() -> Arc<PluginState> {
    TEST_ENV.with(|slot| {
        {
            let borrowed = slot.borrow();
            if let Some(env) = borrowed.as_ref() {
                let state = env.state.clone();
                gossamer_plugin::state::set_thread_state_for_tests(Some(state.clone()));
                return state;
            }
        }
        let home =
            tempfile::Builder::new().prefix("gossamer-plugin-node-tests-home-").tempdir().expect("test home");
        std::env::set_var("USERPROFILE", home.path());
        std::env::set_var("HOME", home.path());
        let root =
            tempfile::Builder::new().prefix("gossamer-plugin-node-tests-").tempdir().expect("state dir");
        std::fs::write(
            root.path().join("settings.json"),
            json!({
                "allow_private_addresses": true,
                "timeout_seconds": 10.0,
                "max_output_chars": 1_000_000,
                "max_download_bytes": 1_000_000
            })
            .to_string(),
        )
        .expect("settings");
        let state = Arc::new(PluginState::at(root.path().to_path_buf()).expect("state"));
        gossamer_plugin::state::set_thread_state_for_tests(Some(state.clone()));
        *slot.borrow_mut() = Some(ThreadTestEnv { _home: home, root, state: state.clone() });
        state
    })
}

fn test_state_dir() -> PathBuf {
    let _ = ensure_test_env();
    TEST_ENV.with(|slot| slot.borrow().as_ref().expect("env").root.path().to_path_buf())
}

fn init_state() {
    let _ = ensure_test_env();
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
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handler = Arc::new(handler);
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
        TestServer { base: format!("http://{address}"), requests, stop, handle: Some(handle) }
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

fn computing(
    kind: &str,
    ports: Vec<(&str, Value)>,
    params: Json,
) -> (Result<weave_node::Outputs, String>, RecordingHost) {
    if gossamer_plugin::state::thread_state_for_tests().is_none() {
        let _ = ensure_test_env();
    }
    let inputs = Inputs::new(
        ports.into_iter().map(|(name, value)| (name.to_string(), value)).collect(),
        params.as_object().cloned().unwrap_or_default(),
    );
    let mut host = RecordingHost::default();
    let mut ctx = Ctx::new(&mut host, None);
    let result = gossamer_plugin::WEAVE_NODES.compute(kind, &inputs, &mut ctx);
    (result, host)
}

fn output(outputs: &weave_node::Outputs, name: &str) -> Json {
    outputs.get(name).map(weave_node::Value::to_json).unwrap_or_else(|| panic!("missing output {name}"))
}

#[test]
fn read_web_page_returns_markdown_links_and_title() {
    let server = TestServer::start(|path| {
        match path {
        "/robots.txt" => Reply { status: 200, reason: "OK", content_type: "text/plain", body: b"User-agent: *\nDisallow:\n".to_vec() },
        _ => Reply {
            status: 200,
            reason: "OK",
            content_type: "text/html; charset=utf-8",
            body: b"<html><head><title>Local Page</title></head><body><p>Hello from the local page.</p><a href=\"/more\">More</a></body></html>".to_vec(),
        },
    }
    });
    let url = format!("{}/page", server.base);
    let (result, host) = computing("gossamer.read_web_page", vec![("address", Value::Text(url))], json!({}));
    let outputs = result.expect("read page");
    let markdown = output(&outputs, "markdown").as_str().unwrap_or("").to_string();
    assert!(markdown.contains("Hello from the local page"), "{markdown}");
    assert_eq!(output(&outputs, "title"), "Local Page");
    let links = output(&outputs, "links");
    assert!(links.as_array().is_some_and(|items| !items.is_empty()), "{links}");
    let status = host
        .displays
        .iter()
        .rev()
        .find(|(name, _)| name == "status")
        .map(|(_, value)| value.to_json())
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    assert!(status.contains("Local Page"), "{status}");
}

#[test]
fn read_web_page_outputs_a_long_page_whole() {
    let paragraphs = "Paragraph with enough words to make a long readable page. ".to_string().repeat(2000);
    let page = format!(
        "<html><head><title>Long Page</title></head><body><p>{paragraphs}</p><p>ENDMARK</p></body></html>"
    );
    let server = TestServer::start(move |path| {
        if path == "/robots.txt" {
            Reply {
                status: 200,
                reason: "OK",
                content_type: "text/plain",
                body: b"User-agent: *\nDisallow:\n".to_vec(),
            }
        } else {
            Reply {
                status: 200,
                reason: "OK",
                content_type: "text/html; charset=utf-8",
                body: page.clone().into_bytes(),
            }
        }
    });
    let url = format!("{}/long", server.base);
    let (result, host) = computing("gossamer.read_web_page", vec![("address", Value::Text(url))], json!({}));
    let outputs = result.expect("read long page");
    let markdown = output(&outputs, "markdown").as_str().unwrap_or("").to_string();
    assert!(markdown.chars().count() > 100_000, "long page was cut to {} chars", markdown.chars().count());
    assert!(markdown.trim_end().ends_with("ENDMARK"), "long page lost its end");
    let status = last_status(&host);
    assert!(!status.contains("truncated"), "{status}");
}

#[test]
fn read_web_page_says_when_the_page_exceeds_the_output_limit() {
    let paragraphs =
        "Paragraph with enough words to exceed the whole output limit. ".to_string().repeat(4500);
    let page = format!(
        "<html><head><title>Huge Page</title></head><body><p>{paragraphs}</p><p>ENDMARK</p></body></html>"
    );
    let server = TestServer::start(move |path| {
        if path == "/robots.txt" {
            Reply {
                status: 200,
                reason: "OK",
                content_type: "text/plain",
                body: b"User-agent: *\nDisallow:\n".to_vec(),
            }
        } else {
            Reply {
                status: 200,
                reason: "OK",
                content_type: "text/html; charset=utf-8",
                body: page.clone().into_bytes(),
            }
        }
    });
    let url = format!("{}/huge", server.base);
    let (result, host) = computing("gossamer.read_web_page", vec![("address", Value::Text(url))], json!({}));
    let outputs = result.expect("read huge page");
    let markdown = output(&outputs, "markdown").as_str().unwrap_or("").to_string();
    assert!(markdown.chars().count() > 100_000, "{}", markdown.chars().count());
    assert!(!markdown.trim_end().ends_with("ENDMARK"), "full huge page unexpectedly fit");
    let status = last_status(&host);
    assert!(status.contains("truncated"), "{status}");
}

#[test]
fn download_file_saves_into_the_chosen_folder_without_overwriting() {
    let server = TestServer::start(|_| Reply {
        status: 200,
        reason: "OK",
        content_type: "application/pdf",
        body: b"%PDF-1.4\nlocal test file\n".to_vec(),
    });
    let folder = test_state_dir().join("downloads-node");
    let url = format!("{}/file.pdf", server.base);
    let (result, _) = computing(
        "gossamer.download_file",
        vec![
            ("address", Value::Text(url.clone())),
            ("folder", Value::Text(folder.to_string_lossy().into_owned())),
        ],
        json!({}),
    );
    let outputs = result.expect("download");
    let first = output(&outputs, "file").as_str().expect("file").to_string();
    assert!(std::path::Path::new(&first).is_file(), "{first}");
    assert_eq!(std::fs::read(&first).expect("read"), b"%PDF-1.4\nlocal test file\n");

    let (result, _) = computing(
        "gossamer.download_file",
        vec![("address", Value::Text(url)), ("folder", Value::Text(folder.to_string_lossy().into_owned()))],
        json!({}),
    );
    let outputs = result.expect("second download");
    let second = output(&outputs, "file").as_str().expect("file").to_string();
    assert_ne!(first, second, "a second download must not overwrite the first");
    assert!(std::path::Path::new(&second).is_file());
}

#[test]
fn check_links_reports_all_results_and_the_working_addresses() {
    let server = TestServer::start(|path| match path {
        "/ok" => Reply { status: 200, reason: "OK", content_type: "text/plain", body: b"ok".to_vec() },
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let addresses = format!("{}/ok\n{}/missing", server.base, server.base);
    let (result, host) =
        computing("gossamer.check_links", vec![("addresses", Value::Text(addresses))], json!({}));
    let outputs = result.expect("check links");
    let results = output(&outputs, "results");
    assert_eq!(results.as_array().map(Vec::len), Some(2), "{results}");
    let working = output(&outputs, "working");
    let working_items = working.as_array().expect("working");
    assert_eq!(working_items.len(), 1, "{working}");
    assert_eq!(working_items[0], format!("{}/ok", server.base));
    let status = host
        .displays
        .iter()
        .rev()
        .find(|(name, _)| name == "status")
        .map(|(_, value)| value.to_json())
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    assert!(status.contains("1 of 2"), "{status}");
}

#[test]
fn check_links_keeps_commas_and_semicolons_and_accepts_a_list() {
    let server = TestServer::start(|path| match path {
        "/ok" | "/a,b;c" => {
            Reply { status: 200, reason: "OK", content_type: "text/plain", body: b"ok".to_vec() }
        }
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let punctuated = format!("{}/a,b;c", server.base);
    let (result, _) =
        computing("gossamer.check_links", vec![("addresses", Value::Text(punctuated.clone()))], json!({}));
    let outputs = result.expect("punctuated address");
    let results = output(&outputs, "results");
    assert_eq!(results.as_array().map(Vec::len), Some(1), "{results}");
    assert_eq!(results[0]["url"], punctuated, "{results}");
    let working = output(&outputs, "working");
    assert_eq!(working, json!([punctuated]), "{working}");

    // A Web Search results list or Read Web Page links list wires in directly.
    let list = json!([
        {"url": format!("{}/ok", server.base), "title": "OK"},
        {"url": format!("{}/missing", server.base), "title": "Missing"}
    ]);
    let (result, _) = computing("gossamer.check_links", vec![("addresses", Value::Json(list))], json!({}));
    let outputs = result.expect("list of result objects");
    let results = output(&outputs, "results");
    assert_eq!(results.as_array().map(Vec::len), Some(2), "{results}");
    let working = output(&outputs, "working");
    assert_eq!(working, json!([format!("{}/ok", server.base)]), "{working}");

    let list = json!([format!("{}/ok", server.base), format!("{}/missing", server.base)]);
    let (result, _) = computing("gossamer.check_links", vec![("addresses", Value::Json(list))], json!({}));
    let outputs = result.expect("list of strings");
    assert_eq!(output(&outputs, "results").as_array().map(Vec::len), Some(2));
}

#[test]
fn nodes_reject_missing_required_inputs_without_sending_anything() {
    init_state();
    for (kind, ports) in [
        ("gossamer.web_search", vec![]),
        ("gossamer.read_web_page", vec![]),
        ("gossamer.download_file", vec![]),
        ("gossamer.find_paper", vec![]),
        ("gossamer.check_links", vec![]),
    ] {
        let (result, _) = computing(kind, ports, json!({}));
        assert!(result.is_err(), "{kind} should refuse empty inputs");
        assert!(result.unwrap_err().contains(kind), "{kind} error should name the node");
    }
    let (result, _) =
        computing("gossamer.find_paper", vec![("doi", Value::Text("not a doi".to_string()))], json!({}));
    assert!(result.is_err(), "an invalid DOI is refused");

    for (kind, ports) in [
        ("gossamer.read_web_page", vec![("address", Value::Text("/home/me/page.html".into()))]),
        (
            "gossamer.download_file",
            vec![
                ("address", Value::Text("file:///C:/a.pdf".into())),
                (
                    "folder",
                    Value::Text(test_state_dir().join("bad-downloads").to_string_lossy().into_owned()),
                ),
            ],
        ),
        ("gossamer.check_links", vec![("addresses", Value::Text("ftp://example.org/a".into()))]),
    ] {
        let (result, _) = computing(kind, ports, json!({}));
        assert!(result.is_err(), "{kind} accepted a non-http address");
    }
}

fn research_state(root: &tempfile::TempDir, source: &str, base: &str) -> Arc<PluginState> {
    isolated_test_home();
    std::fs::write(
        root.path().join("settings.json"),
        json!({
            "allow_private_addresses": true,
            "timeout_seconds": 5.0,
            "max_output_chars": 1_000_000,
            "max_download_bytes": 1_000_000
        })
        .to_string(),
    )
    .expect("settings");
    let mut state = PluginState::at(root.path().to_path_buf()).expect("state");
    state.sources = state.sources.clone().with_base_url(source, base).without_pacing().with_retry_scale(0.0);
    Arc::new(state)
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
fn research_nodes_search_a_local_source_and_pass_provider_options() {
    let server = TestServer::start(|path| {
        if path == "/works" {
            Reply {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: br#"{"results":[{"id":"https://openalex.org/W1","title":"Quantum Paper","publication_year":2024}]}"#.to_vec(),
            }
        } else {
            Reply { status: 404, reason: "Not Found", content_type: "application/json", body: b"{}".to_vec() }
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = research_state(&root, "openalex", &server.base);
    gossamer_plugin::state::set_thread_state_for_tests(Some(state));

    // No provider saved: the node picks the area's keyless default (OpenAlex).
    let (result, host) = computing(
        "gossamer.research_scholarly",
        vec![("query", Value::Text("quantum".into()))],
        json!({"max_results": 2}),
    );
    let outputs = result.expect("scholarly search");
    let records = output(&outputs, "records");
    let failures = output(&outputs, "failures");
    assert_eq!(records.as_array().map(Vec::len), Some(1), "{records}");
    assert_eq!(records[0]["title"], "Quantum Paper", "{records}");
    assert_eq!(failures.as_array().map(Vec::len), Some(0), "{failures}");
    assert!(last_status(&host).contains("OpenAlex"), "{}", last_status(&host));
    assert!(server
        .requests()
        .iter()
        .any(|request| request.contains("search=quantum") && request.contains("per_page=2")));

    // Provider-specific settings reach the provider's request.
    let (result, _) = computing(
        "gossamer.research_scholarly",
        vec![("query", Value::Text("quantum".into()))],
        json!({
            "provider": "openalex",
            "max_results": 2,
            "filter": "publication_year:2024",
            "title": "Quantum"
        }),
    );
    let outputs = result.expect("scholarly search with options");
    assert_eq!(output(&outputs, "failures").as_array().map(Vec::len), Some(0));
    assert!(
        server.requests().iter().any(|request| request.contains("filter=")
            && request.contains("publication_year")
            && request.contains("title.search")),
        "{:?}",
        server.requests()
    );

    // Settings belonging to other providers are ignored, not sent.
    let (result, _) = computing(
        "gossamer.research_scholarly",
        vec![("query", Value::Text("quantum".into()))],
        json!({"provider": "openalex", "filter": "   ", "language": "FRA"}),
    );
    let outputs = result.expect("blank option ignored");
    assert_eq!(output(&outputs, "failures").as_array().map(Vec::len), Some(0));
    assert!(server.requests().iter().all(|request| !request.contains("language=")));

    gossamer_plugin::state::set_thread_state_for_tests(None);
}

#[test]
fn research_node_allows_a_blank_query_when_a_provider_option_is_set() {
    let server = TestServer::start(|path| {
        if path == "/works" {
            Reply {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: br#"{"results":[{"id":"https://openalex.org/W1","title":"Quantum Paper"}]}"#.to_vec(),
            }
        } else {
            Reply { status: 404, reason: "Not Found", content_type: "application/json", body: b"{}".to_vec() }
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = research_state(&root, "openalex", &server.base);
    gossamer_plugin::state::set_thread_state_for_tests(Some(state));

    let (result, _) = computing(
        "gossamer.research_scholarly",
        vec![("query", Value::Text(String::new()))],
        json!({"provider": "openalex", "filter": "publication_year:2024"}),
    );
    let outputs = result.expect("blank query with an option");
    assert_eq!(output(&outputs, "failures").as_array().map(Vec::len), Some(0));
    assert_eq!(output(&outputs, "records").as_array().map(Vec::len), Some(1));
    assert!(
        server.requests().iter().any(|request| request.contains("filter=publication_year")),
        "{:?}",
        server.requests()
    );

    gossamer_plugin::state::set_thread_state_for_tests(None);
}

#[test]
fn research_node_failures_are_reported_not_empty_results() {
    let server = TestServer::start(|path| {
        if path == "/works" {
            Reply {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                body: br#"{"results":[{"id":"https://openalex.org/W1","title":"Quantum Paper","publication_year":2024}]}"#.to_vec(),
            }
        } else {
            Reply { status: 404, reason: "Not Found", content_type: "application/json", body: b"{}".to_vec() }
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = research_state(&root, "openalex", &server.base);
    gossamer_plugin::state::set_thread_state_for_tests(Some(state));

    // A source that needs a key names the missing key and reports a failure.
    let (result, host) = computing(
        "gossamer.research_legal",
        vec![("query", Value::Text("free speech".into()))],
        json!({"provider": "courtlistener"}),
    );
    let outputs = result.expect("missing key is a failure output, not a crash");
    let records = output(&outputs, "records");
    let failures = output(&outputs, "failures");
    assert_eq!(records.as_array().map(Vec::len), Some(0), "{records}");
    let failures = failures.as_array().expect("failures array");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["provider"], "courtlistener");
    assert_eq!(failures[0]["name"], "CourtListener");
    assert_eq!(failures[0]["kind"], "MissingKey");
    assert_eq!(failures[0]["missing_keys"], json!(["GOSSAMER_COURTLISTENER_KEY"]));
    let message = failures[0]["message"].as_str().expect("message");
    assert!(message.contains("GOSSAMER_COURTLISTENER_KEY"), "{message}");
    let status = last_status(&host);
    assert!(status.contains("MissingKey") && status.contains("GOSSAMER_COURTLISTENER_KEY"), "{status}");

    // A source error (404) is also a failure entry, never an empty success.
    let server_error = TestServer::start(|_| Reply {
        status: 404,
        reason: "Not Found",
        content_type: "application/json",
        body: b"{}".to_vec(),
    });
    let failed = research_state(&root, "openalex", &server_error.base);
    gossamer_plugin::state::set_thread_state_for_tests(Some(failed));
    let (result, host) = computing(
        "gossamer.research_scholarly",
        vec![("query", Value::Text("quantum".into()))],
        json!({"provider": "openalex"}),
    );
    let outputs = result.expect("source failure output");
    assert_eq!(output(&outputs, "records").as_array().map(Vec::len), Some(0));
    let failures = output(&outputs, "failures");
    let failures = failures.as_array().expect("failures array");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["provider"], "openalex");
    assert_eq!(failures[0]["name"], "OpenAlex");
    assert_eq!(failures[0]["kind"], "SourceNotFound");
    assert!(failures[0]["message"].as_str().unwrap_or("").contains("openalex"));
    let status = last_status(&host);
    assert!(status.contains("failed") && status.contains("SourceNotFound"), "{status}");

    // A provider from another area, an empty query and a bad count are refused.
    let (result, _) = computing(
        "gossamer.research_legal",
        vec![("query", Value::Text("x".into()))],
        json!({"provider": "openalex"}),
    );
    let err = result.expect_err("provider outside the area");
    assert!(err.contains("gossamer.research_legal"), "{err}");
    assert!(err.contains("unknown provider"), "{err}");
    let (result, _) = computing("gossamer.research_scholarly", vec![], json!({}));
    assert!(result.expect_err("empty query").contains("gossamer.research_scholarly"));
    let (result, _) = computing(
        "gossamer.research_scholarly",
        vec![("query", Value::Text("x".into()))],
        json!({"provider": "openalex", "max_results": 101}),
    );
    assert!(result.expect_err("bad count").contains("max_results"));

    gossamer_plugin::state::set_thread_state_for_tests(None);
}
