// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Optional embeddings over `embroider`'s HTTP lane (D11, D13, §10.5).
//!
//! Craie links no ONNX Runtime. When an `embroider` host is running (found
//! through its discovery record in the shared state directory, or named by
//! `CRAIE_EMBROIDER_URL`), a project opens with CodeRadar's HTTP embedding
//! lane pointed at it: `[embedding] endpoint_url`. When none is running the
//! project opens exactly as the CLI would, and keyword search, the graph
//! reports and the mutations all work; only semantic ranking needs vectors.
//!
//! The lane is set through an overlay config: the root's `.coderadar.toml`
//! (when present) with `endpoint_url` added, written to Craie's state
//! directory and passed as [`ProjectConfig::config_file`]. A root whose own
//! config already names an `endpoint_url` keeps it untouched. Craie never
//! starts embroider itself: it is optional for this plugin, and models load
//! on embroider's first request (open admin routes on loopback, D13).

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use coderadar::api::{Project, ProjectConfig};
use core_indexer::graph::GraphConfig;
use plugin_common::discovery;

use crate::registry::Opened;

/// Discovery record name of the shared inference host.
pub const EMBROIDER_SERVICE: &str = "embroider";

/// Names an embroider base URL directly (skips discovery), or `off` to
/// disable the lane.
pub const EMBROIDER_URL_ENV: &str = "CRAIE_EMBROIDER_URL";

/// The base URL of a running embroider host, if any.
pub fn embroider_url() -> Option<String> {
    if let Some(raw) = std::env::var_os(EMBROIDER_URL_ENV) {
        let text = raw.to_string_lossy().trim().to_string();
        if text.eq_ignore_ascii_case("off") || text.eq_ignore_ascii_case("none") {
            return None;
        }
        if !text.is_empty() {
            return Some(text.trim_end_matches('/').to_string());
        }
    }
    discovery::find_running(EMBROIDER_SERVICE).map(|record| record.url.trim_end_matches('/').to_string())
}

/// The `/v1` endpoint CodeRadar's HTTP lane posts `/embeddings` under.
pub fn endpoint_for(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

/// The endpoint each root's overlay config added when it was last opened, by
/// [`core_indexer::engine::root_key`]. Roots opened without an overlay have no
/// entry.
static OVERLAID: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

fn remember_overlay(root: &Path, endpoint: Option<&str>) {
    let mut overlaid = OVERLAID.lock().unwrap_or_else(|e| e.into_inner());
    let key = core_indexer::engine::root_key(root);
    match endpoint {
        Some(endpoint) => overlaid.insert(key, endpoint.to_string()),
        None => overlaid.remove(&key),
    };
}

/// The name of a project's settings file.
const CONFIG_NAME: &str = ".coderadar.toml";

/// The settings file that decides for *root*: its own `.coderadar.toml`, or,
/// in a linked Git worktree without one, the file at the same place in the
/// main checkout. The file is often not in Git, and a new worktree would
/// otherwise start without the project's settings.
pub fn config_file_of(root: &Path) -> PathBuf {
    let own = root.join(CONFIG_NAME);
    if own.exists() {
        return own;
    }
    main_checkout_of(root).map(|main| main.join(CONFIG_NAME)).filter(|file| file.is_file()).unwrap_or(own)
}

/// The folder of the main checkout that matches *root*, when *root* lies in a
/// linked worktree. Git's own links are read in both directions, so a stray
/// `.git` file cannot borrow another repository's settings.
fn main_checkout_of(root: &Path) -> Option<PathBuf> {
    let root = std::fs::canonicalize(root).ok()?;
    let top = root.ancestors().find(|folder| folder.join(".git").exists())?;
    let link = top.join(".git");
    let text = std::fs::read_to_string(&link).ok()?;
    let git_dir = std::fs::canonicalize(top.join(text.strip_prefix("gitdir:")?.trim())).ok()?;
    let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common = std::fs::canonicalize(git_dir.join(common.trim())).ok()?;
    let back = std::fs::read_to_string(git_dir.join("gitdir")).ok()?;
    let back = std::fs::canonicalize(git_dir.join(back.trim())).ok()?;
    if git_dir.parent() != Some(common.join("worktrees").as_path())
        || back != std::fs::canonicalize(&link).ok()?
        || common.file_name()? != ".git"
    {
        return None;
    }
    Some(common.parent()?.join(root.strip_prefix(top).ok()?))
}

/// The configuration *root*'s project runs with, read now, and its cache
/// fingerprint: [`config_file_of`] plus the endpoint its overlay added. The
/// fingerprint has to match the open project's, or the two would keep
/// replacing each other's `.coderadar/cache/graph.bin`.
///
/// A config that does not parse is an error here, not CodeRadar's defaults:
/// a policy check must not pass because its rules could not be read.
pub fn effective_config(root: &Path) -> Result<(Arc<GraphConfig>, [u8; 32]), String> {
    let loaded = core_indexer::config_activation::load_file_config(&config_file_of(root))?;
    if let Some(error) = loaded.error {
        return Err(format!("InvalidRequest: {error}"));
    }
    let overlay = OVERLAID
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&core_indexer::engine::root_key(root))
        .cloned();
    let (Some(endpoint), None) = (overlay, &loaded.config.embedding.endpoint_url) else {
        return Ok((loaded.config, loaded.fingerprint));
    };
    let mut config = GraphConfig::clone(&loaded.config);
    config.embedding.endpoint_url = Some(endpoint);
    let json = core_indexer::config_activation::json_for_config(&config);
    Ok((Arc::new(config), core_indexer::cache::config_fingerprint_for(&json)))
}

/// Open *root*, with the embroider lane when a host is running.
pub fn open_project(root: &Path) -> Result<Opened, String> {
    let overlay = match embroider_url() {
        Some(base) => overlay_config(root, &endpoint_for(&base))?,
        None => None,
    };
    remember_overlay(root, overlay.as_ref().map(|(_, endpoint)| endpoint.as_str()));
    let (config_file, endpoint) = match overlay {
        Some((file, endpoint)) => (Some(file), Some(endpoint)),
        None => {
            // CodeRadar finds the root's own file itself.
            let file = config_file_of(root);
            let borrowed = file != root.join(CONFIG_NAME);
            (borrowed.then_some(file), configured_endpoint(root))
        }
    };
    let config = ProjectConfig { config_file, ..ProjectConfig::default() };
    let project = Project::open(root, config)?;
    Ok(Opened { project, embedding_endpoint: endpoint })
}

fn read_root_config(root: &Path) -> Result<toml::Table, String> {
    let path = config_file_of(root);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            text.parse::<toml::Table>().map_err(|err| format!("InvalidRequest: {}: {err}", path.display()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(err) => Err(format!("EngineError: {}: {err}", path.display())),
    }
}

fn table_endpoint(table: &toml::Table) -> Option<String> {
    table
        .get("embedding")
        .and_then(toml::Value::as_table)
        .and_then(|embedding| embedding.get("endpoint_url"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
}

/// The endpoint the root's own config names, if any.
fn configured_endpoint(root: &Path) -> Option<String> {
    read_root_config(root).ok().as_ref().and_then(table_endpoint)
}

/// Write the overlay config for *root* pointing its embedding lane at
/// *endpoint*. `None` when the root already configures an endpoint (or its
/// config does not parse: CodeRadar then reports that error itself).
pub fn overlay_config(root: &Path, endpoint: &str) -> Result<Option<(PathBuf, String)>, String> {
    overlay_config_in(&discovery::state_dir().join("craie").join("config"), root, endpoint)
}

/// [`overlay_config`] writing into an explicit directory.
pub fn overlay_config_in(
    dir: &Path,
    root: &Path,
    endpoint: &str,
) -> Result<Option<(PathBuf, String)>, String> {
    let Ok(mut table) = read_root_config(root) else {
        return Ok(None);
    };
    if table_endpoint(&table).is_some() {
        return Ok(None);
    }
    let embedding = table.entry("embedding").or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let Some(embedding) = embedding.as_table_mut() else {
        return Ok(None);
    };
    embedding.insert("endpoint_url".to_string(), toml::Value::String(endpoint.to_string()));
    let text = toml::to_string(&table).map_err(|err| format!("EngineError: overlay config: {err}"))?;
    std::fs::create_dir_all(dir).map_err(|err| format!("EngineError: {}: {err}", dir.display()))?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    core_indexer::engine::root_key(root).hash(&mut hasher);
    let file = dir.join(format!("{:016x}.toml", hasher.finish()));
    let header = format!(
        "# Written by craie: {} with embroider's HTTP embedding lane.\n",
        config_file_of(root).display()
    );
    write_atomic(&file, format!("{header}{text}").as_bytes())?;
    Ok(Some((file, endpoint.to_string())))
}

/// Write *bytes* to a unique sibling temp file and rename it into place so
/// concurrent `craie` processes never observe a partially written config file.
fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let stem = target.file_name().and_then(|n| n.to_str()).unwrap_or("config.toml");
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{stem}.{pid}.{seq}.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|err| format!("EngineError: {}: {err}", tmp.display()))?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("EngineError: {}: {err}", tmp.display()));
    }
    drop(file);
    if let Err(err) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("EngineError: {} -> {}: {err}", tmp.display(), target.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_appends_v1_once() {
        assert_eq!(endpoint_for("http://127.0.0.1:5000"), "http://127.0.0.1:5000/v1");
        assert_eq!(endpoint_for("http://127.0.0.1:5000/"), "http://127.0.0.1:5000/v1");
        assert_eq!(endpoint_for("http://127.0.0.1:5000/v1"), "http://127.0.0.1:5000/v1");
    }

    #[test]
    fn overlay_keeps_the_root_config_and_adds_the_endpoint() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join(".coderadar.toml"),
            "[embedding]\nmodel = \"x/y\"\n[project]\nname = \"p\"\n",
        )
        .unwrap();
        let (file, endpoint) =
            overlay_config_in(&root.path().join("state"), root.path(), "http://127.0.0.1:9/v1")
                .unwrap()
                .expect("overlay");
        assert_eq!(endpoint, "http://127.0.0.1:9/v1");
        let table: toml::Table = std::fs::read_to_string(&file).unwrap().parse().unwrap();
        assert_eq!(table["embedding"]["endpoint_url"].as_str(), Some("http://127.0.0.1:9/v1"));
        assert_eq!(table["embedding"]["model"].as_str(), Some("x/y"));
        assert_eq!(table["project"]["name"].as_str(), Some("p"));
    }

    #[test]
    fn a_root_that_names_its_own_endpoint_is_left_alone() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join(".coderadar.toml"),
            "[embedding]\nendpoint_url = \"http://elsewhere/v1\"\n",
        )
        .unwrap();
        assert!(overlay_config_in(&root.path().join("state"), root.path(), "http://127.0.0.1:9/v1")
            .unwrap()
            .is_none());
        assert_eq!(configured_endpoint(root.path()).as_deref(), Some("http://elsewhere/v1"));
    }

    #[test]
    fn effective_config_matches_the_open_engine_with_and_without_an_overlay() {
        use core_indexer::engine::Engine;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(".coderadar.toml"), "[pr.check]\nmode = \"fail\"\n").unwrap();

        let engine = Engine::open(root, None, false).unwrap();
        let (config, fingerprint) = effective_config(root).unwrap();
        assert_eq!(fingerprint, engine.config_fingerprint());
        assert_eq!(config.pr.check.mode, "fail");

        let (file, endpoint) =
            overlay_config_in(&root.join("state"), root, "http://127.0.0.1:9/v1").unwrap().expect("overlay");
        remember_overlay(root, Some(&endpoint));
        let overlaid = Engine::open(root, Some(&file), false).unwrap();
        assert_ne!(overlaid.config_fingerprint(), engine.config_fingerprint());
        let (config, fingerprint) = effective_config(root).unwrap();
        assert_eq!(fingerprint, overlaid.config_fingerprint());
        assert_eq!(config.pr.check.mode, "fail");
        remember_overlay(root, None);
    }

    #[test]
    fn effective_config_refuses_a_config_that_does_not_parse() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".coderadar.toml"), "[pr.check\n").unwrap();
        let err = effective_config(dir.path()).unwrap_err();
        assert!(err.starts_with("InvalidRequest:"), "{err}");
    }

    #[test]
    fn concurrent_overlay_writes_are_atomic_and_leave_no_temp_files() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        std::fs::write(root.path().join(".coderadar.toml"), "[project]\nname = \"concurrent\"\n").unwrap();

        let mut threads = Vec::new();
        for i in 0..6 {
            let root_path = root.path().to_path_buf();
            let state_dir = state.clone();
            threads.push(std::thread::spawn(move || {
                let endpoint = format!("http://127.0.0.1:{}/v1", 5000 + i);
                for _ in 0..8 {
                    let (file, got) =
                        overlay_config_in(&state_dir, &root_path, &endpoint).unwrap().expect("overlay");
                    assert_eq!(got, endpoint);
                    let content = std::fs::read_to_string(&file).unwrap();
                    let table: toml::Table = content.parse().expect("valid TOML");
                    assert!(table["embedding"]["endpoint_url"].as_str().is_some());
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        let leftovers: Vec<_> = std::fs::read_dir(&state)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }
}
