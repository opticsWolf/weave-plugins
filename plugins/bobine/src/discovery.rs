// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The standalone discovery file: `<state_dir>/weave-plugins/bobine.json`.
//!
//! `{ "url": "http://127.0.0.1:<port>", "pid": <pid>, "version": "<plugin>" }`
//! is written atomically after the listener is bound and removed when the host
//! exits cleanly.
//!
//! TODO(M4a): move to plugin-common once the embroider branch's shared
//! discovery helper lands; this is the bobine-local copy.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;

/// The state root: `WEAVE_STATE_DIR` when set, else `~/.weave`.
pub fn state_dir() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("WEAVE_STATE_DIR").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(raw));
    }
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))?;
    Some(PathBuf::from(home).join(".weave"))
}

/// `<state_dir>/weave-plugins/bobine.json`.
pub fn record_path(state_dir: &Path) -> PathBuf {
    state_dir.join("weave-plugins").join("bobine.json")
}

/// Owns the published record: drops remove the file on a clean exit.
pub struct Discovery {
    path: PathBuf,
}

impl Discovery {
    /// Publish `{url, pid, version}` at *state_dir*, atomically.
    pub fn write(state_dir: &Path, url: &str, pid: u32, version: &str) -> Result<Discovery, String> {
        let path = record_path(state_dir);
        let parent = path.parent().ok_or_else(|| format!("invalid discovery path {}", path.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
        let body = format!("{}\n", json!({"url": url, "pid": pid, "version": version}));
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let temp = parent.join(format!(
            ".bobine-{}-{}.json.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&temp, body).map_err(|err| format!("cannot write {}: {err}", temp.display()))?;
        if std::fs::rename(&temp, &path).is_err() {
            // Windows refuses to rename over an existing file.
            let _ = std::fs::remove_file(&path);
            if let Err(err) = std::fs::rename(&temp, &path) {
                let _ = std::fs::remove_file(&temp);
                return Err(format!("cannot publish {}: {err}", path.display()));
            }
        }
        Ok(Discovery { path })
    }

    /// Remove the record now (idempotent; `Drop` does the same).
    pub fn remove(mut self) {
        let _ = std::fs::remove_file(&self.path);
        self.path = PathBuf::new();
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_lives_under_weave_plugins_and_is_removed_on_drop() {
        let root = tempfile::tempdir().unwrap();
        let guard = Discovery::write(root.path(), "http://127.0.0.1:1234", 42, "0.1.0").unwrap();
        let path = record_path(root.path());
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value, json!({"url": "http://127.0.0.1:1234", "pid": 42, "version": "0.1.0"}));
        guard.remove();
        assert!(!path.exists(), "the discovery record is removed on clean exit");
    }
}
