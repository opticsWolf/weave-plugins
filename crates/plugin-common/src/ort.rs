// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a plugin finds its ONNX Runtime dynamic library.
//!
//! The plugin archive ships the library beside the binary (or in `lib/` under
//! that directory). The lookup order is explicit:
//!
//! 1. `ORT_DYLIB_PATH`, when set and non-empty (bobine's supervisor points it
//!    at embroider's install directory);
//! 2. the binary's own directory;
//! 3. `<binary dir>/lib/`.
//!
//! When none of those names a library the caller keeps embroider's default
//! search (the process environment's `PATH`/pip layout) rather than failing.

use std::path::{Path, PathBuf};

/// Environment variable naming an explicit ONNX Runtime library.
pub const ORT_DYLIB_ENV: &str = "ORT_DYLIB_PATH";

/// The library for the current platform from [`find_ort_library_with`]'s
/// environment lookup and *exe_dir*.
pub fn find_ort_library(exe_dir: &Path) -> Option<PathBuf> {
    find_ort_library_with(std::env::var(ORT_DYLIB_ENV).ok().as_deref(), exe_dir)
}

/// Locate the ONNX Runtime library in the explicit lookup order.
///
/// *env* is the value of `ORT_DYLIB_PATH` (`None` when unset); an empty value
/// is treated as unset. Returns `None` when neither the env nor the two
/// bundled directories names a library.
pub fn find_ort_library_with(env: Option<&str>, exe_dir: &Path) -> Option<PathBuf> {
    if let Some(raw) = env.filter(|value| !value.trim().is_empty()) {
        return Some(PathBuf::from(raw));
    }
    for dir in [exe_dir.to_path_buf(), exe_dir.join("lib")] {
        if let Some(found) = library_in_dir(&dir) {
            return Some(found);
        }
    }
    None
}

/// The ONNX Runtime shared library in *dir*, if the platform's name is there.
pub fn library_in_dir(dir: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        let candidate = dir.join("onnxruntime.dll");
        return candidate.is_file().then_some(candidate);
    }
    if cfg!(target_os = "macos") {
        let bare = dir.join("libonnxruntime.dylib");
        if bare.is_file() {
            return Some(bare);
        }
        let mut versioned = versioned_files(dir, "libonnxruntime.", ".dylib");
        sort_newest_first(&mut versioned);
        return versioned.into_iter().next();
    }
    // Linux and other Unix: newest versioned `.so` first, then the bare link,
    // matching embroider's own package lookup.
    let mut versioned = versioned_files(dir, "libonnxruntime.so.", "");
    sort_newest_first(&mut versioned);
    if let Some(found) = versioned.into_iter().next() {
        return Some(found);
    }
    let bare = dir.join("libonnxruntime.so");
    bare.is_file().then_some(bare)
}

/// Numeric version components of an ONNX Runtime library filename
/// (`libonnxruntime.so.1.28.0` -> `[1, 28, 0]`, empty when unversioned).
pub fn library_version(name: &str) -> Vec<u64> {
    let lower = name.to_ascii_lowercase();
    let Some((_, rest)) = lower.split_once("onnxruntime") else {
        return Vec::new();
    };
    let rest = rest.trim_start_matches(['.', '-', '_']);
    let rest = rest.strip_prefix("so.").or_else(|| rest.strip_prefix("dylib.")).unwrap_or(rest);
    let mut out = Vec::new();
    for segment in rest.split(['.', '-', '_']) {
        if segment.is_empty() {
            continue;
        }
        match segment.parse::<u64>() {
            Ok(number) => out.push(number),
            Err(_) => break,
        }
    }
    out
}

/// Sort library paths newest version first (numeric, not lexicographic), with
/// path order breaking ties.
pub fn sort_newest_first(paths: &mut [PathBuf]) {
    paths.sort_by(|left, right| {
        let left_key =
            left.file_name().and_then(|name| name.to_str()).map(library_version).unwrap_or_default();
        let right_key =
            right.file_name().and_then(|name| name.to_str()).map(library_version).unwrap_or_default();
        right_key.cmp(&left_key).then_with(|| left.cmp(right))
    });
}

fn versioned_files(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix) && name.ends_with(suffix))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn platform_library_name() -> &'static str {
        if cfg!(windows) {
            "onnxruntime.dll"
        } else if cfg!(target_os = "macos") {
            "libonnxruntime.dylib"
        } else {
            "libonnxruntime.so"
        }
    }

    #[test]
    fn env_wins_over_bundled_libraries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bundled = dir.path().join(platform_library_name());
        std::fs::write(&bundled, b"stub").expect("write stub");
        let env = dir.path().join("pinned").join("onnxruntime.bin");
        assert_eq!(
            find_ort_library_with(Some(&env.to_string_lossy()), dir.path()),
            Some(env),
            "ORT_DYLIB_PATH is first even when a bundled library exists"
        );
        assert_eq!(
            find_ort_library_with(Some("   "), dir.path()),
            Some(bundled.clone()),
            "an empty env value is unset"
        );
    }

    #[test]
    fn bundled_lookup_checks_the_binary_dir_then_lib() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(find_ort_library_with(None, dir.path()), None, "nothing bundled");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir(&lib_dir).expect("mkdir lib");
        let in_lib = lib_dir.join(platform_library_name());
        std::fs::write(&in_lib, b"stub").expect("write stub");
        assert_eq!(find_ort_library_with(None, dir.path()), Some(in_lib.clone()));

        let beside = dir.path().join(platform_library_name());
        std::fs::write(&beside, b"stub").expect("write stub");
        assert_eq!(
            find_ort_library_with(None, dir.path()),
            Some(beside),
            "the binary's own directory beats lib/"
        );
    }

    #[test]
    fn a_versioned_linux_library_is_found_without_the_bare_symlink() {
        if cfg!(windows) || cfg!(target_os = "macos") {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let versioned = dir.path().join("libonnxruntime.so.1.20.1");
        std::fs::write(&versioned, b"stub").expect("write stub");
        assert_eq!(library_in_dir(dir.path()), Some(versioned));
    }

    #[test]
    fn versioned_libraries_sort_numerically_not_lexicographically() {
        if cfg!(windows) || cfg!(target_os = "macos") {
            return;
        }
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["libonnxruntime.so.1.9.0", "libonnxruntime.so.1.28.0", "libonnxruntime.so.1.20.1"] {
            std::fs::write(dir.path().join(name), b"stub").expect("write stub");
        }
        let newest = dir.path().join("libonnxruntime.so.1.28.0");
        assert_eq!(library_in_dir(dir.path()), Some(newest.clone()));
        assert_eq!(library_version("libonnxruntime.so.1.28.0"), vec![1, 28, 0]);
        assert_eq!(library_version("libonnxruntime.1.9.dylib"), vec![1, 9]);
        assert!(library_version("libonnxruntime.so").is_empty());
    }
}
