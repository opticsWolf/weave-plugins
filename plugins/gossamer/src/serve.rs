// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `gossamer-plugin serve`: the `gossamer.*` methods as JSON-RPC 2.0 over
//! stdio, with no Weave. One JSON object per line in each direction.
//!
//! - Requests run on their own threads, so a slow call never holds up others;
//!   replies arrive in any order.
//! - `{"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":k}}` cancels
//!   call *k*.
//! - `shutdown` (request) or end of input stops the server: running calls are
//!   cancelled and joined (bounded).
//! - Standard output carries only protocol lines: it is redirected to standard
//!   error first (`plugin_common::service::protocol_out`).

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value as Json};

use crate::rpc;
use crate::state::PluginState;

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

/// Budget for joining running calls at shutdown.
const SHUTDOWN_JOIN: Duration = Duration::from_secs(10);

fn send(out: &Out, message: &Json) -> bool {
    let Ok(mut line) = serde_json::to_string(message) else {
        return false;
    };
    line.push('\n');
    let mut out = out.lock().unwrap_or_else(|error| error.into_inner());
    out.write_all(line.as_bytes()).and_then(|()| out.flush()).is_ok()
}

fn reply(out: &Out, id: &Json, result: Result<Json, Json>) {
    let message = match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    };
    send(out, &message);
}

fn id_key(id: &Json) -> String {
    id.to_string()
}

/// Serve JSON-RPC on *input* / *out* until `shutdown` or end of input.
pub fn serve_on(state: Arc<PluginState>, input: impl BufRead, out: Out) {
    let calls: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut threads: Vec<JoinHandle<()>> = Vec::new();
    for line in input.lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let message: Json = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(err) => {
                reply(&out, &Json::Null, Err(rpc::error(-32700, format!("parse error: {err}"))));
                continue;
            }
        };
        let Some(method) = message.get("method").and_then(Json::as_str).map(str::to_string) else {
            let id = message.get("id").cloned().unwrap_or(Json::Null);
            reply(&out, &id, Err(rpc::error(-32600, "invalid request: no method")));
            continue;
        };
        let params = message.get("params").cloned().unwrap_or(Json::Null);
        let id = message.get("id").cloned();
        match (method.as_str(), id) {
            ("$/cancelRequest", _) => {
                let target = params.get("id").cloned().unwrap_or(Json::Null);
                if let Some(flag) = calls.lock().unwrap_or_else(|e| e.into_inner()).get(&id_key(&target)) {
                    flag.store(true, Ordering::Release);
                }
            }
            ("exit", _) => break,
            ("shutdown", Some(id)) => {
                reply(&out, &id, Ok(Json::Null));
                break;
            }
            (_, None) => {}
            (_, Some(id)) => {
                let cancel = Arc::new(AtomicBool::new(false));
                let thread_cancel = Arc::clone(&cancel);
                calls.lock().unwrap_or_else(|e| e.into_inner()).insert(id_key(&id), Arc::clone(&cancel));
                let out = out.clone();
                let calls = Arc::clone(&calls);
                let state = Arc::clone(&state);
                let method_name = method.clone();
                let thread = std::thread::spawn(move || {
                    let cancelled = || cancel.load(Ordering::Acquire);
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        rpc::dispatch(&state, &method, &params, &cancelled)
                    }))
                    .unwrap_or_else(|_| Err(rpc::error(rpc::INTERNAL_ERROR, format!("{method} panicked"))));
                    let mut active = calls.lock().unwrap_or_else(|e| e.into_inner());
                    let key = id_key(&id);
                    if active.get(&key).is_some_and(|existing| Arc::ptr_eq(existing, &thread_cancel)) {
                        active.remove(&key);
                    }
                    drop(active);
                    reply(&out, &id, result);
                });
                let _ = method_name;
                threads.retain(|thread| !thread.is_finished());
                threads.push(thread);
            }
        }
    }
    for flag in calls.lock().unwrap_or_else(|e| e.into_inner()).values() {
        flag.store(true, Ordering::Release);
    }
    let deadline = Instant::now() + SHUTDOWN_JOIN;
    let unfinished = plugin_common::service::join_workers_until(threads, deadline);
    if unfinished > 0 {
        eprintln!("gossamer-plugin: {unfinished} call(s) still running after {SHUTDOWN_JOIN:?}");
    }
    let _ = out.lock().map(|mut out| out.flush());
}

/// `gossamer-plugin serve` on the process's stdin and stdout.
pub fn run(state: Arc<PluginState>) -> Result<(), String> {
    let out: Out = Arc::new(Mutex::new(plugin_common::service::protocol_out()));
    eprintln!("gossamer-plugin: serving gossamer.* JSON-RPC on stdio");
    serve_on(state, io::stdin().lock(), out);
    Ok(())
}
