// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! RPC tests against local test servers: status and keys (never the value),
//! research records and failures, general tools, download staging,
//! cancellation, time and size limits, and the standalone serve transport.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use std::path::{Path, PathBuf};

use gossamer_plugin::rpc;
use gossamer_plugin::state::PluginState;
use serde_json::{json, Value as Json};
use tempfile::TempDir;

#[derive(Clone)]
struct Reply {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Reply {
    fn html(body: &str) -> Reply {
        Reply {
            status: 200,
            reason: "OK",
            content_type: "text/html; charset=utf-8",
            body: body.as_bytes().to_vec(),
        }
    }

    fn json(body: &str) -> Reply {
        Reply { status: 200, reason: "OK", content_type: "application/json", body: body.as_bytes().to_vec() }
    }

    fn pdf() -> Reply {
        Reply {
            status: 200,
            reason: "OK",
            content_type: "application/pdf",
            body: b"%PDF-1.4\nlocal test file\n".to_vec(),
        }
    }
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
        let address = listener.local_addr().expect("local address");
        listener.set_nonblocking(true).expect("nonblocking");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handler = Arc::new(handler);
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
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
        .unwrap_or(raw.len());
    let mut body_have = raw.len().saturating_sub(header_end);
    let mut extra = [0u8; 2048];
    while body_have < content_length {
        match stream.read(&mut extra) {
            Ok(0) | Err(_) => break,
            Ok(read) => body_have += read,
        }
    }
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

static TEST_HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
static KEY_ENV_LOCK: Mutex<()> = Mutex::new(());

extern "C" fn cleanup_test_home() {
    if let Some(path) = TEST_HOME.get() {
        let _ = std::fs::remove_dir_all(path);
    }
}

/// Every test runs with a temporary home so key discovery never reads the
/// person's own `~/.gossamer` files. The folder is removed when the test
/// process exits.
fn isolated_test_home() -> &'static Path {
    TEST_HOME
        .get_or_init(|| {
            let home = tempfile::Builder::new()
                .prefix("gossamer-plugin-node-tests-home-")
                .tempdir()
                .expect("test home")
                .keep();
            // SAFETY: `cleanup_test_home` only reads the process-wide
            // `TEST_HOME` path and removes that temporary folder.
            unsafe {
                libc::atexit(cleanup_test_home);
            }
            std::env::set_var("USERPROFILE", &home);
            std::env::set_var("HOME", &home);
            home
        })
        .as_path()
}

struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvRestore {
    fn clear(keys: &[&'static str]) -> Self {
        let saved = keys.iter().map(|key| (*key, std::env::var_os(key))).collect();
        for key in keys {
            std::env::remove_var(key);
        }
        EnvRestore(saved)
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn state_with(root: &std::path::Path, settings: Json) -> PluginState {
    isolated_test_home();
    std::fs::write(root.join("settings.json"), settings.to_string()).expect("settings");
    PluginState::at(root.to_path_buf()).expect("state")
}

fn call(state: &PluginState, name: &str, params: Json) -> Result<Json, Json> {
    rpc::dispatch(state, name, &params, &|| false)
}

fn local_state(root: &TempDir) -> PluginState {
    state_with(
        root.path(),
        json!({
            "allow_private_addresses": true,
            "timeout_seconds": 5.0,
            "max_output_chars": 1_000_000,
            "max_download_bytes": 1_000_000,
        }),
    )
}

#[test]
fn status_reports_key_presence_without_the_key_value() {
    let _env_lock = KEY_ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let root = tempfile::tempdir().expect("tempdir");
    let secret = "sk-test-secret-value-123456789";
    std::fs::write(root.path().join("keys.json"), json!({"GOSSAMER_COURTLISTENER_KEY": secret}).to_string())
        .expect("keys");
    let state = state_with(root.path(), json!({"allow_private_addresses": false}));
    let status = call(&state, "gossamer.status", json!({})).expect("status");
    assert_eq!(status["ok"], true);
    let sources = status["sources"].as_array().expect("sources");
    let courtlistener =
        sources.iter().find(|source| source["id"] == "courtlistener").expect("courtlistener in status");
    assert_eq!(courtlistener["requires_key"], true);
    assert_eq!(courtlistener["has_key"], true);
    let congress = sources.iter().find(|source| source["id"] == "congress").expect("congress in status");
    assert_eq!(congress["has_key"], false);
    let openalex = sources.iter().find(|source| source["id"] == "openalex").expect("openalex in status");
    assert_eq!(openalex["requires_key"], false);
    assert_eq!(openalex["has_key"], true);
    let text = serde_json::to_string(&status).expect("serialize");
    assert!(!text.contains(secret), "status leaked a key value");
    assert!(!text.contains("123456789"), "status leaked part of a key value");
    assert_eq!(sources.len(), gossamer::sources::research_sources().len());
}

#[test]
fn research_searches_a_local_source_and_reports_missing_keys_by_name() {
    let _env_lock = KEY_ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let server = TestServer::start(|path| {
        if path == "/works" {
            Reply::json(
                r#"{"results":[{"id":"https://openalex.org/W1","title":"Quantum Paper","publication_year":2024}]}"#,
            )
        } else {
            Reply { status: 404, reason: "Not Found", content_type: "application/json", body: b"{}".to_vec() }
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let mut state = local_state(&root);
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", server.base.clone())
        .without_pacing()
        .with_retry_scale(0.0);
    let result = call(
        &state,
        "gossamer.research",
        json!({"query": "quantum", "provider": "openalex", "max_results": 3}),
    )
    .expect("research");
    assert_eq!(result["provider"], "openalex");
    assert_eq!(result["area"], "scholarly");
    let records = result["results"].as_array().expect("records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["title"], "Quantum Paper");
    assert!(server.requests().iter().any(|request| request.contains("/works")));

    // Provider-specific options from the catalogue reach the request; options
    // the provider does not accept are refused before any request.
    let with_options = call(
        &state,
        "gossamer.research",
        json!({
            "query": "quantum",
            "provider": "openalex",
            "max_results": 3,
            "options": {"filter": "publication_year:2024"}
        }),
    )
    .expect("research with a catalogue option");
    assert_eq!(with_options["provider"], "openalex");
    assert!(
        server.requests().iter().any(|request| request.contains("filter=publication_year")),
        "{:?}",
        server.requests()
    );
    let bad_option = call(
        &state,
        "gossamer.research",
        json!({
            "query": "quantum",
            "provider": "openalex",
            "options": {"language": "FRA"}
        }),
    )
    .expect_err("option belonging to another provider");
    assert_eq!(bad_option["code"], rpc::INVALID_PARAMS, "{bad_option}");

    let missing =
        call(&state, "gossamer.research", json!({"query": "free speech", "provider": "courtlistener"}))
            .expect_err("middleware key");
    assert_eq!(missing["code"], rpc::CALL_FAILED);
    assert_eq!(missing["data"]["kind"], "MissingKey");
    let message = missing["message"].as_str().expect("message");
    assert!(message.contains("GOSSAMER_COURTLISTENER_KEY"), "{message}");
}

#[test]
fn research_allows_a_blank_query_when_a_provider_option_is_set() {
    let server = TestServer::start(|path| {
        if path == "/works" {
            Reply::json(r#"{"results":[{"id":"https://openalex.org/W1","title":"Quantum Paper"}]}"#)
        } else {
            Reply { status: 404, reason: "Not Found", content_type: "application/json", body: b"{}".to_vec() }
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let mut state = local_state(&root);
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", server.base.clone())
        .without_pacing()
        .with_retry_scale(0.0);

    let empty = call(&state, "gossamer.research", json!({"query": "   ", "provider": "openalex"}))
        .expect_err("blank query without options is refused");
    assert_eq!(empty["code"], rpc::INVALID_PARAMS, "{empty}");
    assert!(empty["message"].as_str().unwrap_or("").contains("'query' is required"), "{empty}");

    let blank_option = call(
        &state,
        "gossamer.research",
        json!({"query": "", "provider": "openalex", "options": {"filter": "   "}}),
    )
    .expect_err("blank option does not count as set");
    assert_eq!(blank_option["code"], rpc::INVALID_PARAMS, "{blank_option}");

    let browsed = call(
        &state,
        "gossamer.research",
        json!({"query": "", "provider": "openalex", "options": {"filter": "publication_year:2024"}}),
    )
    .expect("blank query with an option");
    assert_eq!(browsed["results"].as_array().map(Vec::len), Some(1), "{browsed}");
    assert!(
        server
            .requests()
            .iter()
            .any(|request| request.contains("filter=publication_year") && request.contains("search=")),
        "{:?}",
        server.requests()
    );

    // When the source itself needs a text, the library answers with that rule.
    let needs_text = call(
        &state,
        "gossamer.research",
        json!({"query": "", "provider": "hudoc", "options": {"language": "ENG"}}),
    )
    .expect_err("library rejects blank text");
    assert!(needs_text["message"].as_str().unwrap_or("").contains("needs a text query"), "{needs_text}");
}

#[test]
fn research_errors_are_typed_and_never_look_like_empty_results() {
    let server = TestServer::start(|_| Reply {
        status: 404,
        reason: "Not Found",
        content_type: "application/json",
        body: b"{}".to_vec(),
    });
    let root = tempfile::tempdir().expect("tempdir");
    let mut state = local_state(&root);
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", server.base.clone())
        .without_pacing()
        .with_retry_scale(0.0);
    let error = call(&state, "gossamer.research", json!({"query": "x", "provider": "openalex"}))
        .expect_err("404 is a failure");
    assert_eq!(error["code"], rpc::CALL_FAILED);
    assert_eq!(error["data"]["kind"], "SourceNotFound");
    assert_eq!(error["data"]["provider"], "openalex");
}

#[test]
fn inspect_check_download_discover_and_crawl_use_data_answers() {
    let pages = TestServer::start(|path| {
        match path {
        "/robots.txt" => Reply { status: 200, reason: "OK", content_type: "text/plain", body: b"User-agent: *\nDisallow:\n".to_vec() },
        "/file.pdf" => Reply::pdf(),
        "/sitemap.xml" => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
        _ => Reply::html(
            "<html><head><title>Local Page</title><link rel=\"alternate\" type=\"application/rss+xml\" href=\"/feed.xml\"></head><body><p>Hello local page.</p><a href=\"/file.pdf\">file</a></body></html>",
        ),
    }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = local_state(&root);

    let page =
        call(&state, "gossamer.inspect", json!({"url": format!("{}/page", pages.base)})).expect("inspect");
    assert!(page["markdown"].as_str().unwrap_or("").contains("Hello local page"), "{page}");
    assert_eq!(page["metadata"]["title"], "Local Page", "{page}");

    let checked = call(
        &state,
        "gossamer.check",
        json!({"urls": [format!("{}/page", pages.base), format!("{}/file.pdf", pages.base)]}),
    )
    .expect("check");
    assert_eq!(checked["count"], 2);
    assert_eq!(checked["summary"]["ok"], 2, "{checked}");

    let downloaded = call(&state, "gossamer.download", json!({"source": format!("{}/file.pdf", pages.base)}))
        .expect("download");
    assert_eq!(downloaded["status"], "downloaded");
    let file = downloaded["file"].as_str().expect("file path");
    let path = std::path::PathBuf::from(file);
    assert!(path.is_file(), "staged file missing: {file}");
    assert!(path.starts_with(root.path().join("downloads")), "{file}");
    assert!(downloaded["staging_folder"].as_str().is_some());

    let discovered =
        call(&state, "gossamer.discover", json!({"url": format!("{}/page", pages.base)})).expect("discover");
    assert!(discovered.is_object() || discovered.is_array(), "{discovered}");

    let crawled = call(
        &state,
        "gossamer.crawl",
        json!({"root_url": format!("{}/page", pages.base), "max_pages": 3, "max_depth": 1}),
    )
    .expect("crawl");
    assert!(crawled.is_object(), "{crawled}");
}

fn make_dir_link(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link)
    }
}

fn set_file_age(path: &std::path::Path, age: Duration) {
    let file = std::fs::OpenOptions::new().write(true).open(path).expect("open for mtime");
    file.set_modified(std::time::SystemTime::now() - age).expect("set modified time");
}

#[test]
fn downloads_use_a_fresh_staging_folder_per_call_except_resume() {
    let server = TestServer::start(|_| Reply::pdf());
    let root = tempfile::tempdir().expect("tempdir");
    let state = Arc::new(local_state(&root));
    let source = format!("{}/file.pdf", server.base);

    let first = call(&state, "gossamer.download", json!({"source": source})).expect("first download");
    let second = call(&state, "gossamer.download", json!({"source": source})).expect("second download");
    assert_ne!(first["staging_folder"], second["staging_folder"], "{first} / {second}");
    assert_ne!(first["file"], second["file"], "{first} / {second}");
    for report in [&first, &second] {
        let file = std::path::PathBuf::from(report["file"].as_str().expect("file"));
        assert!(file.is_file(), "{file:?}");
        assert!(file.starts_with(root.path().join("downloads")), "{file:?}");
    }

    // Two calls at once no longer write the same file.
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let state = Arc::clone(&state);
        let source = source.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            barrier.wait();
            call(&state, "gossamer.download", json!({"source": source}))
        }));
    }
    let mut files = Vec::new();
    for handle in handles {
        let report = handle.join().expect("join").expect("concurrent download");
        let file = report["file"].as_str().expect("file").to_string();
        assert!(std::path::Path::new(&file).is_file(), "{file}");
        files.push(file);
    }
    assert_ne!(files[0], files[1], "concurrent downloads shared a file");

    // resume reuses the same source folder.
    let resumed = call(&state, "gossamer.download", json!({"source": source, "resume": true}))
        .expect("first resume download");
    let resumed_again = call(&state, "gossamer.download", json!({"source": source, "resume": true}))
        .expect("second resume download");
    assert_eq!(resumed["staging_folder"], resumed_again["staging_folder"]);
    assert_eq!(resumed["file"], resumed_again["file"]);
    assert!(std::path::Path::new(resumed["file"].as_str().expect("file")).is_file());
}

#[test]
fn startup_cleanup_deletes_only_stale_staged_files_and_never_follows_links_out() {
    let root = tempfile::tempdir().expect("tempdir");
    let downloads = root.path().join("downloads");
    let old_folder = downloads.join("old");
    let new_folder = downloads.join("new");
    std::fs::create_dir_all(&old_folder).expect("old folder");
    std::fs::create_dir_all(&new_folder).expect("new folder");
    let stale = old_folder.join("stale.bin");
    let fresh = new_folder.join("fresh.bin");
    std::fs::write(&stale, b"old").expect("stale");
    std::fs::write(&fresh, b"new").expect("fresh");
    set_file_age(&stale, Duration::from_secs(3 * 24 * 60 * 60));
    let stale_text = std::fs::read(&stale).expect("read stale");

    let outside = tempfile::tempdir().expect("outside");
    let outside_file = outside.path().join("keep.bin");
    std::fs::write(&outside_file, b"outside").expect("outside file");
    set_file_age(&outside_file, Duration::from_secs(3 * 24 * 60 * 60));
    let escape = downloads.join("escape");
    let linked = make_dir_link(outside.path(), &escape).is_ok();

    let _state = PluginState::at(root.path().to_path_buf()).expect("state startup cleanup");
    assert!(!stale.exists(), "stale staged file was not deleted");
    assert_eq!(std::fs::read(&fresh).expect("fresh kept"), b"new");
    if linked {
        assert_eq!(
            std::fs::read(&outside_file).expect("outside file must not be deleted"),
            b"outside",
            "outside file was deleted through a link"
        );
    }
    assert_eq!(stale_text, b"old");
}

#[test]
fn resume_refuses_a_staging_folder_or_file_that_is_a_link_out_of_downloads() {
    let server = TestServer::start(|_| Reply::pdf());
    let root = tempfile::tempdir().expect("tempdir");
    let state = local_state(&root);
    let source = format!("{}/file.pdf", server.base);
    let downloads = root.path().join("downloads");
    std::fs::create_dir_all(&downloads).expect("downloads");
    let folder = downloads.join(format!("{:016x}", gossamer_plugin::util::fnv1a64(&source)));
    let outside = tempfile::tempdir().expect("outside");
    if make_dir_link(outside.path(), &folder).is_ok() {
        let error = call(&state, "gossamer.download", json!({"source": source, "resume": true}))
            .expect_err("linked folder is refused");
        assert_eq!(error["code"], rpc::CALL_FAILED, "{error}");
        assert!(error["message"].as_str().unwrap_or("").contains("link"), "{error}");
        assert!(!outside.path().join("file.pdf").exists(), "wrote through a folder link");
    } else {
        eprintln!("skipping folder-link assertion: this OS refused to create a symlink");
    }

    // Now a normal resume folder with a linked target file.
    let _ = std::fs::remove_dir_all(&downloads);
    let folder = downloads.join(format!("{:016x}", gossamer_plugin::util::fnv1a64(&source)));
    std::fs::create_dir_all(&folder).expect("resume folder");
    let outside_file = outside.path().join("target.pdf");
    std::fs::write(&outside_file, b"outside target").expect("outside target");
    let link_file = folder.join("file.pdf");
    let file_linked = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_file, &link_file).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&outside_file, &link_file).is_ok()
        }
    };
    if file_linked {
        let error = call(&state, "gossamer.download", json!({"source": source, "resume": true}))
            .expect_err("linked target is refused");
        assert_eq!(error["code"], rpc::CALL_FAILED, "{error}");
        assert!(error["message"].as_str().unwrap_or("").contains("link"), "{error}");
        assert_eq!(std::fs::read(&outside_file).expect("outside target"), b"outside target");
    } else {
        eprintln!("skipping file-link assertion: this OS refused to create a symlink");
    }
}

#[test]
fn cite_formats_data_and_download_rejects_a_caller_chosen_folder() {
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(root.path(), json!({"allow_private_addresses": false}));
    let cited = call(&state, "gossamer.cite", json!({"style": "bibtex", "results": ["10.1234/example"]}))
        .expect("cite");
    assert_eq!(cited["style"], "bibtex");
    assert!(cited["text"].as_str().unwrap_or("").contains("10.1234/example"), "{cited}");

    let rejected = call(
        &state,
        "gossamer.download",
        json!({"source": "https://example.org/a.pdf", "output_path": "C:/somewhere/a.pdf"}),
    )
    .expect_err("output_path is not an argument");
    assert_eq!(rejected["code"], rpc::INVALID_PARAMS);

    for forbidden in [
        ("gossamer.status", json!({"cache_dir": "x"})),
        ("gossamer.inspect", json!({"url": "https://example.org", "allow_private": true})),
        ("gossamer.research", json!({"query": "x", "provider": "openalex", "key_file": "x"})),
    ] {
        let error = call(&state, forbidden.0, forbidden.1).expect_err("unknown field");
        assert_eq!(error["code"], rpc::INVALID_PARAMS, "{error}");
    }
}

fn check_params(name: &str, overrides: Json) -> Result<(), String> {
    let method = rpc::method(name).unwrap_or_else(|| panic!("method {name}"));
    let mut sample = (method.defaults)();
    for (key, value) in overrides.as_object().expect("overrides object") {
        sample[key.clone()] = value.clone();
    }
    (method.check)(sample)
}

#[test]
fn extract_takes_an_address_or_an_absolute_file_and_never_a_caller_folder() {
    let root = tempfile::tempdir().expect("tempdir");
    let state = local_state(&root);
    let document = root.path().join("note.txt");
    std::fs::write(&document, "hello from a local file").expect("document");
    let path = document.to_string_lossy().into_owned();

    let extracted = call(&state, "gossamer.extract", json!({"file": path})).expect("extract local file");
    assert!(extracted["content"].as_str().unwrap_or("").contains("hello from a local file"), "{extracted}");

    let stored = call(&state, "gossamer.extract", json!({"file": path, "store": true})).expect("store");
    let directory = stored["stored"]["directory"].as_str().expect("stored directory");
    let stored_dir = std::path::PathBuf::from(directory);
    assert!(
        stored_dir.starts_with(root.path().join("extracts")),
        "stored outside the plugin's folder: {directory}"
    );
    assert!(stored_dir.is_dir());

    for params in [
        json!({"file": "relative/note.txt"}),
        json!({"url": path}),
        json!({"url": "file:///C:/secret.txt"}),
        json!({"url": "ftp://example.org/note.txt"}),
        json!({"url": "https://example.org/note.txt", "file": path}),
        json!({"source": "https://example.org/note.txt"}),
        json!({"url": "https://example.org/note.txt", "store_dir": "C:/elsewhere"}),
        json!({}),
    ] {
        let error = call(&state, "gossamer.extract", params.clone()).expect_err("refused extract params");
        assert_eq!(error["code"], rpc::INVALID_PARAMS, "{params}: {error}");
    }
}

#[test]
fn cite_takes_http_addresses_or_records_and_local_pdfs_in_files() {
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(root.path(), json!({"allow_private_addresses": false}));
    let pdf = root.path().join("local.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\nlocal paper 10.1234/localpdf\n").expect("pdf");
    let path = pdf.to_string_lossy().into_owned();

    let cited =
        call(&state, "gossamer.cite", json!({"style": "bibtex", "files": [path]})).expect("cite local PDF");
    assert!(cited["text"].as_str().unwrap_or("").contains("10.1234/localpdf"), "{cited}");

    for params in [
        json!({"style": "bibtex", "results": [path]}),
        json!({"style": "bibtex", "results": ["file:///C:/local.pdf"]}),
        json!({"style": "bibtex", "results": ["ftp://example.org/paper.pdf"]}),
        json!({"style": "bibtex", "results": ["relative/paper.pdf"]}),
        json!({"style": "bibtex", "results": ["10.1234/example"], "from_pdf": true}),
        json!({"style": "bibtex", "files": ["relative/paper.pdf"]}),
        json!({"style": "bibtex"}),
    ] {
        let error = call(&state, "gossamer.cite", params.clone()).expect_err("refused cite params");
        assert_eq!(error["code"], rpc::INVALID_PARAMS, "{params}: {error}");
    }
}

#[test]
fn every_address_field_refuses_local_paths_and_non_http_schemes() {
    let cases: &[(&str, Json, bool)] = &[
        ("gossamer.inspect", json!({"url": "https://example.org/page"}), true),
        ("gossamer.inspect", json!({"url": "C:/Users/me/page.html"}), false),
        ("gossamer.inspect", json!({"url": "file:///tmp/page.html"}), false),
        ("gossamer.inspect", json!({"url": "ftp://example.org/page"}), false),
        ("gossamer.discover", json!({"url": "https://example.org/"}), true),
        ("gossamer.discover", json!({"url": "/home/me/site"}), false),
        ("gossamer.download", json!({"source": "https://example.org/a.pdf"}), true),
        ("gossamer.download", json!({"source": "C:/Users/me/a.pdf"}), false),
        (
            "gossamer.download",
            json!({"source": "https://example.org/a.pdf", "try_mirrors": ["https://example.org/b.pdf"]}),
            true,
        ),
        (
            "gossamer.download",
            json!({"source": "https://example.org/a.pdf", "try_mirrors": ["file:///tmp/b.pdf"]}),
            false,
        ),
        ("gossamer.crawl", json!({"root_url": "https://example.org/"}), true),
        ("gossamer.crawl", json!({"root_url": "C:/Users/me/site/index.html"}), false),
        (
            "gossamer.crawl",
            json!({"root_url": "https://example.org/", "seed_urls": ["https://example.org/a"]}),
            true,
        ),
        (
            "gossamer.crawl",
            json!({"root_url": "https://example.org/", "seed_urls": ["ftp://example.org/a"]}),
            false,
        ),
        ("gossamer.check", json!({"urls": ["https://example.org/a"]}), true),
        ("gossamer.check", json!({"urls": ["/home/me/a"]}), false),
    ];
    for (method, params, allowed) in cases {
        let result = check_params(method, params.clone());
        if *allowed {
            assert!(result.is_ok(), "{method} refused {params}: {result:?}");
        } else {
            assert!(result.is_err(), "{method} accepted {params}");
        }
    }
}

#[test]
fn missing_plugin_keys_json_falls_back_to_the_normal_gossamer_key_files_without_writing() {
    let _env_lock = KEY_ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = isolated_test_home();
    let _env = EnvRestore::clear(&[
        "USERPROFILE",
        "HOME",
        "GOSSAMER_KEYSTORE",
        "GOSSAMER_CONFIG",
        "GOSSAMER_COURTLISTENER_KEY",
        "STITCH_COURTLISTENER_KEY",
        "GOSSAMER_CONGRESS_KEY",
        "STITCH_CONGRESS_KEY",
        "GOSSAMER_EPO_KEY",
        "STITCH_EPO_KEY",
    ]);
    let home = tempfile::tempdir().expect("home");
    std::env::set_var("USERPROFILE", home.path());
    std::env::set_var("HOME", home.path());
    let gossamer_dir = home.path().join(".gossamer");
    std::fs::create_dir_all(&gossamer_dir).expect("gossamer home");

    let secret = "normal-key-secret-987654321";
    let normal_keys = gossamer_dir.join("keys.json");
    let normal_text = json!({"GOSSAMER_COURTLISTENER_KEY": secret}).to_string();
    std::fs::write(&normal_keys, &normal_text).expect("normal keys");

    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(root.path().join("settings.json"), json!({"allow_private_addresses": true}).to_string())
        .expect("settings");
    let mut state = PluginState::at(root.path().to_path_buf()).expect("state");
    assert!(!root.path().join("keys.json").exists(), "plugin keys.json must not be created");

    let status = call(&state, "gossamer.status", json!({})).expect("status");
    let courtlistener = status["sources"]
        .as_array()
        .expect("sources")
        .iter()
        .find(|source| source["id"] == "courtlistener")
        .expect("courtlistener");
    assert_eq!(courtlistener["has_key"], true, "{status}");
    assert!(!serde_json::to_string(&status).expect("json").contains(secret));
    assert!(!root.path().join("keys.json").exists(), "status must not create plugin keys.json");
    assert_eq!(std::fs::read_to_string(&normal_keys).expect("normal keys"), normal_text);

    // The library source call resolves the same normal key file.
    let server = TestServer::start(|path| {
        if path == "/search/" {
            Reply::json(r#"{"results":[]}"#)
        } else {
            Reply { status: 404, reason: "Not Found", content_type: "application/json", body: b"{}".to_vec() }
        }
    });
    state.sources = state
        .sources
        .clone()
        .with_base_url("courtlistener", server.base.clone())
        .without_pacing()
        .with_retry_scale(0.0);
    let found = call(&state, "gossamer.research", json!({"query": "test", "provider": "courtlistener"}))
        .expect("research finds key through normal key file");
    assert_eq!(found["results"].as_array().map(Vec::len), Some(0), "{found}");
    assert!(server.requests().iter().any(|request| request.contains("/search/")));

    // GOSSAMER_KEYSTORE is Gossamer's normal env keystore too.
    let env_keys = home.path().join("env_keys.json");
    std::fs::write(&env_keys, json!({"GOSSAMER_CONGRESS_KEY": "env-secret"}).to_string()).expect("env keys");
    std::env::set_var("GOSSAMER_KEYSTORE", &env_keys);
    assert!(state.setting_present("GOSSAMER_CONGRESS_KEY"));
    assert!(!root.path().join("keys.json").exists());

    // The keystore field of Gossamer's normal config file works as well.
    std::env::remove_var("GOSSAMER_KEYSTORE");
    let config_keys = home.path().join("config_keys.json");
    std::fs::write(&config_keys, json!({"GOSSAMER_EPO_KEY": "config-secret"}).to_string())
        .expect("config keys");
    std::fs::write(
        gossamer_dir.join("config.json"),
        json!({"keystore": config_keys.to_string_lossy()}).to_string(),
    )
    .expect("config");
    assert!(state.setting_present("GOSSAMER_EPO_KEY"));
    assert!(!root.path().join("keys.json").exists());
    assert_eq!(std::fs::read_to_string(&normal_keys).expect("normal keys"), normal_text);
}

#[test]
fn browser_modes_are_removed_from_rpc_and_static_mode_is_forced() {
    let contract = gossamer_plugin::contract::generate();
    let methods = contract["methods"].as_array().expect("methods");
    for (name, params) in [
        ("gossamer.search", json!({"query": "rust", "use_smart": "static"})),
        ("gossamer.inspect", json!({"url": "https://example.org/", "use_smart": "auto"})),
        ("gossamer.crawl", json!({"root_url": "https://example.org/", "use_smart": "browser"})),
    ] {
        let error = check_params(name, params.clone()).expect_err("use_smart is not an argument");
        assert!(error.contains("use_smart"), "{name}: {error}");
        let properties = methods.iter().find(|method| method["name"] == name).expect("contract method")
            ["params"]["properties"]
            .as_object()
            .expect("properties");
        assert!(!properties.contains_key("use_smart"), "{name} contract still has use_smart");
    }
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(root.path(), json!({}));
    assert_eq!(state.tool_settings().fetch_mode.as_deref(), Some("static"));
}

#[test]
fn private_addresses_are_refused_unless_the_plugin_setting_allows_them() {
    let server = TestServer::start(|_| Reply::html("<html><body>secret</body></html>"));
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(root.path(), json!({"allow_private_addresses": false}));
    let error = call(&state, "gossamer.inspect", json!({"url": format!("{}/page", server.base)}))
        .expect_err("loopback refused");
    assert_eq!(error["code"], rpc::CALL_FAILED, "{error}");
    let text = error["message"].as_str().unwrap_or("").to_lowercase();
    assert!(text.contains("block") || text.contains("private") || text.contains("not a public"), "{error}");

    // An environment variable cannot widen the plugin's policy.
    let state = state_with(root.path(), json!({"allow_private_addresses": true}));
    let page = call(&state, "gossamer.inspect", json!({"url": format!("{}/page", server.base)}))
        .expect("allowed by the plugin's setting");
    assert!(page["markdown"].as_str().unwrap_or("").contains("secret"));
}

#[test]
fn a_call_can_be_cancelled_while_it_waits_for_a_slow_server() {
    let server = TestServer::start(|_| {
        thread::sleep(Duration::from_millis(1200));
        Reply::html("<html><body>slow</body></html>")
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = Arc::new(local_state(&root));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = {
        let state = Arc::clone(&state);
        let cancel = Arc::clone(&cancel);
        thread::spawn(move || {
            let cancelled = move || cancel.load(Ordering::Acquire);
            let result = rpc::dispatch(
                &state,
                "gossamer.inspect",
                &json!({"url": format!("{}/slow", server.base)}),
                &cancelled,
            );
            let _ = tx.send(result);
        })
    };
    thread::sleep(Duration::from_millis(120));
    let start = Instant::now();
    cancel.store(true, Ordering::Release);
    let result = rx.recv_timeout(Duration::from_secs(2)).expect("cancelled reply");
    let elapsed = start.elapsed();
    worker.join().expect("worker");
    let error = result.expect_err("cancelled");
    assert_eq!(error["code"], rpc::CANCELLED);
    assert!(elapsed < Duration::from_millis(800), "cancel took {elapsed:?}");
}

#[test]
fn time_and_size_limits_are_enforced() {
    let slow = TestServer::start(|_| {
        thread::sleep(Duration::from_millis(900));
        Reply::html("<html><body>slow</body></html>")
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(root.path(), json!({"allow_private_addresses": true, "timeout_seconds": 0.15}));
    let error = call(&state, "gossamer.inspect", json!({"url": format!("{}/slow", slow.base)}))
        .expect_err("timed out");
    assert_eq!(error["code"], rpc::LIMIT_EXCEEDED, "{error}");

    let page = TestServer::start(|_| {
        Reply::html("<html><body>a page long enough to exceed a tiny limit</body></html>")
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(
        root.path(),
        json!({"allow_private_addresses": true, "timeout_seconds": 5.0, "max_output_chars": 80}),
    );
    let error = call(&state, "gossamer.inspect", json!({"url": format!("{}/page", page.base)}))
        .expect_err("output limit");
    assert_eq!(error["code"], rpc::LIMIT_EXCEEDED, "{error}");
}

#[test]
fn every_documented_method_is_dispatchable() {
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(root.path(), json!({}));
    for method in rpc::methods() {
        let error = call(&state, method.name, json!({"definitely_unknown": 1})).expect_err("bad params");
        assert_eq!(error["code"], rpc::INVALID_PARAMS, "{}: {error}", method.name);
    }
    let error = call(&state, "gossamer.not_a_method", json!({})).expect_err("unknown method");
    assert_eq!(error["code"], rpc::METHOD_NOT_FOUND);
}

#[test]
fn serve_mode_answers_over_stdio_and_honours_shutdown() {
    let root = tempfile::tempdir().expect("tempdir");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_gossamer-plugin"))
        .arg("serve")
        .env("GOSSAMER_PLUGIN_DATA", root.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn serve");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = std::io::BufReader::new(stdout);
    writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "gossamer.status", "params": {}}))
        .expect("write request");
    stdin.flush().expect("flush");
    let mut line = String::new();
    use std::io::BufRead;
    reader.read_line(&mut line).expect("read reply");
    let reply: Json = serde_json::from_str(&line).expect("json reply");
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["ok"], true);
    assert!(reply["result"]["sources"].as_array().is_some_and(|sources| !sources.is_empty()));
    writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 2, "method": "shutdown", "params": {}}))
        .expect("write shutdown");
    stdin.flush().expect("flush shutdown");
    line.clear();
    reader.read_line(&mut line).expect("read shutdown reply");
    let reply: Json = serde_json::from_str(&line).expect("shutdown json");
    assert_eq!(reply["id"], 2);
    let status = child.wait().expect("wait");
    assert!(status.success(), "serve exited with {status}");
}

#[test]
fn status_lists_areas_source_options_and_search_provider_key_status() {
    let _env_lock = KEY_ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _env = EnvRestore::clear(&[
        "GOOGLE_API_KEY",
        "GOOGLE_CX",
        "BING_API_KEY",
        "EXA_API_KEY",
        "GOSSAMER_GOOGLE_API_KEY",
        "GOSSAMER_GOOGLE_CX",
        "GOSSAMER_BING_API_KEY",
        "GOSSAMER_EXA_API_KEY",
    ]);
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(root.path(), json!({}));
    let status = call(&state, "gossamer.status", json!({})).expect("status");
    let areas = status["areas"].as_array().expect("areas");
    assert_eq!(areas.len(), 5, "{status}");
    for area in areas {
        assert!(area["id"].is_string() && area["name"].is_string(), "{area}");
        assert!(area["description"].is_string(), "{area}");
        assert!(area["default_provider"].is_string(), "{area}");
    }
    let openalex = status["sources"]
        .as_array()
        .expect("sources")
        .iter()
        .find(|source| source["id"] == "openalex")
        .expect("openalex");
    let options = openalex["options"].as_array().expect("options");
    let filter = options.iter().find(|option| option["name"] == "filter").expect("filter option");
    assert_eq!(filter["type"], "string", "{filter}");
    assert!(filter["description"].as_str().is_some_and(|text| !text.is_empty()), "{filter}");

    let providers = status["search_providers"].as_array().expect("search providers");
    let duck = providers.iter().find(|item| item["id"] == "duckduckgo").expect("duckduckgo");
    assert_eq!(duck["default"], true);
    assert_eq!(duck["has_key"], true);
    assert_eq!(duck["key_missing"], false);
    let google = providers.iter().find(|item| item["id"] == "google").expect("google");
    assert_eq!(google["default"], false);
    assert_eq!(google["has_key"], false);
    assert_eq!(google["key_missing"], true);
    let missing: Vec<&str> =
        google["missing_keys"].as_array().expect("missing keys").iter().filter_map(Json::as_str).collect();
    assert_eq!(missing, ["GOOGLE_API_KEY", "GOOGLE_CX"]);
    let browser = providers.iter().find(|item| item["id"] == "browser").expect("browser");
    assert_eq!(browser["requires_browser"], true);
    assert_eq!(browser["available"], false);
    assert_eq!(status["settings"]["max_download_bytes"], 32 * 1024 * 1024);

    // Supplying both Google credentials makes that provider available without
    // ever revealing the values.
    std::fs::write(
        root.path().join("keys.json"),
        json!({"GOOGLE_API_KEY": "secret-google-key", "GOOGLE_CX": "secret-cx"}).to_string(),
    )
    .expect("keys");
    let state = state_with(root.path(), json!({}));
    let status = call(&state, "gossamer.status", json!({})).expect("status with keys");
    let google = status["search_providers"]
        .as_array()
        .expect("search providers")
        .iter()
        .find(|item| item["id"] == "google")
        .expect("google");
    assert_eq!(google["has_key"], true, "{google}");
    assert_eq!(google["key_missing"], false);
    let text = serde_json::to_string(&status).expect("serialize");
    assert!(!text.contains("secret-google-key") && !text.contains("secret-cx"));
}

#[test]
fn route_classifies_questions_without_the_network() {
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(root.path(), json!({}));
    for (query, area, provider) in [
        ("quantum arxiv paper doi", "scholarly", "openalex"),
        ("BVerfG urteil", "legal", "courtlistener"),
        ("quantum patent prior art", "patent", "epo"),
        ("dax aktienkurs", "financial", "yahoo"),
        ("weather berlin", "geo", "open-meteo"),
    ] {
        let routed = call(&state, "gossamer.route", json!({"query": query})).expect("route");
        assert_eq!(routed["area"], area, "{query}: {routed}");
        assert_eq!(routed["provider"], provider, "{query}: {routed}");
    }
    let general = call(&state, "gossamer.route", json!({"query": "zzzz qqqq"})).expect("general route");
    assert!(general["area"].is_null(), "{general}");
    assert!(general["provider"].is_null(), "{general}");
    let empty = call(&state, "gossamer.route", json!({"query": "   "})).expect_err("blank query");
    assert_eq!(empty["code"], rpc::INVALID_PARAMS, "{empty}");
}

#[test]
fn research_providers_merge_dedupe_report_partial_failures_and_refuse_bad_options() {
    let server = TestServer::start(|path| match path {
        "/works" => Reply::json(
            r#"{"results":[{"id":"https://openalex.org/W1","title":"Shared Paper","display_name":"Shared Paper","publication_year":2024,"doi":"https://doi.org/10.1234/shared","cited_by_count":3,"authorships":[{"author":{"display_name":"Jane Doe"}}]}]}"#,
        ),
        "/crossref/works" => Reply::json(
            r#"{"message":{"items":[{"DOI":"10.1234/shared","title":["Shared Paper"],"published":{"date-parts":[[2024,1,1]]},"author":[{"family":"Doe","given":"Jane"}]}]}}"#,
        ),
        _ => {
            Reply { status: 404, reason: "Not Found", content_type: "application/json", body: b"{}".to_vec() }
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let mut state = local_state(&root);
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", server.base.clone())
        .with_base_url("crossref", format!("{}/crossref", server.base))
        .with_base_url("zenodo", format!("{}/zenodo", server.base))
        .with_base_url("arxiv", format!("{}/arxiv", server.base))
        .without_pacing()
        .with_retry_scale(0.0);

    let merged =
        call(&state, "gossamer.research", json!({"query": "quantum", "providers": ["openalex", "crossref"]}))
            .expect("merged research");
    assert_eq!(merged["providers"], json!(["openalex", "crossref"]), "{merged}");
    assert_eq!(merged["errors"], json!([]), "{merged}");
    let results = merged["results"].as_array().expect("results");
    assert_eq!(results.len(), 1, "same DOI must merge and dedupe: {merged}");
    assert_eq!(results[0]["key"], "doi:10.1234/shared", "{merged}");
    let sources: Vec<&str> =
        results[0]["sources"].as_array().expect("sources").iter().filter_map(Json::as_str).collect();
    assert!(sources.contains(&"openalex") && sources.contains(&"crossref"), "{merged}");

    let partial =
        call(&state, "gossamer.research", json!({"query": "quantum", "providers": ["openalex", "zenodo"]}))
            .expect("one failing provider still succeeds");
    assert_eq!(partial["providers"], json!(["openalex", "zenodo"]), "{partial}");
    assert_eq!(partial["results"].as_array().map(Vec::len), Some(1), "{partial}");
    let errors = partial["errors"].as_array().expect("errors");
    assert_eq!(errors.len(), 1, "{partial}");
    assert_eq!(errors[0]["provider"], "zenodo", "{partial}");
    assert!(errors[0]["message"].as_str().is_some(), "{partial}");

    let all_failed =
        call(&state, "gossamer.research", json!({"query": "quantum", "providers": ["zenodo", "arxiv"]}))
            .expect_err("all failing providers fail the call");
    assert_eq!(all_failed["code"], rpc::CALL_FAILED, "{all_failed}");
    assert_eq!(all_failed["data"]["providers"], json!(["zenodo", "arxiv"]), "{all_failed}");
    assert_eq!(all_failed["data"]["results"], json!([]), "{all_failed}");
    assert_eq!(all_failed["data"]["errors"].as_array().map(Vec::len), Some(2), "{all_failed}");
    assert!(all_failed["message"].as_str().unwrap_or("").contains("all requested providers failed"));

    let bad_option = call(
        &state,
        "gossamer.research",
        json!({"query": "quantum", "providers": ["openalex", "crossref"], "options": {"not_an_option": 1}}),
    )
    .expect_err("unknown option is refused");
    assert_eq!(bad_option["code"], rpc::INVALID_PARAMS, "{bad_option}");
    let message = bad_option["message"].as_str().expect("message");
    assert!(message.contains("not_an_option") && message.contains("openalex"), "{message}");

    for params in [
        json!({"query": "q", "provider": "openalex", "providers": ["crossref"]}),
        json!({"query": "q", "providers": ["openalex", "courtlistener"]}),
        json!({"query": "q", "providers": ["openalex", "openalex"]}),
        json!({"query": "q", "providers": ["openalex", "crossref", "arxiv", "zenodo", "huggingface"]}),
        json!({"query": "q", "providers": ["not-a-probe"]}),
    ] {
        let error = call(&state, "gossamer.research", params.clone()).expect_err("bad providers");
        assert_eq!(error["code"], rpc::INVALID_PARAMS, "{params}: {error}");
    }
}

#[test]
fn inspect_stores_full_markdown_with_shortened_answers_and_structured_fields() {
    let long = format!(
        "<html><head><title>Long Page</title><meta name=\"description\" content=\"local\"></head><body><p>START {} END</p><a href=\"/next\">Next page</a></body></html>",
        "filler text ".repeat(120)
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
            Reply::html(&long)
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = local_state(&root);
    let url = format!("{}/long", server.base);

    let first = call(&state, "gossamer.inspect", json!({"url": url, "offset": 30, "store": true}))
        .expect("inspect with store");
    let folder = std::path::PathBuf::from(first["staging_folder"].as_str().expect("staging folder"));
    assert!(folder.starts_with(root.path().join("extracts")), "{first}");
    assert!(folder.is_dir());
    let markdown_path =
        std::path::PathBuf::from(first["stored"]["markdown"].as_str().expect("stored markdown"));
    assert!(markdown_path.starts_with(&folder), "{first}");
    assert!(markdown_path.is_file());
    let stored_text = std::fs::read_to_string(&markdown_path).expect("stored markdown text");
    assert!(stored_text.contains("START"), "stored markdown must be the full page: {stored_text:.120}");
    assert!(stored_text.len() > first["markdown"].as_str().unwrap_or("").len(), "{first}");

    let second = call(&state, "gossamer.inspect", json!({"url": url, "offset": 30, "store": true}))
        .expect("second inspect with store");
    assert_ne!(first["staging_folder"], second["staging_folder"]);

    let full = call(&state, "gossamer.inspect", json!({"url": url})).expect("full inspect");
    let limited =
        call(&state, "gossamer.inspect", json!({"url": url, "max_tokens": 5})).expect("limited inspect");
    assert!(limited["markdown_tokens"].as_i64().unwrap_or(999) <= 5, "{limited}");
    assert!(
        limited["markdown"].as_str().unwrap_or("").len() < full["markdown"].as_str().unwrap_or("").len(),
        "{limited} / {full}"
    );

    let structured = call(&state, "gossamer.inspect", json!({"url": url, "structured": true}))
        .expect("structured inspect");
    assert_eq!(structured["url"], url, "{structured}");
    assert_eq!(structured["final_url"], url, "{structured}");
    assert_eq!(structured["http_status"], 200, "{structured}");
    assert!(structured["content_type"].as_str().unwrap_or("").contains("text/html"), "{structured}");
    assert!(
        structured["follow_up_links"].as_array().is_some_and(|links| links
            .iter()
            .any(|link| { link["url"].as_str().is_some_and(|link_url| link_url.ends_with("/next")) })),
        "{structured}"
    );
    assert_eq!(structured["metadata"]["title"], "Long Page", "{structured}");

    let structured_store =
        call(&state, "gossamer.inspect", json!({"url": url, "structured": true, "store": true}))
            .expect("structured inspect with store");
    let folder = std::path::PathBuf::from(
        structured_store["staging_folder"].as_str().expect("structured staging folder"),
    );
    let markdown_path = std::path::PathBuf::from(
        structured_store["stored"]["markdown"].as_str().expect("structured stored markdown"),
    );
    assert!(folder.is_dir() && markdown_path.starts_with(&folder) && markdown_path.is_file());
    assert!(std::fs::read_to_string(&markdown_path).expect("stored text").contains("START"));
    assert_eq!(structured_store["follow_up_links"].as_array().map(Vec::len), Some(1));
}

#[test]
fn inspect_max_tokens_raises_the_character_limit_when_needed() {
    let words = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu ".repeat(700);
    let page = format!(
        "<html><head><title>Token Page</title></head><body><p>{words}</p><p>PAGEEND</p></body></html>"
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
            Reply::html(&page)
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(
        root.path(),
        json!({
            "allow_private_addresses": true,
            "timeout_seconds": 20.0,
            "max_output_chars": 1_000_000,
            "max_download_bytes": 1_000_000
        }),
    );
    let url = format!("{}/token-page", server.base);

    let default = call(&state, "gossamer.inspect", json!({"url": url})).expect("default inspect");
    let default_chars = default["markdown"].as_str().unwrap_or("").chars().count();
    assert!(default_chars < 8_000, "default inspect should stay paged: {default_chars}");
    assert_eq!(default["has_more"], true, "{default}");
    assert_eq!(default["truncated"], true, "{default}");

    let high = call(&state, "gossamer.inspect", json!({"url": url, "max_tokens": 32_000}))
        .expect("high max_tokens inspect");
    let high_markdown = high["markdown"].as_str().unwrap_or("");
    assert!(
        high_markdown.chars().count() > 8_000,
        "max_tokens was cut by the default char limit: {}",
        high_markdown.chars().count()
    );
    assert!(high_markdown.trim_end().ends_with("PAGEEND"), "high max_tokens did not return the whole page");
    assert!(high["markdown_tokens"].as_i64().unwrap_or(i64::MAX) <= 32_000, "{high}");
    assert_eq!(high["truncated"], false, "{high}");

    let small = call(&state, "gossamer.inspect", json!({"url": url, "max_tokens": 5}))
        .expect("small max_tokens inspect");
    assert!(small["markdown_tokens"].as_i64().unwrap_or(999) <= 5, "{small}");
    assert_eq!(small["truncated"], true, "{small}");
}

#[test]
fn extract_reports_bytes_format_resolved_url_fields_and_fresh_store_folders() {
    let body = "remote text document";
    let server = TestServer::start(move |path| {
        if path == "/note.txt" {
            Reply { status: 200, reason: "OK", content_type: "text/plain", body: body.as_bytes().to_vec() }
        } else {
            Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() }
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = local_state(&root);
    let document = root.path().join("note.txt");
    let local_body = "hello from a local file";
    std::fs::write(&document, local_body).expect("document");
    let path = document.to_string_lossy().into_owned();

    let local = call(&state, "gossamer.extract", json!({"file": path})).expect("local extract");
    assert_eq!(local["bytes"], local_body.len(), "{local}");
    assert_eq!(local["format"], "text", "{local}");
    assert_eq!(local["resolved"], path, "{local}");
    assert!(local["final_url"].is_null(), "{local}");
    assert!(local["content_type"].is_null(), "{local}");

    let stored_a = call(&state, "gossamer.extract", json!({"file": path, "store": true})).expect("store a");
    let stored_b = call(&state, "gossamer.extract", json!({"file": path, "store": true})).expect("store b");
    let folder_a = std::path::PathBuf::from(stored_a["staging_folder"].as_str().expect("staging folder"));
    let folder_b = std::path::PathBuf::from(stored_b["staging_folder"].as_str().expect("staging folder"));
    assert_ne!(folder_a, folder_b);
    for report in [&stored_a, &stored_b] {
        let folder = std::path::PathBuf::from(report["staging_folder"].as_str().expect("staging"));
        assert!(folder.starts_with(root.path().join("extracts")), "{report}");
        assert_eq!(std::path::PathBuf::from(report["stored"]["directory"].as_str().expect("dir")), folder);
        for key in ["original", "markdown"] {
            let stored_path = std::path::PathBuf::from(report["stored"][key].as_str().expect("stored path"));
            assert!(stored_path.starts_with(&folder) && stored_path.is_file(), "{report}");
        }
        let resources =
            std::path::PathBuf::from(report["stored"]["resources"]["dir"].as_str().expect("resources"));
        assert!(resources.starts_with(&folder), "{report}");
        assert!(std::fs::read_to_string(report["stored"]["markdown"].as_str().expect("md"))
            .expect("stored markdown")
            .contains(local_body));
    }

    let url = format!("{}/note.txt", server.base);
    let remote = call(&state, "gossamer.extract", json!({"url": url})).expect("remote extract");
    assert!(remote["content"].as_str().unwrap_or("").contains(body), "{remote}");
    assert!(
        remote["bytes"].is_null(),
        "a plain URL without a stored original or structured size has no byte count: {remote}"
    );
    assert_eq!(remote["format"], "text", "{remote}");
    assert_eq!(remote["resolved"], server.base.clone() + "/note.txt", "{remote}");
    assert_eq!(remote["final_url"], server.base.clone() + "/note.txt", "{remote}");
    assert_eq!(remote["content_type"], "text/plain", "{remote}");

    let remote_stored =
        call(&state, "gossamer.extract", json!({"url": url, "store": true})).expect("remote store");
    let folder = std::path::PathBuf::from(remote_stored["staging_folder"].as_str().expect("staging"));
    assert!(folder.starts_with(root.path().join("extracts")), "{remote_stored}");
    let original = std::path::PathBuf::from(remote_stored["stored"]["original"].as_str().expect("original"));
    assert!(original.starts_with(&folder));
    assert_eq!(std::fs::read(&original).expect("original bytes"), body.as_bytes());
    assert_eq!(remote_stored["bytes"], body.len(), "{remote_stored}");
}

#[test]
fn extract_fetches_a_plain_url_once_and_reports_null_facts_when_cached() {
    let body = "single fetch document";
    let server = TestServer::start(move |path| {
        if path == "/note.txt" {
            Reply { status: 200, reason: "OK", content_type: "text/plain", body: body.as_bytes().to_vec() }
        } else {
            Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() }
        }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = local_state(&root);
    let url = format!("{}/note.txt", server.base);
    let document_gets = |server: &TestServer| {
        server.requests().iter().filter(|request| request.starts_with("GET /note.txt")).count()
    };

    let first = call(&state, "gossamer.extract", json!({"url": url})).expect("plain extract");
    assert!(first["content"].as_str().unwrap_or("").contains(body), "{first}");
    assert_eq!(document_gets(&server), 1, "plain extract requests: {:?}", server.requests());

    let cached = call(&state, "gossamer.extract", json!({"url": url})).expect("cached extract");
    assert!(cached["content"].as_str().unwrap_or("").contains(body), "{cached}");
    assert_eq!(document_gets(&server), 1, "cached extract fetched again: {:?}", server.requests());
    assert!(cached["bytes"].is_null(), "{cached}");
    assert!(cached["final_url"].is_null(), "{cached}");
    assert!(cached["content_type"].is_null(), "{cached}");
    assert_eq!(cached["resolved"], url, "{cached}");
}

fn long_text(marker: &str) -> String {
    let mut text = "The quick brown fox jumps over the lazy dog every day.\n\n".repeat(2000);
    text.push_str(marker);
    assert!(text.chars().count() > 100_000);
    text
}

fn long_unicode_text(marker: &str) -> String {
    let mut text = "café résumé — 研究文档。\n\n".repeat(6000);
    text.push_str(marker);
    assert!(text.chars().count() > 100_000);
    text
}

fn pdf_escape(line: &str) -> String {
    line.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)")
}

fn build_long_pdf(pages: &[String]) -> Vec<u8> {
    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut kids = Vec::new();
    for (index, page) in pages.iter().enumerate() {
        let page_id = 4 + index * 2;
        let content_id = page_id + 1;
        kids.push(format!("{page_id} 0 R"));
        let mut stream = String::from("BT /F1 9 Tf 10 19980 Td 9 TL\n");
        for line in page.lines() {
            stream.push_str(&format!("({}) Tj T*\n", pdf_escape(line)));
        }
        stream.push_str("ET");
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 20000] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
        ));
        objects.push(format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()));
    }
    objects[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len());
    let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n", objects.len() + 1)
            .as_bytes(),
    );
    out
}

#[test]
fn extract_long_text_by_file_url_and_store_keeps_every_character() {
    let file_text = long_text("ENDMARK");
    let unicode_text = long_unicode_text("终标记");
    let stored_text = long_text("STOREDEND");
    let unicode_body = unicode_text.clone().into_bytes();
    let stored_body = stored_text.clone().into_bytes();
    let server = TestServer::start(move |path| match path {
        "/robots.txt" => Reply {
            status: 200,
            reason: "OK",
            content_type: "text/plain",
            body: b"User-agent: *\nDisallow:\n".to_vec(),
        },
        "/unicode" => Reply {
            status: 200,
            reason: "OK",
            content_type: "text/plain; charset=utf-8",
            body: unicode_body.clone(),
        },
        "/stored" => Reply {
            status: 200,
            reason: "OK",
            content_type: "text/plain; charset=utf-8",
            body: stored_body.clone(),
        },
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = local_state(&root);
    let document = root.path().join("long.md");
    std::fs::write(&document, &file_text).expect("long document");
    let path = document.to_string_lossy().into_owned();

    let by_file = call(&state, "gossamer.extract", json!({"file": path})).expect("long file extract");
    let content = by_file["content"].as_str().expect("file content");
    assert_eq!(content, file_text, "local Markdown must arrive whole");
    assert_eq!(by_file["truncated"], false, "{by_file}");
    assert_eq!(by_file["total_chars"], file_text.chars().count() as u64, "{by_file}");
    assert_eq!(by_file["bytes"], std::fs::metadata(&document).expect("metadata").len(), "{by_file}");

    let by_url = call(&state, "gossamer.extract", json!({"url": format!("{}/unicode", server.base)}))
        .expect("long URL extract");
    let content = by_url["content"].as_str().expect("URL content");
    let tail: String = content.chars().rev().take(80).collect::<String>().chars().rev().collect();
    assert!(content.ends_with("终标记"), "non-ASCII URL text was cut: {tail}");
    assert!(content.chars().count() > 100_000, "{by_url}");
    assert_eq!(by_url["truncated"], false, "{by_url}");
    assert_eq!(by_url["total_chars"], content.chars().count() as u64, "{by_url}");

    let stored =
        call(&state, "gossamer.extract", json!({"url": format!("{}/stored", server.base), "store": true}))
            .expect("long stored extract");
    assert_eq!(stored["truncated"], false, "{stored}");
    assert!(stored["content"].as_str().unwrap_or("").ends_with("STOREDEND"), "{stored}");
    let markdown_path =
        std::path::PathBuf::from(stored["stored"]["markdown"].as_str().expect("stored markdown"));
    let stored_markdown = std::fs::read_to_string(&markdown_path).expect("stored markdown text");
    assert!(stored_markdown.ends_with("STOREDEND"), "stored Markdown was shortened");
    assert_eq!(stored_markdown.chars().count(), stored_text.chars().count());
    assert_eq!(stored["total_chars"], stored_text.chars().count() as u64, "{stored}");

    let marker_only = root.path().join("marker.md");
    let marker_text = "This document itself ends with the marker:\n\n... [truncated]";
    std::fs::write(&marker_only, marker_text).expect("marker document");
    let marker = call(&state, "gossamer.extract", json!({"file": marker_only.to_string_lossy()}))
        .expect("marker-only extract");
    assert_eq!(
        marker["truncated"], false,
        "marker text without hitting the limit is not truncation: {marker}"
    );
    assert_eq!(marker["content"], marker_text, "{marker}");
    assert_eq!(marker["total_chars"], marker_text.chars().count() as u64, "{marker}");
}

#[test]
fn extract_long_text_over_the_limit_reports_truncated_without_error() {
    let text = long_text("ENDMARK");
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(
        root.path(),
        json!({
            "allow_private_addresses": true,
            "timeout_seconds": 10.0,
            "max_output_chars": 50_000,
            "max_download_bytes": 1_000_000
        }),
    );
    let document = root.path().join("over-limit.md");
    std::fs::write(&document, &text).expect("document");
    let path = document.to_string_lossy().into_owned();

    let truncated = call(&state, "gossamer.extract", json!({"file": path})).expect("over-limit extract");
    assert_eq!(truncated["truncated"], true, "{truncated}");
    let content = truncated["content"].as_str().expect("truncated content");
    assert!(content.ends_with("\n\n... [truncated]"), "{content:.120}");
    assert!(content.chars().count() < text.chars().count());
    assert!(
        serde_json::to_string(&truncated).expect("json").chars().count() <= 50_000,
        "answer did not fit max_output_chars"
    );
    assert!(
        truncated.get("total_chars").is_none(),
        "untruncated length is unknown without store: {truncated}"
    );

    let stored = call(&state, "gossamer.extract", json!({"file": path, "store": true}))
        .expect("over-limit stored extract");
    assert_eq!(stored["truncated"], true, "{stored}");
    assert_eq!(stored["total_chars"], text.chars().count() as u64, "{stored}");
    let markdown_path =
        std::path::PathBuf::from(stored["stored"]["markdown"].as_str().expect("stored markdown"));
    let stored_markdown = std::fs::read_to_string(&markdown_path).expect("stored markdown text");
    assert_eq!(stored_markdown, text, "stored Markdown must stay complete when the answer is shortened");
    assert!(
        serde_json::to_string(&stored).expect("json").chars().count() <= 50_000,
        "stored answer did not fit max_output_chars"
    );
}

#[test]
fn extract_pages_from_a_long_pdf_keeps_the_end_and_structured_shrink_is_truncated() {
    let line = "Long PDF paragraph with enough words to fill a page.";
    let page_lines = || (0..520).map(|_| line).collect::<Vec<_>>().join("\n");
    let page_one = format!("PDFSTART\n{}", page_lines());
    let middle = page_lines();
    let page_last = format!("{}\nPDFENDMARK", page_lines());
    let pdf_text_chars = page_one.chars().count() + middle.chars().count() * 2 + page_last.chars().count();
    assert!(pdf_text_chars > 100_000, "PDF fixture is only {pdf_text_chars} chars");
    let pdf = build_long_pdf(&[page_one, middle.clone(), middle.clone(), page_last]);
    let root = tempfile::tempdir().expect("tempdir");
    let state = state_with(
        root.path(),
        json!({
            "allow_private_addresses": true,
            "timeout_seconds": 30.0,
            "max_output_chars": 1_000_000,
            "max_download_bytes": 1_000_000
        }),
    );
    let document = root.path().join("long.pdf");
    std::fs::write(&document, &pdf).expect("pdf");
    let path = document.to_string_lossy().into_owned();

    let pages = call(&state, "gossamer.extract", json!({"file": path, "pages": "1-4"}))
        .expect("long PDF pages extract");
    let content = pages["content"].as_str().expect("pages content");
    assert!(content.chars().count() > 100_000, "PDF page text was cut: {} chars", content.chars().count());
    assert!(content.contains("PDFSTART"), "{content:.200}");
    assert!(content.trim_end().ends_with("PDFENDMARK"), "{}", &content[content.len().saturating_sub(80)..]);
    assert_eq!(pages["truncated"], false, "{pages}");
    assert_eq!(pages["total_chars"], content.chars().count() as u64, "{pages}");

    let structured_root = tempfile::tempdir().expect("structured tempdir");
    let structured_state = state_with(
        structured_root.path(),
        json!({
            "allow_private_addresses": true,
            "timeout_seconds": 30.0,
            "max_output_chars": 50_000,
            "max_download_bytes": 1_000_000
        }),
    );
    let structured = call(&structured_state, "gossamer.extract", json!({"file": path, "structured": true}))
        .expect("long PDF structured extract");
    assert_eq!(structured["truncated"], true, "{structured}");
    assert!(structured.get("error").is_none(), "{structured}");
    assert!(
        serde_json::to_string(&structured).expect("json").chars().count() <= 50_000,
        "structured answer did not fit max_output_chars"
    );
}

#[test]
fn download_reports_attempts_and_resumed_and_keeps_a_broken_resume_folder() {
    let fail_switch = Arc::new(AtomicBool::new(false));
    let switch = Arc::clone(&fail_switch);
    let server = TestServer::start(move |path| match path {
        "/file.pdf" if switch.load(Ordering::SeqCst) => Reply {
            status: 416,
            reason: "Range Not Satisfiable",
            content_type: "text/plain",
            body: b"range rejected".to_vec(),
        },
        "/file.pdf" => Reply::pdf(),
        _ => Reply { status: 404, reason: "Not Found", content_type: "text/plain", body: Vec::new() },
    });
    let root = tempfile::tempdir().expect("tempdir");
    let state = local_state(&root);
    let source = format!("{}/file.pdf", server.base);

    let ok = call(&state, "gossamer.download", json!({"source": source})).expect("download");
    assert_eq!(ok["resumed"], false, "{ok}");
    assert_eq!(ok["attempts"][0]["url"], source, "{ok}");
    assert!(ok["attempts"][0]["error"].is_null(), "{ok}");
    assert_eq!(ok["attempts"].as_array().map(Vec::len), Some(1), "{ok}");

    let not_found =
        call(&state, "gossamer.download", json!({"source": format!("{}/missing.pdf", server.base)}))
            .expect_err("missing download fails");
    assert_eq!(not_found["code"], rpc::CALL_FAILED, "{not_found}");
    assert_eq!(not_found["data"]["resumed"], false, "{not_found}");
    let attempts = not_found["data"]["attempts"].as_array().expect("attempts");
    assert_eq!(attempts.len(), 1, "{not_found}");
    assert!(attempts[0]["url"].is_string(), "{not_found}");
    assert!(attempts[0]["error"].is_string(), "{not_found}");
    assert!(not_found["data"]["staging_folder"].is_string(), "{not_found}");

    // A resumable download with an existing partial file: the first attempt is
    // broken, but the staging folder and partial bytes stay for the next resume.
    let downloads = root.path().join("downloads");
    let folder = downloads.join(format!("{:016x}", gossamer_plugin::util::fnv1a64(source.trim())));
    std::fs::create_dir_all(&folder).expect("resume folder");
    let target = folder.join("file.pdf");
    let partial = b"%PDF-1.4\npartial";
    std::fs::write(&target, partial).expect("partial file");
    fail_switch.store(true, Ordering::SeqCst);
    let broken = call(&state, "gossamer.download", json!({"source": source, "resume": true}))
        .expect_err("broken resume");
    assert_eq!(broken["code"], rpc::CALL_FAILED, "{broken}");
    assert_eq!(broken["data"]["resumed"], false, "{broken}");
    assert_eq!(
        std::path::PathBuf::from(broken["data"]["staging_folder"].as_str().expect("folder")),
        folder,
        "{broken}"
    );
    assert_eq!(std::path::PathBuf::from(broken["data"]["file"].as_str().expect("file")), target, "{broken}");
    assert_eq!(std::fs::read(&target).expect("partial kept"), partial);
    assert!(broken["data"]["attempts"].as_array().is_some_and(|rows| !rows.is_empty()));

    fail_switch.store(false, Ordering::SeqCst);
    let resumed = call(&state, "gossamer.download", json!({"source": source, "resume": true}))
        .expect("resume after repair");
    assert_eq!(resumed["staging_folder"].as_str().map(std::path::PathBuf::from), Some(folder));
    assert_eq!(resumed["resumed"], false, "the server restarted the whole file: {resumed}");
    assert!(resumed["resume_restarted"] == true || resumed["resumed"] == false, "{resumed}");
    assert_eq!(std::fs::read(&target).expect("completed file"), b"%PDF-1.4\nlocal test file\n");
    assert!(resumed["attempts"].as_array().is_some_and(|rows| !rows.is_empty()));
}

#[test]
fn startup_cleanup_covers_stale_extract_staging_folders_too() {
    let root = tempfile::tempdir().expect("tempdir");
    let extracts = root.path().join("extracts");
    let old_folder = extracts.join("old");
    let new_folder = extracts.join("new");
    std::fs::create_dir_all(&old_folder).expect("old folder");
    std::fs::create_dir_all(&new_folder).expect("new folder");
    let stale = old_folder.join("stale.md");
    let fresh = new_folder.join("fresh.md");
    std::fs::write(&stale, b"old").expect("stale");
    std::fs::write(&fresh, b"new").expect("fresh");
    set_file_age(&stale, Duration::from_secs(3 * 24 * 60 * 60));
    let _state = PluginState::at(root.path().to_path_buf()).expect("startup cleanup");
    assert!(!stale.exists(), "stale extract staging file was not deleted");
    assert_eq!(std::fs::read(&fresh).expect("fresh kept"), b"new");
}

fn schema_type_matches(value: &Json, wanted: &str) -> bool {
    match wanted {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        _ => false,
    }
}

fn validate_schema(value: &Json, schema: &Json, path: &str) -> Result<(), String> {
    if let Some(options) = schema.get("anyOf").and_then(Json::as_array) {
        let mut errors = Vec::new();
        for option in options {
            match validate_schema(value, option, path) {
                Ok(()) => return Ok(()),
                Err(error) => errors.push(error),
            }
        }
        return Err(format!("{path}: no anyOf branch matched: {}", errors.join(" | ")));
    }
    if let Some(wanted) = schema.get("type") {
        let allowed: Vec<&str> = match wanted {
            Json::String(text) => vec![text.as_str()],
            Json::Array(items) => items.iter().filter_map(Json::as_str).collect(),
            _ => return Err(format!("{path}: invalid schema type {wanted}")),
        };
        if !allowed.iter().any(|candidate| schema_type_matches(value, candidate)) {
            return Err(format!("{path}: expected type {allowed:?}, got {value}"));
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Json::as_array) {
        if !allowed.contains(value) {
            return Err(format!("{path}: {value} is not in enum {allowed:?}"));
        }
    }
    if let Some(object) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(Json::as_array) {
            for name in required.iter().filter_map(Json::as_str) {
                if !object.contains_key(name) {
                    return Err(format!("{path}: missing required field '{name}'"));
                }
            }
        }
        if let Some(properties) = schema.get("properties").and_then(Json::as_object) {
            for (name, property_schema) in properties {
                if let Some(child) = object.get(name) {
                    validate_schema(child, property_schema, &format!("{path}.{name}"))?;
                }
            }
        }
    }
    if let Some(items) = value.as_array() {
        if let Some(item_schema) = schema.get("items") {
            for (index, item) in items.iter().enumerate() {
                validate_schema(item, item_schema, &format!("{path}[{index}]"))?;
            }
        }
    }
    Ok(())
}

#[test]
fn real_local_server_answers_match_every_method_result_schema() {
    let server = TestServer::start(|path| {
        match path {
        "/robots.txt" => Reply {
            status: 200,
            reason: "OK",
            content_type: "text/plain",
            body: b"User-agent: *\nDisallow:\n".to_vec(),
        },
        "/works" => Reply::json(
            r#"{"results":[{"id":"https://openalex.org/W1","title":"Local Paper","display_name":"Local Paper","publication_year":2024,"publication_date":"2024-01-01","doi":"https://doi.org/10.1234/local","cited_by_count":2,"authorships":[{"author":{"display_name":"Jane Doe"}}],"open_access":{"is_oa":true,"oa_status":"gold"},"best_oa_location":{"is_oa":true,"pdf_url":"http://example.test/paper.pdf","landing_page_url":"http://example.test/paper","license":"cc-by","version":"publishedVersion","source":{"display_name":"Local Journal"}}}]}"#,
        ),
        "/crossref/works" => Reply::json(
            r#"{"message":{"items":[{"DOI":"10.1234/local","title":["Local Paper"],"published":{"date-parts":[[2024,1,1]]},"author":[{"family":"Doe","given":"Jane"}]}]}}"#,
        ),
        "/sitemap.xml" => Reply {
            status: 404,
            reason: "Not Found",
            content_type: "text/plain",
            body: Vec::new(),
        },
        "/file.pdf" => Reply::pdf(),
        "/note.txt" => Reply {
            status: 200,
            reason: "OK",
            content_type: "text/plain",
            body: b"remote text document".to_vec(),
        },
        "/search" => Reply::json(
            r#"{"results":[{"title":"Local Hit","url":"http://example.test/page","highlights":"A local snippet"}]}"#,
        ),
        "/next" => Reply::html("<html><body>Next page</body></html>"),
        _ => Reply::html(
            "<html><head><title>Local Page</title><meta name=\"description\" content=\"schema test\"></head><body><p>Hello local page with enough text.</p><a href=\"/next\">Next page</a></body></html>",
        ),
    }
    });
    let root = tempfile::tempdir().expect("tempdir");
    let mut state = local_state(&root);
    state.search_endpoint_for_tests = Some(format!("{}/search", server.base));
    state.sources = state
        .sources
        .clone()
        .with_base_url("openalex", server.base.clone())
        .with_base_url("crossref", format!("{}/crossref", server.base))
        .without_pacing()
        .with_retry_scale(0.0);

    let contract = gossamer_plugin::contract::generate();
    let methods = contract["methods"].as_array().expect("methods");
    let page_url = format!("{}/page", server.base);
    let answers: Vec<(&str, Result<Json, Json>)> = vec![
        ("gossamer.status", call(&state, "gossamer.status", json!({}))),
        ("gossamer.route", call(&state, "gossamer.route", json!({"query": "quantum arxiv paper"}))),
        ("gossamer.search", call(&state, "gossamer.search", json!({"query": "rust", "provider": "exa"}))),
        (
            "gossamer.research",
            call(&state, "gossamer.research", json!({"query": "quantum", "provider": "openalex"})),
        ),
        ("gossamer.inspect", call(&state, "gossamer.inspect", json!({"url": page_url}))),
        ("gossamer.inspect", call(&state, "gossamer.inspect", json!({"url": page_url, "structured": true}))),
        (
            "gossamer.extract",
            call(&state, "gossamer.extract", json!({"url": format!("{}/note.txt", server.base)})),
        ),
        ("gossamer.check", call(&state, "gossamer.check", json!({"urls": [page_url.clone()]}))),
        (
            "gossamer.download",
            call(&state, "gossamer.download", json!({"source": format!("{}/file.pdf", server.base)})),
        ),
        ("gossamer.discover", call(&state, "gossamer.discover", json!({"url": page_url.clone()}))),
        (
            "gossamer.crawl",
            call(&state, "gossamer.crawl", json!({"root_url": page_url, "max_pages": 2, "max_depth": 1})),
        ),
        (
            "gossamer.cite",
            call(&state, "gossamer.cite", json!({"style": "bibtex", "results": ["10.1234/example"]})),
        ),
    ];
    for (name, answer) in &answers {
        let value =
            answer.as_ref().unwrap_or_else(|error| panic!("{name} failed during schema test: {error}"));
        let entry = methods.iter().find(|method| method["name"] == *name).expect("method in contract");
        validate_schema(value, &entry["result"], name).unwrap_or_else(|error| panic!("{error}"));
    }
    let locate_entry = methods
        .iter()
        .find(|method| method["name"] == "gossamer.locate_pdf")
        .expect("locate_pdf in contract");
    let raw_work = json!({
        "id": "https://openalex.org/W1",
        "open_access": {"is_oa": true, "oa_status": "gold"},
        "best_oa_location": {
            "is_oa": true,
            "pdf_url": "https://example.test/paper.pdf",
            "landing_page_url": "https://example.test/paper",
            "license": "cc-by",
            "version": "publishedVersion",
            "source": {"display_name": "Local Journal"}
        }
    })
    .to_string();
    let record = json!({
        "id": "https://openalex.org/W1",
        "title": "Local Paper",
        "url": "https://doi.org/10.1234/local",
        "published": "2024-01-01",
        "raw": raw_work
    });
    let found = gossamer::openaccess::locate_result(
        "10.1234/local",
        &[record],
        None,
        &[],
        &json!({}),
        None,
        false,
        false,
        "",
    );
    let not_found = gossamer::openaccess::locate_result(
        "10.1234/missing",
        &[],
        None,
        &[],
        &json!({}),
        None,
        false,
        false,
        "",
    );
    for (label, value) in [("open access", &found), ("not found", &not_found)] {
        validate_schema(value, &locate_entry["result"], &format!("gossamer.locate_pdf {label}"))
            .unwrap_or_else(|error| panic!("{error}"));
    }
    let invalid =
        call(&state, "gossamer.locate_pdf", json!({"doi": "not-a-doi"})).expect_err("invalid DOI must fail");
    assert_eq!(invalid["code"], rpc::CALL_FAILED, "{invalid}");
    validate_schema(&invalid["data"], &locate_entry["result"], "gossamer.locate_pdf invalid_doi")
        .unwrap_or_else(|error| panic!("{error}"));

    let mut covered: std::collections::BTreeSet<&str> = answers.iter().map(|(name, _)| *name).collect();
    covered.insert("gossamer.locate_pdf");
    for method in gossamer_plugin::rpc::methods() {
        assert!(covered.contains(method.name), "schema test did not exercise {}", method.name);
    }
}
