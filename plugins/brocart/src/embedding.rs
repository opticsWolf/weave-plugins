// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The one seam between Brocart and the embedding backend (D11, D12, §10.8).
//!
//! Brocart never links ONNX Runtime. It finds or starts the shared
//! `opticswolf/embroider` host through `plugin-common` discovery, pins a view
//! at the graph's model and width (`POST /admin/load`), and configures the
//! graph's `okf serve`-equivalent server with that scoped text endpoint
//! through OKFgraph's typed `embed::http` selection (`HttpBackend` /
//! `HttpEndpoint`). Embeddings go over embroider's HTTP wire; the
//! `http-embed` feature links no `ort`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use okfgraph::embed::http::{HttpBackend, HttpEndpoint};
use okfgraph::settings::Settings;
use plugin_common::discovery;
use serde_json::{json, Value};

use crate::http;

/// Discovery record name for the shared inference host.
pub const EMBROIDER_SERVICE: &str = "embroider";

/// Plugin id whose installed directory carries the embroider binary.
pub const EMBROIDER_PLUGIN: &str = "opticswolf/embroider";

/// Environment variable naming an explicit embroider binary (tests, dev
/// builds).
pub const EMBROIDER_BIN_ENV: &str = "BROCART_EMBROIDER";

const ADMIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Find the running embroider host, or start one through plugin-common
/// discovery. Returns the host's base URL (no trailing slash).
pub fn ensure_host() -> Result<String, String> {
    if let Some(record) = discovery::find_running(EMBROIDER_SERVICE) {
        return Ok(record.url.trim_end_matches('/').to_string());
    }
    let binary = find_binary().ok_or_else(missing_host_message)?;
    let record = discovery::connect_or_spawn(EMBROIDER_SERVICE, || {
        let mut command = Command::new(&binary);
        command
            .args(["--reuse", "--listen", "127.0.0.1:0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("cannot start embroider at {}: {err}", binary.display()))
    })?;
    Ok(record.url.trim_end_matches('/').to_string())
}

/// The scoped `/v1` endpoint for *model_id* on the running embroider host,
/// loading (or pinning) that view through `/admin/load`.
///
/// Text and vision lanes pass their vector width; a reranker has no width and
/// passes `None`. The endpoint is cached per `(host, model, dim)`, so every
/// graph at the same model and width shares one view and `/admin/load` is not
/// called again for each graph.
pub fn view_endpoint(host_url: &str, model_id: &str, dim: Option<i64>) -> Result<String, String> {
    let host = host_url.trim_end_matches('/').to_string();
    let key = (host.clone(), model_id.to_string(), dim);
    if let Some(found) = cache().lock().unwrap_or_else(|err| err.into_inner()).get(&key).cloned() {
        return Ok(found);
    }
    let mut request = json!({"model_id": model_id});
    if let Some(dim) = dim {
        request["dim"] = json!(dim);
    }
    let admin_detail = match http::post(&format!("{host}/admin/load"), &request, ADMIN_TIMEOUT) {
        Ok(answer) if answer.status == 200 => {
            if let Ok(value) = answer.json() {
                if let Some(endpoint) =
                    value.get("endpoint").and_then(Value::as_str).filter(|e| !e.is_empty())
                {
                    let endpoint = endpoint.to_string();
                    cache().lock().unwrap_or_else(|err| err.into_inner()).insert(key, endpoint.clone());
                    return Ok(endpoint);
                }
            }
            format!("POST {host}/admin/load answered 200 without an endpoint")
        }
        Ok(answer) => {
            format!("POST {host}/admin/load answered {}: {}", answer.status, answer.body)
        }
        Err(err) => format!("POST {host}/admin/load failed: {err}"),
    };
    // A host started with an admin token (Silk's) refuses /admin/load. If its
    // unscoped /v1/models already lists the exact model and width, the
    // unscoped endpoint is the same view.
    if let Ok(answer) = http::get(&format!("{host}/v1/models"), ADMIN_TIMEOUT) {
        if answer.status == 200 {
            if let Ok(value) = answer.json() {
                let matches = value.get("data").and_then(Value::as_array).into_iter().flatten().any(|row| {
                    row.get("engine").and_then(Value::as_str) == Some("embroider")
                        && row.get("id").and_then(Value::as_str) == Some(model_id)
                        && dim.is_none_or(|dim| row.get("dim").and_then(Value::as_i64) == Some(dim))
                });
                if matches {
                    let endpoint = host_endpoint(&host);
                    cache().lock().unwrap_or_else(|err| err.into_inner()).insert(key, endpoint.clone());
                    return Ok(endpoint);
                }
            }
        }
    }
    Err(format!(
        "embroider at {host} cannot serve {model_id}{}: {admin_detail}. \
         Start embroider without an admin token, or load {model_id} on it first.",
        dim.map(|dim| format!(" at {dim} dims")).unwrap_or_default()
    ))
}

fn host_endpoint(host: &str) -> String {
    let host = host.trim_end_matches('/');
    if host.ends_with("/v1") {
        host.to_string()
    } else {
        format!("{host}/v1")
    }
}

/// Configure one graph's settings to send its text, image and rerank lanes
/// through their scoped embroider endpoints. The returned settings pass
/// OKFgraph's own validation; the base settings object is not mutated, so
/// another graph can select different endpoints or models.
pub fn apply_settings(base: &Settings, text: &str, image: &str, rerank: &str) -> Result<Settings, String> {
    HttpBackend::new(HttpEndpoint::new(text))
        .with_image(HttpEndpoint::new(image))
        .with_rerank(HttpEndpoint::new(rerank))
        .apply(base)
        .map_err(|err| format!("graph settings refused: {}", err.message))
}

type ViewCache = Mutex<HashMap<(String, String, Option<i64>), String>>;

fn cache() -> &'static ViewCache {
    static CACHE: OnceLock<ViewCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Where the embroider binary is, in order: `BROCART_EMBROIDER`, the installed
/// plugin set (`~/.weave/plugins/opticswolf/embroider/bin/embroider`), next to
/// this binary, then `PATH`.
pub fn find_binary() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "embroider.exe" } else { "embroider" };
    if let Some(raw) = std::env::var_os(EMBROIDER_BIN_ENV).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(raw);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(home) = home_dir() {
        let installed = installed_binary_path(&home);
        if installed.is_file() {
            return Some(installed);
        }
    }
    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let beside = dir.join(exe);
            if beside.is_file() {
                return Some(beside);
            }
        }
    }
    find_on_path(exe)
}

fn find_on_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

fn missing_host_message() -> String {
    format!(
        "embroider is not running and no embroider binary was found. Install the {EMBROIDER_PLUGIN} \
         plugin, put `embroider` on PATH or beside brocart, or set {EMBROIDER_BIN_ENV} to its path."
    )
}

/// The plugin install directory searched by the binary lookup (exposed for
/// tests and documentation).
pub fn installed_binary_path(home: &Path) -> PathBuf {
    let exe = if cfg!(windows) { "embroider.exe" } else { "embroider" };
    home.join(".weave").join("plugins").join("opticswolf").join("embroider").join("bin").join(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_endpoint_normalises_v1() {
        assert_eq!(host_endpoint("http://127.0.0.1:1"), "http://127.0.0.1:1/v1");
        assert_eq!(host_endpoint("http://127.0.0.1:1/"), "http://127.0.0.1:1/v1");
        assert_eq!(host_endpoint("http://127.0.0.1:1/v1"), "http://127.0.0.1:1/v1");
    }

    #[test]
    fn apply_settings_selects_the_http_lanes_per_graph() {
        let base = Settings::default();
        let configured = apply_settings(
            &base,
            "http://127.0.0.1:9/views/text/v1",
            "http://127.0.0.1:9/views/image/v1",
            "http://127.0.0.1:9/views/rerank/v1",
        )
        .unwrap();
        assert_eq!(configured.backend, "external");
        assert_eq!(configured.endpoint_url, "http://127.0.0.1:9/views/text/v1");
        assert_eq!(configured.embed_identity, "auto");
        assert_eq!(configured.image_backend, "external");
        assert_eq!(configured.image_endpoint_url, "http://127.0.0.1:9/views/image/v1");
        assert_eq!(configured.rerank_backend, "external");
        assert_eq!(configured.rerank_endpoint_url, "http://127.0.0.1:9/views/rerank/v1");
        assert_eq!(base.backend, "embroider", "the base settings are not mutated");
        let err = apply_settings(&base, "not-a-url", "not-a-url", "not-a-url").unwrap_err();
        assert!(err.contains("endpoint_url"), "{err}");
    }

    #[test]
    fn missing_host_message_names_embroider_and_the_env() {
        let message = missing_host_message();
        assert!(message.contains(EMBROIDER_PLUGIN), "{message}");
        assert!(message.contains(EMBROIDER_BIN_ENV), "{message}");
    }
}
