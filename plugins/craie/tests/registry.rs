// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Registry behaviour under load: a slow reindex does not block reads,
//! cancellation is prompt, and idle eviction never drops a project in use.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::{registry, Fixture};
use craie::rpc::{dispatch, CallHost, FlagHost, CANCELLED};
use serde_json::json;

struct Recorder {
    cancel: Arc<AtomicBool>,
    progress: Vec<f32>,
}

impl CallHost for Recorder {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    fn progress(&mut self, done: f32, _message: &str) {
        self.progress.push(done);
    }
}

/// Read one whole HTTP request (head and body) as text.
///
/// macOS hands out accepted sockets that inherit the listener's nonblocking
/// mode, so a plain `read` could return before the request arrived.
fn read_request(stream: &mut std::net::TcpStream) -> String {
    use std::io::Read;

    stream.set_nonblocking(false).expect("blocking stream");
    stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let text = String::from_utf8_lossy(&raw).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                return text;
            }
        }
        match stream.read(&mut buf) {
            Ok(n) if n > 0 => raw.extend_from_slice(&buf[..n]),
            _ => return text,
        }
    }
}

#[test]
fn slow_reindex_does_not_block_reads() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let registry = registry(Duration::from_secs(600));
    let never = AtomicBool::new(false);
    // Load the project before installing the hook.
    dispatch(registry, "craie.status", &json!({}), Some(&root), &mut FlagHost(&never)).unwrap();

    let delay = Duration::from_millis(1500);
    let in_hook = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&in_hook);
    coderadar::test_hooks::on_reindex_before_publish(&root, move || {
        flag.store(true, Ordering::SeqCst);
        thread::sleep(delay);
    });

    let writer_root = root.clone();
    let writer = thread::spawn(move || {
        let mut host = Recorder { cancel: Arc::new(AtomicBool::new(false)), progress: Vec::new() };
        let started = Instant::now();
        let result =
            dispatch(registry, "craie.reindex", &json!({"full": true}), Some(&writer_root), &mut host);
        (result, started.elapsed(), host.progress)
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    while !in_hook.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "reindex never reached its publish hook");
        thread::sleep(Duration::from_millis(5));
    }
    // Reads run against the published generation while the reindex sleeps.
    let started = Instant::now();
    for method in ["craie.search", "craie.dead_code", "craie.cycles", "craie.status"] {
        let params = if method == "craie.search" { json!({"query": "helper"}) } else { json!({}) };
        dispatch(registry, method, &params, Some(&root), &mut FlagHost(&never)).unwrap();
    }
    let reads = started.elapsed();
    assert!(reads < delay, "reads took {reads:?} while a {delay:?} reindex ran: they were blocked");

    let (result, took, progress) = writer.join().unwrap();
    result.expect("reindex succeeds");
    assert!(took >= delay, "reindex took {took:?}, the hook did not run");
    assert_eq!(progress.last().copied(), Some(1.0), "{progress:?}");
    coderadar::test_hooks::clear_root(&root);
}

#[test]
fn cancelled_reindex_returns_promptly() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let registry = registry(Duration::from_secs(600));
    let never = AtomicBool::new(false);
    dispatch(registry, "craie.status", &json!({}), Some(&root), &mut FlagHost(&never)).unwrap();

    let in_hook = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&in_hook);
    coderadar::test_hooks::on_reindex_before_publish(&root, move || {
        flag.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(1500));
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let (worker_cancel, worker_root) = (Arc::clone(&cancel), root.clone());
    let worker = thread::spawn(move || {
        let mut host = Recorder { cancel: worker_cancel, progress: Vec::new() };
        dispatch(registry, "craie.reindex", &json!({"full": true}), Some(&worker_root), &mut host)
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    while !in_hook.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "reindex never reached its publish hook");
        thread::sleep(Duration::from_millis(5));
    }
    let cancelled_at = Instant::now();
    cancel.store(true, Ordering::Release);
    let error = worker.join().unwrap().expect_err("cancelled reindex errors");
    assert!(cancelled_at.elapsed() < Duration::from_millis(1000), "cancel took {:?}", cancelled_at.elapsed());
    assert_eq!(error["code"], CANCELLED, "{error}");

    // The abandoned worker still holds the write lock until it finishes; a
    // later write waits for it rather than racing it.
    let started = Instant::now();
    dispatch(registry, "craie.reindex", &json!({}), Some(&root), &mut FlagHost(&never)).unwrap();
    assert!(started.elapsed() > Duration::from_millis(200), "second reindex did not wait for the first");
    coderadar::test_hooks::clear_root(&root);

    // A call cancelled before it starts never touches the project.
    let already = AtomicBool::new(true);
    let error = dispatch(
        registry,
        "craie.rename",
        &json!({"entity_id": "x", "new_name": "y"}),
        Some(&root),
        &mut FlagHost(&already),
    )
    .unwrap_err();
    assert_eq!(error["code"], CANCELLED);
}

#[test]
fn eviction_under_load_never_drops_a_project_in_use() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let registry = registry(Duration::ZERO);
    let stop = Arc::new(AtomicBool::new(false));
    let failures = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    // While set, the workers idle so the sweeper can evict mid-run.
    let pause = Arc::new(AtomicBool::new(false));
    let mut threads = Vec::new();

    for reader in 0..4 {
        let (stop, failures, calls, root) =
            (Arc::clone(&stop), Arc::clone(&failures), Arc::clone(&calls), root.clone());
        let pause = Arc::clone(&pause);
        threads.push(thread::spawn(move || {
            let never = AtomicBool::new(false);
            let methods = ["craie.search", "craie.status", "craie.dead_code", "craie.cycles"];
            let mut i = reader;
            while !stop.load(Ordering::Acquire) {
                if pause.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                let method = methods[i % methods.len()];
                i += 1;
                let params = if method == "craie.search" { json!({"query": "compute"}) } else { json!({}) };
                if let Err(error) = dispatch(registry, method, &params, Some(&root), &mut FlagHost(&never)) {
                    eprintln!("{method} failed under eviction: {error}");
                    failures.fetch_add(1, Ordering::SeqCst);
                }
                calls.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }
    {
        let (stop, failures, calls, root) =
            (Arc::clone(&stop), Arc::clone(&failures), Arc::clone(&calls), root.clone());
        let pause = Arc::clone(&pause);
        threads.push(thread::spawn(move || {
            let never = AtomicBool::new(false);
            while !stop.load(Ordering::Acquire) {
                if pause.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                if let Err(error) =
                    dispatch(registry, "craie.reindex", &json!({}), Some(&root), &mut FlagHost(&never))
                {
                    eprintln!("reindex failed under eviction: {error}");
                    failures.fetch_add(1, Ordering::SeqCst);
                }
                calls.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(5));
            }
        }));
    }
    {
        let stop = Arc::clone(&stop);
        threads.push(thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                registry.sweep();
                thread::sleep(Duration::from_millis(10));
            }
        }));
    }
    // Bursts of load with idle gaps: the sweeper evicts in the gaps and the
    // next burst reloads, while the sweep loop also races every burst.
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        thread::sleep(Duration::from_millis(150));
        pause.store(true, Ordering::Release);
        thread::sleep(Duration::from_millis(60));
        pause.store(false, Ordering::Release);
    }
    stop.store(true, Ordering::Release);
    for thread in threads {
        thread.join().unwrap();
    }
    let stats = registry.stats();
    let evicted_under_load = stats.evictions.load(Ordering::SeqCst);
    let loads_under_load = stats.loads.load(Ordering::SeqCst);
    // With the load gone, a sweep evicts the idle project.
    registry.sweep();
    assert_eq!(failures.load(Ordering::SeqCst), 0, "calls failed while the sweeper ran");
    assert_eq!(stats.violations.load(Ordering::SeqCst), 0, "a project was evicted while in use");
    assert!(calls.load(Ordering::SeqCst) > 10, "load generator made too few calls");
    assert!(evicted_under_load >= 2, "only {evicted_under_load} evictions while the load ran");
    assert!(loads_under_load >= 2, "the project was never reloaded after an eviction");
    assert!(registry.is_empty(), "registry kept {:?}", registry.list());

    // A fresh acquire reloads it.
    let loads = stats.loads.load(Ordering::SeqCst);
    let never = AtomicBool::new(false);
    dispatch(registry, "craie.status", &json!({}), Some(&root), &mut FlagHost(&never)).unwrap();
    assert_eq!(registry.stats().loads.load(Ordering::SeqCst), loads + 1);
    registry.shutdown_all(Duration::from_secs(10));
    assert!(registry.is_empty());
}

#[test]
fn cancelled_reindex_worker_is_tracked_and_joined_on_shutdown() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let registry = registry(Duration::from_secs(600));
    let never = AtomicBool::new(false);
    dispatch(registry, "craie.status", &json!({}), Some(&root), &mut FlagHost(&never)).unwrap();

    let in_hook = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&in_hook);
    coderadar::test_hooks::on_reindex_before_publish(&root, move || {
        flag.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(600));
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let (worker_cancel, worker_root) = (Arc::clone(&cancel), root.clone());
    let caller = thread::spawn(move || {
        let mut host = Recorder { cancel: worker_cancel, progress: Vec::new() };
        dispatch(registry, "craie.reindex", &json!({"full": true}), Some(&worker_root), &mut host)
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    while !in_hook.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "reindex never reached its publish hook");
        thread::sleep(Duration::from_millis(5));
    }
    cancel.store(true, Ordering::Release);
    let error = caller.join().unwrap().expect_err("cancelled reindex errors");
    assert_eq!(error["code"], CANCELLED, "{error}");
    assert_eq!(registry.worker_count(), 1, "cancelled reindex worker must remain tracked");

    // Shutdown joins the tracked worker and drops the project cleanly within one budget.
    let started = Instant::now();
    let busy = registry.shutdown_all(Duration::from_secs(5));
    let elapsed = started.elapsed();
    coderadar::test_hooks::clear_root(&root);
    assert!(busy.is_empty(), "expected no busy roots after shutdown, got {busy:?}");
    assert_eq!(registry.worker_count(), 0, "worker must be joined at shutdown");
    assert!(registry.is_empty(), "registry must be empty after shutdown");
    assert!(elapsed < Duration::from_secs(5), "shutdown exceeded budget: {elapsed:?}");
}

#[test]
fn code_database_lease_acquires_renews_and_releases_on_eviction() {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::Mutex;

    let fixture = Fixture::new();
    let root = fixture.root();
    let db_path = root.join("okfgraph.db");
    let token_path = root.join("okfgraph.db.serve.token");
    std::fs::write(&token_path, "secret-lease-token\n").unwrap();

    let events: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let authed_ok = Arc::new(AtomicBool::new(true));
    let stop = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    let (srv_events, srv_auth, srv_stop, srv_db) =
        (Arc::clone(&events), Arc::clone(&authed_ok), Arc::clone(&stop), db_path.clone());
    let server = thread::spawn(move || {
        while !srv_stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let raw = read_request(&mut stream);
                    let first = raw.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    if path != "/health"
                        && !raw.to_ascii_lowercase().contains("authorization: bearer secret-lease-token")
                    {
                        srv_auth.store(false, Ordering::SeqCst);
                    }
                    let body = match (method.as_str(), path.as_str()) {
                        ("GET", "/health") => json!({"ok": true, "data": {"db_path": srv_db}}),
                        ("POST", "/leases") => {
                            srv_events.lock().unwrap().push((method, path));
                            json!({"ok": true, "data": {"lease_id": "lease-1", "ttl": 0.15}})
                        }
                        ("POST", "/leases/lease-1/renew") => {
                            srv_events.lock().unwrap().push((method, path));
                            json!({"ok": true, "data": {"lease_id": "lease-1", "ttl": 0.15}})
                        }
                        ("DELETE", "/leases/lease-1") => {
                            srv_events.lock().unwrap().push((method, path));
                            json!({"ok": true, "data": {"lease_id": "lease-1", "released": true}})
                        }
                        _ => json!({"ok": false, "error": {"code": "BAD_VALUE", "message": path}}),
                    };
                    let body = body.to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    std::fs::write(root.join(".coderadar.toml"), "[okfgraph]\nenabled = true\ndb_path = \"okfgraph.db\"\n")
        .unwrap();
    std::fs::write(
        root.join("okfgraph.db.serve.json"),
        json!({"pid": std::process::id(), "url": url}).to_string(),
    )
    .unwrap();

    let reg = registry(Duration::ZERO);
    reg.set_lease_renew(Duration::from_millis(40));
    let handle = reg.acquire(&root).expect("acquire with okf serve stub");
    // Wait for at least one renewal while the handle stays active.
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let renewed = events.lock().unwrap().iter().any(|(m, p)| m == "POST" && p == "/leases/lease-1/renew");
        if renewed {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    drop(handle);
    assert_eq!(reg.sweep(), 1, "project should evict when idle");

    stop.store(true, Ordering::Release);
    server.join().unwrap();

    assert!(authed_ok.load(Ordering::SeqCst), "lease requests must carry the bearer token");
    let recorded = events.lock().unwrap().clone();
    assert_eq!(recorded.first(), Some(&("POST".to_string(), "/leases".to_string())), "{recorded:?}");
    assert!(
        recorded.iter().any(|(m, p)| m == "POST" && p == "/leases/lease-1/renew"),
        "expected at least one renew: {recorded:?}"
    );
    assert_eq!(
        recorded.last(),
        Some(&("DELETE".to_string(), "/leases/lease-1".to_string())),
        "expected explicit DELETE on eviction: {recorded:?}"
    );

    // Offline / unreachable server must remain a clean no-op.
    let offline = Fixture::new();
    std::fs::write(
        offline.root().join(".coderadar.toml"),
        "[okfgraph]\nenabled = true\ndb_path = \"okfgraph.db\"\n",
    )
    .unwrap();
    let offline_reg = registry(Duration::ZERO);
    let offline_handle = offline_reg.acquire(&offline.root()).expect("offline repo still loads");
    drop(offline_handle);
    assert_eq!(offline_reg.sweep(), 1);
}

#[test]
fn acquire_waits_for_same_root_eviction_shutdown() {
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::Mutex;

    let fixture = Fixture::new();
    let root = fixture.root();
    let db_path = root.join("okfgraph.db");
    let timeline: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let in_delete = Arc::new(AtomicBool::new(false));
    let delete_done = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let lease_seq = Arc::new(AtomicUsize::new(0));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());

    let (srv_timeline, srv_in_del, srv_del_done, srv_stop, srv_seq, srv_db) = (
        Arc::clone(&timeline),
        Arc::clone(&in_delete),
        Arc::clone(&delete_done),
        Arc::clone(&stop),
        Arc::clone(&lease_seq),
        db_path.clone(),
    );
    let server = thread::spawn(move || {
        while !srv_stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let raw = read_request(&mut stream);
                    let first = raw.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");
                    let body = match (method, path) {
                        ("GET", "/health") => json!({"ok": true, "data": {"db_path": srv_db}}),
                        ("POST", "/leases") => {
                            let id = srv_seq.fetch_add(1, Ordering::SeqCst) + 1;
                            srv_timeline.lock().unwrap().push(if id == 1 {
                                "acquire_1"
                            } else {
                                "acquire_2"
                            });
                            json!({"ok": true, "data": {"lease_id": format!("lease-{id}"), "ttl": 60.0}})
                        }
                        ("DELETE", p) if p.starts_with("/leases/lease-1") => {
                            srv_timeline.lock().unwrap().push("delete_1_start");
                            srv_in_del.store(true, Ordering::SeqCst);
                            thread::sleep(Duration::from_millis(250));
                            srv_timeline.lock().unwrap().push("delete_1_end");
                            srv_del_done.store(true, Ordering::SeqCst);
                            json!({"ok": true, "data": {"lease_id": "lease-1", "released": true}})
                        }
                        ("DELETE", _) => json!({"ok": true, "data": {"released": true}}),
                        _ => json!({"ok": true, "data": {}}),
                    };
                    let body = body.to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    std::fs::write(root.join(".coderadar.toml"), "[okfgraph]\nenabled = true\ndb_path = \"okfgraph.db\"\n")
        .unwrap();
    std::fs::write(
        root.join("okfgraph.db.serve.json"),
        json!({"pid": std::process::id(), "url": url, "auth": false}).to_string(),
    )
    .unwrap();

    let reg = registry(Duration::ZERO);
    let h1 = reg.acquire(&root).unwrap();
    drop(h1);

    let sweeper = thread::spawn(move || reg.sweep());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !in_delete.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "sweep never entered lease release");
        thread::sleep(Duration::from_millis(5));
    }

    let caller_root = root.clone();
    let caller_done_flag = Arc::clone(&delete_done);
    let saw_delete_done = Arc::new(AtomicBool::new(false));
    let saw_flag = Arc::clone(&saw_delete_done);
    let caller = thread::spawn(move || {
        let handle = reg.acquire(&caller_root).unwrap();
        saw_flag.store(caller_done_flag.load(Ordering::SeqCst), Ordering::SeqCst);
        handle
    });

    assert_eq!(sweeper.join().unwrap(), 1);
    let h2 = caller.join().unwrap();
    assert!(
        saw_delete_done.load(Ordering::SeqCst),
        "acquire() returned before same-root eviction shutdown completed"
    );
    drop(h2);
    assert_eq!(reg.sweep(), 1);

    stop.store(true, Ordering::Release);
    server.join().unwrap();

    assert_eq!(*timeline.lock().unwrap(), vec!["acquire_1", "delete_1_start", "delete_1_end", "acquire_2"]);
}
