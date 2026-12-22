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

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use coderadar::api::{Project, ProjectConfig};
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

/// Open *root*, with the embroider lane when a host is running.
pub fn open_project(root: &Path) -> Result<Opened, String> {
    let (config, endpoint) = match embroider_url() {
        Some(base) => match overlay_config(root, &endpoint_for(&base))? {
            Some((file, endpoint)) => {
                (ProjectConfig { config_file: Some(file), ..ProjectConfig::default() }, Some(endpoint))
            }
            None => (ProjectConfig::default(), configured_endpoint(root)),
        },
        None => (ProjectConfig::default(), configured_endpoint(root)),
    };
    let project = Project::open(root, config)?;
    Ok(Opened { project, embedding_endpoint: endpoint })
}

fn read_root_config(root: &Path) -> Result<toml::Table, String> {
    let path = root.join(".coderadar.toml");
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
        "# Written by craie: {}/.coderadar.toml with embroider's HTTP embedding lane.\n",
        root.display()
    );
    std::fs::write(&file, format!("{header}{text}"))
        .map_err(|err| format!("EngineError: {}: {err}", file.display()))?;
    Ok(Some((file, endpoint.to_string())))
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
}
