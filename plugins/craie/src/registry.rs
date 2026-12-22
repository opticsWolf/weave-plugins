// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-root project registry (§10.2).
//!
//! One loaded [`coderadar::api::Project`] per canonical root, loaded on first
//! use and dropped after an idle time. Every RPC, node compute, reindex and
//! mutation holds a [`Handle`], which counts as a user of its project.
//!
//! Eviction never races work:
//! - user counts only go up while the registry lock is held, and a sweep
//!   evicts a project only while holding that lock, when its user count is
//!   zero **and** its write lock is free; otherwise it skips the project and
//!   tries again on the next sweep;
//! - a request that arrives during an eviction waits on the registry lock and
//!   then gets a fresh entry, never a half-dropped one;
//! - before a project is dropped its watcher is stopped and joined, and the
//!   write lock is taken once more so pending mutations (and the provenance
//!   writes CodeRadar records inside them) have finished.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use coderadar::api::{Project, ReindexParams};
use serde_json::{json, Value as Json};

use crate::lease::{self, CodeDbLease};

/// Default idle time before an unused project is dropped (§10.2).
pub const DEFAULT_IDLE: Duration = Duration::from_secs(600);

/// What an opener returns: the project and the HTTP embedding endpoint it was
/// configured with, if any.
pub struct Opened {
    pub project: Project,
    pub embedding_endpoint: Option<String>,
}

/// Opens one root. Production uses [`crate::embed::open_project`]; tests can
/// count or slow opens.
pub type Opener = dyn Fn(&Path) -> Result<Opened, String> + Send + Sync;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Registry counters, for `craie.projects` and the eviction tests.
#[derive(Default)]
pub struct Stats {
    /// Projects opened.
    pub loads: AtomicU64,
    /// Loaded projects dropped by a sweep or shutdown.
    pub evictions: AtomicU64,
    /// Handles that saw their project evicted while they held it. Must stay 0.
    pub violations: AtomicU64,
}

/// A loaded project and what runs beside it.
pub struct Loaded {
    project: Project,
    embedding_endpoint: Option<String>,
    watcher: Mutex<Option<Watcher>>,
    lease: Mutex<Option<CodeDbLease>>,
}

impl Loaded {
    fn stop_watcher(&self) {
        let watcher = lock(&self.watcher).take();
        if let Some(watcher) = watcher {
            watcher.stop();
        }
    }

    fn release_lease(&self) {
        let lease = lock(&self.lease).take();
        if let Some(lease) = lease {
            lease.release();
        }
    }
}

impl Drop for Loaded {
    fn drop(&mut self) {
        self.release_lease();
    }
}

struct Entry {
    root: PathBuf,
    users: AtomicUsize,
    last_used: Mutex<Instant>,
    loaded: Mutex<Option<Arc<Loaded>>>,
    /// Serializes mutations, reindexes and watcher refreshes on this project.
    write: Arc<Mutex<()>>,
    evicted: AtomicBool,
}

impl Entry {
    fn touch(&self) {
        *lock(&self.last_used) = Instant::now();
    }

    /// Stop the watcher, wait for pending writes, release the code-database
    /// lease, then drop the project. Returns whether a project was loaded.
    fn shutdown(&self) -> bool {
        let loaded = lock(&self.loaded).take();
        let Some(loaded) = loaded else {
            return false;
        };
        loaded.stop_watcher();
        let _pending_writes = lock(&self.write);
        loaded.release_lease();
        drop(loaded);
        true
    }
}

/// A counted reference to one loaded project. Dropping it releases the use.
pub struct Handle {
    entry: Arc<Entry>,
    loaded: Arc<Loaded>,
    stats: Arc<Stats>,
}

impl Handle {
    /// The loaded project.
    pub fn project(&self) -> &Project {
        &self.loaded.project
    }

    /// The root the project was requested under.
    pub fn root(&self) -> &Path {
        &self.entry.root
    }

    /// The project's HTTP embedding endpoint, when embroider configured one.
    pub fn embedding_endpoint(&self) -> Option<&str> {
        self.loaded.embedding_endpoint.as_deref()
    }

    /// Take the project's write lock (mutations and reindexes serialize on it;
    /// reads never take it).
    pub fn write(&self) -> MutexGuard<'_, ()> {
        lock(&self.entry.write)
    }
}

impl Clone for Handle {
    fn clone(&self) -> Self {
        // The count is already at least one, so no sweep can evict meanwhile.
        self.entry.users.fetch_add(1, Ordering::SeqCst);
        Handle {
            entry: Arc::clone(&self.entry),
            loaded: Arc::clone(&self.loaded),
            stats: Arc::clone(&self.stats),
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.entry.evicted.load(Ordering::SeqCst) {
            self.stats.violations.fetch_add(1, Ordering::SeqCst);
        }
        self.entry.touch();
        self.entry.users.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Releases a use taken before the project finished loading.
struct PendingUse(Arc<Entry>);

impl Drop for PendingUse {
    fn drop(&mut self) {
        self.0.touch();
        self.0.users.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Removes a root key from `Registry::evicting` and wakes waiters once
/// `Entry::shutdown` finishes (even if it unwinds).
struct EvictingGuard<'a> {
    evicting: &'a (Mutex<HashSet<String>>, Condvar),
    keys: Vec<String>,
}

impl Drop for EvictingGuard<'_> {
    fn drop(&mut self) {
        if self.keys.is_empty() {
            return;
        }
        let mut set = lock(&self.evicting.0);
        for key in self.keys.drain(..) {
            set.remove(&key);
        }
        self.evicting.1.notify_all();
    }
}

/// The registry: one entry per canonical root.
pub struct Registry {
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    /// Roots currently executing `Entry::shutdown` (outside `entries`);
    /// concurrent `acquire()` calls for the same root wait until teardown finishes.
    evicting: (Mutex<HashSet<String>>, Condvar),
    idle_ms: AtomicU64,
    lease_renew_ms: AtomicU64,
    watch: bool,
    closing: AtomicBool,
    workers: Mutex<Vec<(Arc<AtomicBool>, JoinHandle<()>)>>,
    opener: Box<Opener>,
    stats: Arc<Stats>,
}

impl Registry {
    /// A registry that opens roots with *opener*.
    pub fn new(idle: Duration, watch: bool, opener: Box<Opener>) -> Registry {
        Registry {
            entries: Mutex::new(HashMap::new()),
            evicting: (Mutex::new(HashSet::new()), Condvar::new()),
            idle_ms: AtomicU64::new(idle.as_millis().min(u128::from(u64::MAX)) as u64),
            lease_renew_ms: AtomicU64::new(
                lease::DEFAULT_LEASE_RENEW.as_millis().min(u128::from(u64::MAX)) as u64
            ),
            watch,
            closing: AtomicBool::new(false),
            workers: Mutex::new(Vec::new()),
            opener,
            stats: Arc::new(Stats::default()),
        }
    }

    /// A registry with the production opener (embroider lane when running).
    pub fn with_default_opener(idle: Duration, watch: bool) -> Registry {
        Registry::new(idle, watch, Box::new(crate::embed::open_project))
    }

    pub fn idle(&self) -> Duration {
        Duration::from_millis(self.idle_ms.load(Ordering::Relaxed))
    }

    pub fn set_idle(&self, idle: Duration) {
        self.idle_ms.store(idle.as_millis().min(u128::from(u64::MAX)) as u64, Ordering::Relaxed);
    }

    /// Upper bound on the code-database lease renewal interval (default 20 s).
    pub fn lease_renew(&self) -> Duration {
        Duration::from_millis(self.lease_renew_ms.load(Ordering::Relaxed))
    }

    /// Override the lease renewal cap (primarily for tests).
    pub fn set_lease_renew(&self, interval: Duration) {
        self.lease_renew_ms.store(interval.as_millis().min(u128::from(u64::MAX)) as u64, Ordering::Relaxed);
    }

    /// Track a background worker (e.g. `craie-reindex`) so shutdown can
    /// signal and join it within a single bounded budget.
    pub fn track_worker(&self, stop: Arc<AtomicBool>, handle: JoinHandle<()>) {
        let mut workers = lock(&self.workers);
        workers.retain(|(_, existing)| !existing.is_finished());
        workers.push((stop, handle));
    }

    /// Number of tracked background workers that have not finished yet.
    pub fn worker_count(&self) -> usize {
        let mut workers = lock(&self.workers);
        workers.retain(|(_, existing)| !existing.is_finished());
        workers.len()
    }

    /// Signal all tracked background workers to stop and join them up to *deadline*.
    pub fn join_workers_until(&self, deadline: Instant) -> usize {
        let entries = std::mem::take(&mut *lock(&self.workers));
        let mut handles = Vec::with_capacity(entries.len());
        for (stop, handle) in entries {
            stop.store(true, Ordering::Release);
            handles.push(handle);
        }
        plugin_common::service::join_workers_until(handles, deadline)
    }

    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// A handle on *root*'s project, loading it when it is not loaded.
    pub fn acquire(&self, root: &Path) -> Result<Handle, String> {
        if self.closing.load(Ordering::SeqCst) {
            return Err("EngineError: craie is shutting down".to_string());
        }
        if !root.is_dir() {
            return Err(format!("InvalidRequest: `{}` is not a readable project directory", root.display()));
        }
        let key = core_indexer::engine::root_key(root);
        let entry = loop {
            let mut entries = lock(&self.entries);
            if self.closing.load(Ordering::SeqCst) {
                return Err("EngineError: craie is shutting down".to_string());
            }
            let mut evicting = lock(&self.evicting.0);
            if evicting.contains(&key) {
                // Release `entries` before waiting so other roots stay unblocked.
                drop(entries);
                while evicting.contains(&key) {
                    evicting = self.evicting.1.wait(evicting).unwrap_or_else(|e| e.into_inner());
                }
                continue;
            }
            drop(evicting);
            let entry = entries
                .entry(key.clone())
                .or_insert_with(|| {
                    Arc::new(Entry {
                        root: root.to_path_buf(),
                        users: AtomicUsize::new(0),
                        last_used: Mutex::new(Instant::now()),
                        loaded: Mutex::new(None),
                        write: Arc::new(Mutex::new(())),
                        evicted: AtomicBool::new(false),
                    })
                })
                .clone();
            // Counted under the registry lock: from here no sweep evicts it.
            entry.users.fetch_add(1, Ordering::SeqCst);
            break entry;
        };
        let pending = PendingUse(Arc::clone(&entry));
        let loaded = {
            let mut slot = lock(&entry.loaded);
            match slot.as_ref() {
                Some(loaded) => Arc::clone(loaded),
                None => {
                    let opened = (self.opener)(&entry.root)?;
                    let lease = CodeDbLease::acquire(&entry.root, self.lease_renew());
                    let loaded = Arc::new(Loaded {
                        project: opened.project,
                        embedding_endpoint: opened.embedding_endpoint,
                        watcher: Mutex::new(None),
                        lease: Mutex::new(lease),
                    });
                    if self.watch {
                        match Watcher::start(
                            loaded.project.root(),
                            Arc::downgrade(&loaded),
                            Arc::clone(&entry.write),
                        ) {
                            Ok(watcher) => *lock(&loaded.watcher) = Some(watcher),
                            Err(message) => {
                                eprintln!("craie: watcher for {}: {message}", entry.root.display())
                            }
                        }
                    }
                    self.stats.loads.fetch_add(1, Ordering::SeqCst);
                    *slot = Some(Arc::clone(&loaded));
                    loaded
                }
            }
        };
        std::mem::forget(pending);
        entry.touch();
        Ok(Handle { entry, loaded, stats: Arc::clone(&self.stats) })
    }

    /// Evict every project idle for at least the idle time with no users and
    /// no write in progress. Returns how many loaded projects were dropped.
    pub fn sweep(&self) -> usize {
        self.sweep_with(self.idle())
    }

    fn sweep_with(&self, idle: Duration) -> usize {
        let now = Instant::now();
        let mut victims = Vec::new();
        let mut keys = Vec::new();
        {
            let mut entries = lock(&self.entries);
            let mut evicting = lock(&self.evicting.0);
            entries.retain(|key, entry| {
                if entry.users.load(Ordering::SeqCst) != 0 {
                    return true;
                }
                // Users are zero and cannot rise while we hold the registry
                // lock, so nobody is loading this entry: the slot is free.
                let has_project = lock(&entry.loaded).is_some();
                let last_used = *lock(&entry.last_used);
                if has_project && now.saturating_duration_since(last_used) < idle {
                    return true;
                }
                let Ok(write) = entry.write.try_lock() else {
                    return true;
                };
                drop(write);
                entry.evicted.store(true, Ordering::SeqCst);
                evicting.insert(key.clone());
                keys.push(key.clone());
                victims.push(Arc::clone(entry));
                false
            });
        }
        let _guard = EvictingGuard { evicting: &self.evicting, keys };
        let mut dropped = 0;
        for victim in victims {
            if victim.shutdown() {
                dropped += 1;
                self.stats.evictions.fetch_add(1, Ordering::SeqCst);
            }
        }
        dropped
    }

    /// Refuse new work, signal and join tracked workers, wait (bounded) for
    /// users to finish and drop every project. Returns the roots still in use
    /// when the wait ran out.
    pub fn shutdown_all(&self, timeout: Duration) -> Vec<PathBuf> {
        self.shutdown_until(Instant::now() + timeout)
    }

    /// Like [`Registry::shutdown_all`], sharing an existing shutdown *deadline*.
    pub fn shutdown_until(&self, deadline: Instant) -> Vec<PathBuf> {
        self.closing.store(true, Ordering::SeqCst);
        let unfinished = self.join_workers_until(deadline);
        if unfinished > 0 {
            eprintln!("craie: {unfinished} background worker(s) still running at shutdown deadline");
        }
        loop {
            self.sweep_with(Duration::ZERO);
            let busy: Vec<PathBuf> = lock(&self.entries).values().map(|entry| entry.root.clone()).collect();
            if busy.is_empty() || Instant::now() >= deadline {
                return busy;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The registry's entries for `craie.projects`.
    pub fn list(&self) -> Vec<Json> {
        let now = Instant::now();
        let entries = lock(&self.entries);
        let mut rows: Vec<Json> = entries
            .values()
            .map(|entry| {
                // A loader holds the slot while it opens the project; never
                // wait for it with the registry lock held.
                let (loading, loaded) = match entry.loaded.try_lock() {
                    Ok(slot) => (false, slot.clone()),
                    Err(std::sync::TryLockError::Poisoned(slot)) => (false, slot.into_inner().clone()),
                    Err(std::sync::TryLockError::WouldBlock) => (true, None),
                };
                json!({
                    "root": entry.root.to_string_lossy(),
                    "loaded": loaded.is_some(),
                    "loading": loading,
                    "users": entry.users.load(Ordering::SeqCst),
                    "idle_ms": now.saturating_duration_since(*lock(&entry.last_used)).as_millis() as u64,
                    "embedding_endpoint": loaded.as_ref().and_then(|l| l.embedding_endpoint.clone()),
                    "watching": loaded.as_ref().is_some_and(|l| lock(&l.watcher).is_some()),
                })
            })
            .collect();
        rows.sort_by(|a, b| a["root"].as_str().cmp(&b["root"].as_str()));
        rows
    }

    /// How many entries the registry holds (loaded or loading).
    pub fn len(&self) -> usize {
        lock(&self.entries).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A file watcher that refreshes the index incrementally under the
/// project's write lock. Opt-in (`--watch`).
struct Watcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    fn start(root: PathBuf, loaded: Weak<Loaded>, write: Arc<Mutex<()>>) -> Result<Watcher, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("craie-watch".to_string())
            .spawn(move || {
                use core_indexer::fs::watcher::{FileWatcher, WatcherConfig};
                let mut config = WatcherConfig {
                    watch_paths: vec![root.to_string_lossy().into_owned()],
                    ..WatcherConfig::default()
                };
                config.exclude_patterns.extend([".coderadar/".to_string(), ".git/".to_string()]);
                let watcher = match FileWatcher::start(config) {
                    Ok(watcher) => {
                        let _ = ready_tx.send(Ok(()));
                        watcher
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(format!("{error:?}")));
                        return;
                    }
                };
                while !thread_stop.load(Ordering::SeqCst) {
                    if watcher.next_batch_timeout(200).is_none() {
                        continue;
                    }
                    let Some(loaded) = loaded.upgrade() else {
                        break;
                    };
                    let _write = lock(&write);
                    if thread_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Err(message) = loaded.project.reindex(ReindexParams::default()) {
                        eprintln!("craie: watcher refresh of {}: {message}", root.display());
                    }
                }
            })
            .map_err(|err| format!("cannot start the watcher thread: {err}"))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Watcher { stop, thread: Some(thread) }),
            Ok(Err(message)) => {
                let _ = thread.join();
                Err(message)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the watcher thread stopped before starting".to_string())
            }
        }
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

static GLOBAL: OnceLock<Registry> = OnceLock::new();

/// Install the process registry (first call wins).
pub fn init(idle: Duration, watch: bool) -> &'static Registry {
    let registry = GLOBAL.get_or_init(|| Registry::with_default_opener(idle, watch));
    registry.set_idle(idle);
    registry
}

/// The process registry (defaults when [`init`] was not called).
pub fn global() -> &'static Registry {
    GLOBAL.get_or_init(|| Registry::with_default_opener(DEFAULT_IDLE, false))
}

/// Run sweeps on a background thread until the process exits.
pub fn start_sweeper(registry: &'static Registry) {
    let _ = std::thread::Builder::new().name("craie-sweep".to_string()).spawn(move || loop {
        let interval = (registry.idle() / 2).clamp(Duration::from_millis(250), Duration::from_secs(30));
        std::thread::sleep(interval);
        registry.sweep();
    });
}
