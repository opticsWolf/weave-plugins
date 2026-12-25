// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! ONNX Runtime resolution for bobine (D11).
//!
//! bobine does not ship ONNX Runtime. At start the host resolves the library
//! in this order:
//!
//! 1. `ORT_DYLIB_PATH`, when set;
//! 2. the installed `opticswolf/embroider` plugin directory,
//!    `~/.weave/plugins/opticswolf/embroider/` (the layout Weave's
//!    `weave-plugin` provisioner writes);
//! 3. otherwise it fails with a message naming embroider.
//!
//! It never falls back to a copy bundled with bobine or to a system/pip
//! install: there is one ONNX Runtime library on disk, the one embroider
//! shipped. The resolved path is written back to `ORT_DYLIB_PATH` before
//! `bobine`/`ort` touches the library.

use std::path::{Path, PathBuf};

/// The plugin id whose install directory carries the shared library.
pub const EMBROIDER_PLUGIN: &str = "opticswolf/embroider";

/// Where the resolved library came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrtSource {
    /// `ORT_DYLIB_PATH` was set by the caller.
    Env,
    /// Found in the installed `opticswolf/embroider` plugin directory.
    Embroider,
}

impl OrtSource {
    pub fn as_str(self) -> &'static str {
        match self {
            OrtSource::Env => "env",
            OrtSource::Embroider => "embroider",
        }
    }
}

/// The library this process will load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedOrt {
    pub dylib: PathBuf,
    pub source: OrtSource,
    /// The version the library says it is, checked against what `ort` needs.
    pub version: String,
}

/// Resolve ONNX Runtime and point `ORT_DYLIB_PATH` at it.
///
/// Must run before the first converter is created (and before anything in
/// `bobine` probes ort).
pub fn resolve() -> Result<ResolvedOrt, String> {
    if let Some(raw) = std::env::var_os("ORT_DYLIB_PATH").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(raw);
        if !path.is_file() {
            return Err(format!("ORT_DYLIB_PATH points at '{}', which is not a file", path.display()));
        }
        let version = plugin_common::ort::check_library(&path).map_err(|why| {
            format!("ONNX Runtime cannot be used: {why}. ORT_DYLIB_PATH names it: correct or remove that.")
        })?;
        point_ort_at(&path);
        return Ok(ResolvedOrt { dylib: path, source: OrtSource::Env, version });
    }
    let install = embroider_install_dir().ok_or_else(|| missing_message(None))?;
    let dylib = find_library_in(&install).ok_or_else(|| missing_message(Some(&install)))?;
    let version = plugin_common::ort::check_library(&dylib).map_err(|why| {
        format!("ONNX Runtime cannot be used: {why}. Update or reinstall the {EMBROIDER_PLUGIN} plugin.")
    })?;
    point_ort_at(&dylib);
    Ok(ResolvedOrt { dylib, source: OrtSource::Embroider, version })
}

fn point_ort_at(path: &Path) {
    // SAFETY: process-start configuration, before the first ort call. Edition
    // 2021 keeps `set_var` safe; later editions would need an `unsafe` block.
    std::env::set_var("ORT_DYLIB_PATH", path);
}

/// The `opticswolf/embroider` install directory: `$WEAVE_USER_PLUGIN_DIR`
/// when set, otherwise `<home>/.weave/plugins`, plus `opticswolf/embroider`
/// (the layout Weave's `weave-plugin` provisioner writes).
pub fn embroider_install_dir() -> Option<PathBuf> {
    plugin_common::user_plugin_dir(EMBROIDER_PLUGIN)
}

/// Find the ONNX Runtime shared library anywhere under *install*.
///
/// The release archive layout is not fixed yet beyond "carries the shared
/// library", so the search is bounded (four levels) and accepts the root,
/// `bin/`, `lib/`, or a `capi/` layout. Deterministic: shallower paths win,
/// then path order.
pub fn find_library_in(install: &Path) -> Option<PathBuf> {
    let mut found = Vec::new();
    walk(install, 0, &mut found);
    found.sort_by(|a, b| {
        let version = |path: &Path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(plugin_common::ort::library_version)
                .unwrap_or_default()
        };
        depth(a).cmp(&depth(b)).then_with(|| version(b).cmp(&version(a))).then_with(|| a.cmp(b))
    });
    found.into_iter().next()
}

fn depth(path: &Path) -> usize {
    path.components().count()
}

fn walk(dir: &Path, level: usize, out: &mut Vec<PathBuf>) {
    if level > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(&path, level + 1, out);
        } else if kind.is_file()
            && path.file_name().and_then(|name| name.to_str()).is_some_and(is_library_name)
        {
            out.push(path);
        }
    }
}

/// Whether *name* is an ONNX Runtime shared library on this platform.
pub fn is_library_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if cfg!(windows) {
        lower == "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        lower == "libonnxruntime.dylib" || (lower.starts_with("libonnxruntime.") && lower.ends_with(".dylib"))
    } else {
        lower == "libonnxruntime.so" || lower.starts_with("libonnxruntime.so.")
    }
}

pub use plugin_common::ort::platform_library_name;

fn missing_message(install: Option<&Path>) -> String {
    match install {
        Some(dir) => format!(
            "ONNX Runtime not found: ORT_DYLIB_PATH is unset and the {EMBROIDER_PLUGIN} plugin \
             directory '{}' has no ONNX Runtime library ({}). Install the {EMBROIDER_PLUGIN} \
             plugin (bobine requires it, D11) or point ORT_DYLIB_PATH at its library.",
            dir.display(),
            platform_library_name()
        ),
        None => format!(
            "ONNX Runtime not found: ORT_DYLIB_PATH is unset and there is no home directory to \
             find the {EMBROIDER_PLUGIN} plugin. Install the {EMBROIDER_PLUGIN} plugin \
             (bobine requires it, D11) or point ORT_DYLIB_PATH at its library."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_names_follow_the_platform() {
        assert!(is_library_name(platform_library_name()));
        assert!(!is_library_name("readme.txt"));
        if cfg!(windows) {
            assert!(is_library_name("ONNXRUNTIME.DLL"));
            assert!(!is_library_name("libonnxruntime.so"));
        } else if cfg!(target_os = "macos") {
            assert!(is_library_name("libonnxruntime.1.23.dylib"));
        } else {
            assert!(is_library_name("libonnxruntime.so.1.23.2"));
        }
    }

    #[test]
    fn finds_the_library_in_the_installed_plugin_tree() {
        let root = tempfile::tempdir().unwrap();
        let capi = root.path().join("bin");
        std::fs::create_dir_all(&capi).unwrap();
        let library = capi.join(platform_library_name());
        std::fs::write(&library, b"not a real library").unwrap();
        assert_eq!(find_library_in(root.path()), Some(library));
    }

    #[test]
    fn versioned_libraries_sort_numerically_within_the_same_depth() {
        if cfg!(windows) || cfg!(target_os = "macos") {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["libonnxruntime.so.1.9.0", "libonnxruntime.so.1.28.0", "libonnxruntime.so.1.20.1"] {
            std::fs::write(bin.join(name), b"stub").unwrap();
        }
        assert_eq!(find_library_in(root.path()), Some(bin.join("libonnxruntime.so.1.28.0")));
    }

    #[test]
    fn missing_library_names_embroider() {
        let message = missing_message(Some(Path::new("/tmp/embroider")));
        assert!(message.contains("opticswolf/embroider"), "{message}");
        assert!(message.contains("/tmp/embroider"), "{message}");
    }
}
