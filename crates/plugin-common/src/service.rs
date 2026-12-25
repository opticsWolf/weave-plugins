// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared weave-node 2.0 service loop (`--weave-node`), used by `bobine-plugin`
//! and `brocart`.
//!
//! Returns cleanly on `bye` / end-of-file instead of calling
//! `std::process::exit`, cancelling and joining detached workers and in-flight
//! RPCs before `plugin.release_all()` so the caller can stop its HTTP host and
//! remove the discovery record.

use std::collections::HashMap;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value as Json};
use weave_node::wire::{self, Outgoing};
use weave_node::{HookKind, Host, Inputs, NodeUi, Outputs, Plugin, UiEffect, Value};

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

/// Write one frame; false when the host is gone.
fn send(out: &Out, header: &Json, payload: &[u8]) -> bool {
    let mut w = out.lock().unwrap_or_else(|e| e.into_inner());
    wire::write_frame(&mut *w, header, payload).is_ok()
}

/// Tell Weave why this plugin cannot run, in answer to its `describe`: the
/// plugins dialog then shows *message* instead of a process that just ended.
pub fn refuse(package: &str, version: &str, message: &str) -> io::Result<()> {
    let mut out = protocol_out();
    let hello = json!({
        "op": "hello",
        "revision": "weave-node 2.0",
        "pid": std::process::id(),
        "crate": package,
        "version": version,
        "contracts": {},
    });
    wire::write_frame(&mut out, &hello, &[])?;
    let mut input = BufReader::new(io::stdin().lock());
    while let Some((header, _)) = wire::read_frame(&mut input)? {
        match header["op"].as_str() {
            Some("describe") => {
                return wire::write_frame(&mut out, &json!({"op": "error", "message": message}), &[]);
            }
            Some("bye") => break,
            _ => {}
        }
    }
    Ok(())
}

/// Standard output for frames, with stdout turned to standard error on Unix
/// and Windows so a stray `println!` or C `printf` cannot corrupt a frame.
///
/// Public so a stdio protocol other than weave-node (Craie's standalone
/// `serve` JSON-RPC) gets the same protection. Call it once, before any
/// other thread writes to stdout.
pub fn protocol_out() -> Box<dyn Write + Send> {
    #[cfg(unix)]
    unsafe {
        use std::os::fd::FromRawFd;
        let fd = libc::dup(1);
        if fd >= 0 && libc::dup2(2, 1) >= 0 {
            return Box::new(BufWriter::new(std::fs::File::from_raw_fd(fd)));
        }
    }
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        extern "C" {
            fn _dup2(fd1: i32, fd2: i32) -> i32;
        }
        extern "system" {
            fn GetStdHandle(n_std_handle: u32) -> isize;
            fn SetStdHandle(n_std_handle: u32, h_handle: isize) -> i32;
        }
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        const STD_ERROR_HANDLE: u32 = -12i32 as u32;

        let raw_out = GetStdHandle(STD_OUTPUT_HANDLE);
        let raw_err = GetStdHandle(STD_ERROR_HANDLE);
        if raw_out != 0 && raw_out != INVALID_HANDLE_VALUE && raw_err != 0 && raw_err != INVALID_HANDLE_VALUE
        {
            let mut proto_handle: isize = 0;
            let proc = GetCurrentProcess();
            // Duplicate without inheritance so spawned children never hold the protocol pipe.
            let ok = DuplicateHandle(proc, raw_out, proc, &mut proto_handle, 0, 0, DUPLICATE_SAME_ACCESS);
            if ok != 0 && proto_handle != 0 && proto_handle != INVALID_HANDLE_VALUE {
                // Redirect CRT fd 1 (C stdout) and Win32 STD_OUTPUT_HANDLE (Rust println!).
                let _ = _dup2(2, 1);
                SetStdHandle(STD_OUTPUT_HANDLE, raw_err);
                return Box::new(BufWriter::new(std::fs::File::from_raw_handle(
                    proto_handle as std::os::windows::io::RawHandle,
                )));
            }
        }
    }
    Box::new(BufWriter::new(io::stdout()))
}

struct ProcHost {
    out: Out,
    cancel: Arc<AtomicBool>,
}

impl Host for ProcHost {
    fn status(&mut self, text: &str) {
        send(&self.out, &json!({"op": "status", "text": text}), &[]);
    }
    fn progress(&mut self, done: f32) {
        send(&self.out, &json!({"op": "progress", "done": done}), &[]);
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn set_state(&mut self, state: &str) {
        send(&self.out, &json!({"op": "set_state", "state": state}), &[]);
    }
    fn display(&mut self, name: &str, value: &Value) {
        let mut outgoing = Outgoing::new();
        if let Ok(val) = outgoing.value(value) {
            send(&self.out, &json!({"op": "display", "name": name, "value": val}), &outgoing.payload);
        } else {
            outgoing.discard();
        }
    }
    fn progress_labeled(&mut self, done: f32, message: Option<&str>) {
        match message {
            Some(m) if !m.is_empty() => {
                send(&self.out, &json!({"op": "progress", "done": done, "message": m}), &[]);
            }
            _ => self.progress(done),
        }
    }
    fn stream(&mut self, port: &str, value: &Value) {
        let mut outgoing = Outgoing::new();
        if let Ok(val) = outgoing.value(value) {
            send(&self.out, &json!({"op": "stream", "port": port, "value": val}), &outgoing.payload);
        } else {
            outgoing.discard();
        }
    }
    fn pulse(&mut self, port: &str) {
        send(&self.out, &json!({"op": "pulse", "port": port}), &[]);
    }
}

/// Live effects and cooperative cancellation for a detached run.
pub struct DetachedContext {
    out: Out,
    instance: u64,
    cancelled: Arc<AtomicBool>,
}

impl DetachedContext {
    pub fn instance(&self) -> u64 {
        self.instance
    }

    fn value(&self, mut frame: Json, value: &Value) -> Result<(), String> {
        let mut outgoing = Outgoing::new();
        frame["value"] = outgoing.value(value).inspect_err(|_| outgoing.discard())?;
        if send(&self.out, &frame, &outgoing.payload) {
            Ok(())
        } else {
            Err("the host closed the pipe".to_string())
        }
    }
}

impl Host for DetachedContext {
    fn status(&mut self, text: &str) {
        send(&self.out, &json!({"op": "status", "instance": self.instance, "text": text}), &[]);
    }
    fn progress(&mut self, done: f32) {
        send(&self.out, &json!({"op": "progress", "instance": self.instance, "done": done}), &[]);
    }
    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    fn set_state(&mut self, state: &str) {
        send(&self.out, &json!({"op": "set_state", "instance": self.instance, "state": state}), &[]);
    }
    fn display(&mut self, name: &str, value: &Value) {
        let _ = self.value(json!({"op": "display", "instance": self.instance, "name": name}), value);
    }
    fn progress_labeled(&mut self, done: f32, message: Option<&str>) {
        match message {
            Some(m) if !m.is_empty() => {
                send(
                    &self.out,
                    &json!({"op": "progress", "instance": self.instance, "done": done, "message": m}),
                    &[],
                );
            }
            _ => self.progress(done),
        }
    }
    fn stream(&mut self, port: &str, value: &Value) {
        let _ = self.value(json!({"op": "stream", "instance": self.instance, "port": port}), value);
    }
    fn pulse(&mut self, port: &str) {
        send(&self.out, &json!({"op": "pulse", "instance": self.instance, "port": port}), &[]);
    }
}

pub type DetachedJob = Box<dyn FnOnce(DetachedContext) -> Result<Outputs, String> + Send>;

/// The RPC handler signature: receives the method, params and the call's
/// cancellation flag (set by `rpc_cancel`).
pub type RpcHandler = fn(&str, &Json, &AtomicBool) -> Result<Json, Json>;

/// Optional detached-kind dispatcher (`kind`, inputs, state).
pub type DetachHandler = fn(&str, &Inputs, Option<&str>) -> Option<DetachedJob>;

/// What one plugin service exposes besides its node kinds.
#[derive(Clone, Copy)]
pub struct ServiceConfig {
    pub contracts: &'static str,
    pub rpc: Option<RpcHandler>,
    pub detach: Option<DetachHandler>,
}

impl ServiceConfig {
    pub fn declarations_only() -> Self {
        ServiceConfig { contracts: "{}", rpc: None, detach: None }
    }
}

fn encode_hook_frame(ui: NodeUi) -> Result<(Json, Outgoing), String> {
    let mut outgoing = Outgoing::new();
    let mut effects = Vec::with_capacity(ui.effects.len());
    for eff in &ui.effects {
        let j = match eff {
            UiEffect::Execute => json!({"kind": "execute"}),
            UiEffect::Display(name, val) => {
                let v = outgoing.value(val).inspect_err(|_| outgoing.discard())?;
                json!({"kind": "display", "name": name, "value": v})
            }
            UiEffect::Set(name, val) => {
                let v = outgoing.value(val).inspect_err(|_| outgoing.discard())?;
                json!({"kind": "set", "name": name, "value": v})
            }
            UiEffect::Enabled(name, en) => json!({"kind": "enabled", "name": name, "enabled": en}),
            UiEffect::Label(name, text) => json!({"kind": "label", "name": name, "text": text}),
            UiEffect::Busy(b) => json!({"kind": "busy", "busy": b}),
            UiEffect::Pulse(port, val) => {
                let v = outgoing.value(val).inspect_err(|_| outgoing.discard())?;
                json!({"kind": "pulse", "port": port, "value": v})
            }
        };
        effects.push(j);
    }
    Ok((
        json!({
            "op": "hook_result",
            "effects": effects,
            "state": ui.changed_state(),
        }),
        outgoing,
    ))
}

fn error(out: &Out, message: &str) -> bool {
    send(out, &json!({"op": "error", "message": message}), &[])
}

fn send_rpc_result(out: &Out, id: u64, result: Result<Json, Json>) {
    let reply = match result {
        Ok(value) => json!({"op": "rpc_result", "id": id, "result": value}),
        Err(error) => json!({"op": "rpc_result", "id": id, "error": error}),
    };
    send(out, &reply, &[]);
}

/// Serve *plugin* over stdio until the host sends `bye` or closes the pipe.
///
/// Cancels and joins detached workers and in-flight RPC threads before calling
/// `plugin.release_all()`, so the caller can stop its HTTP host and remove the
/// discovery record cleanly.
pub fn run(plugin: &'static Plugin, config: ServiceConfig) -> Result<(), String> {
    run_with_shutdown_deadline(plugin, config).0
}

/// Like [`run`], also returning the shutdown deadline shared by the service
/// loop's worker join so callers can finish tearing down within one budget.
pub fn run_with_shutdown_deadline(
    plugin: &'static Plugin,
    config: ServiceConfig,
) -> (Result<(), String>, Instant) {
    let out: Out = Arc::new(Mutex::new(protocol_out()));
    if let Some(n) = std::env::var("WEAVE_NODE_THREADS").ok().and_then(|t| t.parse::<usize>().ok()) {
        weave_node::set_threads(n);
    }
    let contracts: Json = serde_json::from_str(config.contracts).unwrap_or_else(|_| json!({}));
    let hello = json!({
        "op": "hello",
        "revision": "weave-node 2.0",
        "pid": std::process::id(),
        "crate": plugin.name,
        "version": plugin.version,
        "contracts": contracts,
    });
    if !send(&out, &hello, &[]) {
        return (Ok(()), Instant::now() + SHUTDOWN_JOIN_TIMEOUT);
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let active_compute = Arc::new(AtomicU64::new(0));
    let detached: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    let detached_threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let rpc_cancels: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    let rpc_threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = mpsc::channel::<(Json, Vec<u8>)>();
    {
        let cancel = Arc::clone(&cancel);
        let active_compute = Arc::clone(&active_compute);
        let detached = Arc::clone(&detached);
        let rpc_cancels = Arc::clone(&rpc_cancels);
        std::thread::spawn(move || {
            let mut input = BufReader::new(io::stdin());
            loop {
                let Ok(Some((header, payload))) = wire::read_frame(&mut input as &mut dyn Read) else {
                    break;
                };
                let bye = header["op"] == "bye";
                let instance = header["instance"].as_u64();
                if header["op"] == "cancel" {
                    if let Some(flag) = instance
                        .and_then(|id| detached.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned())
                    {
                        flag.store(true, Ordering::Release);
                    } else if instance.is_none_or(|id| id == active_compute.load(Ordering::Acquire)) {
                        cancel.store(true, Ordering::Release);
                    }
                    continue;
                }
                if header["op"] == "rpc_cancel" {
                    if let Some(id) = header["id"].as_u64() {
                        if let Some(flag) =
                            rpc_cancels.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned()
                        {
                            flag.store(true, Ordering::Release);
                        }
                    }
                    continue;
                }
                if header["op"] == "compute" {
                    active_compute.store(instance.unwrap_or(0), Ordering::Release);
                    cancel.store(false, Ordering::Release);
                }
                if tx.send((header, payload)).is_err() || bye {
                    break;
                }
            }
        });
    }

    while let Ok((header, payload)) = rx.recv() {
        match header["op"].as_str().unwrap_or("") {
            "describe" => {
                if !send(&out, &json!({"op": "declarations", "declarations": plugin.declarations()}), &[]) {
                    break;
                }
            }
            "threads" => {
                if let Some(n) = header["threads"].as_u64() {
                    weave_node::set_threads(n as usize);
                }
            }
            "rpc" => {
                let Some(id) = header["id"].as_u64() else {
                    continue;
                };
                let method = header["method"].as_str().unwrap_or("").to_string();
                let params = header["params"].clone();
                let out = out.clone();
                let cancelled = Arc::new(AtomicBool::new(false));
                rpc_cancels.lock().unwrap_or_else(|e| e.into_inner()).insert(id, Arc::clone(&cancelled));
                let rpc_cancels_for_thread = Arc::clone(&rpc_cancels);
                let rpc_threads = Arc::clone(&rpc_threads);
                let thread = std::thread::spawn(move || {
                    let result = match config.rpc {
                        Some(handler) => std::panic::catch_unwind(|| handler(&method, &params, &cancelled))
                            .unwrap_or_else(|_| Err(rpc_error(-32603, "plugin RPC handler panicked"))),
                        None => Err(rpc_error(
                            -32601,
                            format!("{}/{} declares no RPC methods", plugin.name, method),
                        )),
                    };
                    rpc_cancels_for_thread.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                    send_rpc_result(&out, id, result);
                });
                let mut threads = rpc_threads.lock().unwrap_or_else(|e| e.into_inner());
                threads.retain(|thread| !thread.is_finished());
                threads.push(thread);
            }
            "compute" => {
                let run = || -> Result<Option<(Json, Outgoing)>, String> {
                    let kind = header["kind"].as_str().ok_or("compute without a kind")?;
                    let ports = wire::read_values(&header["inputs"], &payload)?;
                    let params = header["params"].as_object().cloned().unwrap_or_default();
                    let state = header["state"].as_str().map(str::to_string);
                    let instance = header.get("instance").and_then(Json::as_u64).unwrap_or(0);
                    let inputs = Inputs::new(ports, params);
                    if header["can_detach"] == true {
                        if let Some(job) =
                            config.detach.and_then(|detach| detach(kind, &inputs, state.as_deref()))
                        {
                            let cancelled = Arc::new(AtomicBool::new(cancel.load(Ordering::Acquire)));
                            let ctx = DetachedContext { out: out.clone(), instance, cancelled };
                            start_detached(
                                job,
                                ctx,
                                Arc::clone(&detached),
                                Arc::clone(&detached_threads),
                                &cancel,
                            );
                            return Ok(None);
                        }
                    }
                    let mut host = ProcHost { out: out.clone(), cancel: Arc::clone(&cancel) };
                    let outputs = plugin.compute_instance(instance, kind, &inputs, &mut host, state)?;
                    let mut outgoing = Outgoing::new();
                    let values = outgoing.values(&outputs.0).inspect_err(|_| outgoing.discard())?;
                    Ok(Some((values, outgoing)))
                };
                match run() {
                    Ok(None) => {}
                    Ok(Some((values, outgoing))) => {
                        if !send(&out, &json!({"op": "result", "outputs": values}), &outgoing.payload) {
                            break;
                        }
                    }
                    Err(message) => {
                        if !error(&out, &message) {
                            break;
                        }
                    }
                }
            }
            "release" => {
                if let Some(instance) = header.get("instance").and_then(Json::as_u64) {
                    plugin.release_instance(instance);
                }
            }
            "migrate" => {
                let kind = header["kind"].as_str().unwrap_or("");
                let from = header["from"].as_u64().unwrap_or(0) as u32;
                let state = header["state"].as_str().unwrap_or("");
                match plugin.migrate(kind, from, state) {
                    Ok(state) => {
                        if !send(&out, &json!({"op": "migrated", "state": state}), &[]) {
                            break;
                        }
                    }
                    Err(message) => {
                        if !error(&out, &message) {
                            break;
                        }
                    }
                }
            }
            "facts" => {
                let run = || -> Result<Json, String> {
                    let kind = header["kind"].as_str().ok_or("facts without a kind")?;
                    let ports = match header.get("values") {
                        Some(v) if !v.is_null() => wire::read_values(v, &payload)?,
                        _ => Vec::new(),
                    };
                    let state = header["state"].as_str();
                    let facts = plugin.facts(kind, &Inputs::new(ports, Default::default()), state)?;
                    Ok(json!({"op": "facts_result", "facts": facts}))
                };
                match run() {
                    Ok(resp) => {
                        if !send(&out, &resp, &[]) {
                            break;
                        }
                    }
                    Err(message) => {
                        if !error(&out, &message) {
                            break;
                        }
                    }
                }
            }
            "structure" => {
                let run = || -> Result<Json, String> {
                    let kind = header["kind"].as_str().ok_or("structure without a kind")?;
                    let facts = header.get("facts").cloned().unwrap_or_else(|| json!({}));
                    let state = header["state"].as_str();
                    let structure = plugin.structure(kind, &facts, state)?;
                    Ok(json!({"op": "structure_result", "structure": structure.to_json()}))
                };
                match run() {
                    Ok(resp) => {
                        if !send(&out, &resp, &[]) {
                            break;
                        }
                    }
                    Err(message) => {
                        if !error(&out, &message) {
                            break;
                        }
                    }
                }
            }
            "on_action" | "on_finished" => {
                let op = header["op"].as_str().unwrap_or("on_action");
                let run = || -> Result<(Json, Outgoing), String> {
                    let kind = header["kind"].as_str().ok_or_else(|| format!("{op} without a kind"))?;
                    let instance = header.get("instance").and_then(Json::as_u64);
                    let action = header.get("action").and_then(Json::as_str);
                    let hook = match (op, action) {
                        ("on_finished", _) => HookKind::Finished,
                        (_, Some(action)) => HookKind::Action(action),
                        _ => return Err(format!("{op} without an action")),
                    };
                    let params = header["params"].as_object().cloned().unwrap_or_default();
                    let cached = match header.get("cached") {
                        Some(v) if !v.is_null() => wire::read_values(v, &payload)?,
                        _ => Vec::new(),
                    };
                    let state = header["state"].as_str();
                    let ui = plugin.hook(hook, kind, instance, &Inputs::new(cached, params), state)?;
                    encode_hook_frame(ui)
                };
                match run() {
                    Ok((resp, outgoing)) => {
                        if !send(&out, &resp, &outgoing.payload) {
                            break;
                        }
                    }
                    Err(message) => {
                        if !error(&out, &message) {
                            break;
                        }
                    }
                }
            }
            "bye" => break,
            other => {
                if !error(&out, &format!("{other:?} is not an op of weave-node 2.0")) {
                    break;
                }
            }
        }
    }

    // Stop and join every worker before releasing plugin state so teardown
    // (e.g. Brocart's graph shutdown) never races running jobs, bounded so a
    // hung non-job op cannot freeze plugin shutdown indefinitely.
    for flag in detached.lock().unwrap_or_else(|e| e.into_inner()).values() {
        flag.store(true, Ordering::Release);
    }
    for flag in rpc_cancels.lock().unwrap_or_else(|e| e.into_inner()).values() {
        flag.store(true, Ordering::Release);
    }
    let mut workers = std::mem::take(&mut *rpc_threads.lock().unwrap_or_else(|e| e.into_inner()));
    workers.extend(std::mem::take(&mut *detached_threads.lock().unwrap_or_else(|e| e.into_inner())));
    let deadline = Instant::now() + SHUTDOWN_JOIN_TIMEOUT;
    let unfinished = join_workers_until(workers, deadline);
    if unfinished > 0 {
        eprintln!(
            "plugin-common: {unfinished} worker thread(s) still running after shutdown timeout ({SHUTDOWN_JOIN_TIMEOUT:?})"
        );
    }
    plugin.release_all();
    let _ = out.lock().map(|mut w| w.flush());
    (Ok(()), deadline)
}

/// Overall budget for joining in-flight RPC and detached worker threads on `bye`/EOF.
pub const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Poll and join *threads* until *deadline*, returning how many are still running.
pub fn join_workers_until(threads: Vec<std::thread::JoinHandle<()>>, deadline: Instant) -> usize {
    let mut pending = threads;
    while !pending.is_empty() {
        let mut still_running = Vec::new();
        for handle in pending {
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                still_running.push(handle);
            }
        }
        pending = still_running;
        if pending.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    pending.len()
}

fn start_detached(
    job: DetachedJob,
    ctx: DetachedContext,
    active: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    threads: Arc<Mutex<Vec<std::thread::JoinHandle<()>>>>,
    ordinary_cancel: &AtomicBool,
) {
    let instance = ctx.instance;
    let out = ctx.out.clone();
    active.lock().unwrap_or_else(|e| e.into_inner()).insert(instance, ctx.cancelled.clone());
    if ordinary_cancel.load(Ordering::Acquire) {
        ctx.cancelled.store(true, Ordering::Release);
    }
    send(&out, &json!({"op": "detached", "instance": instance}), &[]);
    let thread = std::thread::spawn(move || {
        let cancelled = ctx.cancelled.clone();
        let mut outgoing = Outgoing::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(ctx)))
            .unwrap_or_else(|_| Err("detached handler panicked".into()))
            .and_then(|outputs| outgoing.values(&outputs.0).inspect_err(|_| outgoing.discard()));
        active.lock().unwrap_or_else(|e| e.into_inner()).remove(&instance);
        let header = match result {
            Ok(outputs) => json!({"op": "finished", "instance": instance, "outputs": outputs}),
            Err(message) => {
                let code = if cancelled.load(Ordering::Acquire) { "cancelled" } else { "failed" };
                json!({
                    "op": "finished",
                    "instance": instance,
                    "error": {"code": code, "message": message},
                })
            }
        };
        send(&out, &header, &outgoing.payload);
    });
    let mut threads = threads.lock().unwrap_or_else(|e| e.into_inner());
    threads.retain(|thread| !thread.is_finished());
    threads.push(thread);
}

/// A JSON-RPC error object.
pub fn rpc_error(code: i64, message: impl Into<String>) -> Json {
    json!({"code": code, "message": message.into()})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_workers_until_returns_after_deadline_and_joins_finished_threads() {
        let fast = std::thread::spawn(|| {});
        let (tx, rx) = mpsc::channel::<()>();
        let slow = std::thread::spawn(move || {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        });
        let start = Instant::now();
        let unfinished = join_workers_until(vec![fast, slow], Instant::now() + Duration::from_millis(80));
        assert_eq!(unfinished, 1, "only the hung worker should remain");
        assert!(start.elapsed() < Duration::from_secs(2), "join must not wait for the slow worker");
        let _ = tx.send(());
    }
}
