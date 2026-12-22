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
