// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a plugin finds its ONNX Runtime dynamic library.
//!
//! The plugin archive ships the library beside the binary (or in `lib/` under
//! that directory). The lookup order is explicit:
//!
//! 1. `ORT_DYLIB_PATH`, when set and non-empty;
//! 2. the binary's own directory, then `<binary dir>/lib/`;
//! 3. the plugin's install directory: Weave starts a copy of the binary from
//!    another folder, so its own directory need not be where it is installed.
//!
//! There is no fallback to the system's search. That finds whatever library
//! has the name: Windows 11 has ONNX Runtime 1.17 in `System32`. For the same
//! reason a library is asked for its version ([`check_library`]) before `ort`
//! loads it.

use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};

/// The oldest ONNX Runtime 1.x the release archives ship and this check
/// accepts (`.github/workflows/release.yml`). `ort 2.0.0-rc.13` accepts 1.27+
/// (`ort::MINOR_VERSION` is 27, which `embroider 0.17.2` checks), so this
/// check is stricter and every library it accepts also passes `embroider`.
pub const MIN_MINOR: u32 = 28;

/// Environment variable naming an explicit ONNX Runtime library.
pub const ORT_DYLIB_ENV: &str = "ORT_DYLIB_PATH";

/// The start of `OrtApiBase`, ONNX Runtime's one exported entry point.
#[repr(C)]
struct OrtApiBase {
    get_api: unsafe extern "system" fn(u32) -> *const c_void,
    get_version_string: unsafe extern "system" fn() -> *const c_char,
}

/// The version of the ONNX Runtime library at *path*, when `ort` can use it.
/// Otherwise what is wrong with it, for the person to read.
///
/// The library stays loaded: `ort` is about to load the same file.
pub fn check_library(path: &Path) -> Result<String, String> {
    let shown = path.display();
    if !path.is_file() {
        return Err(format!("'{shown}' is not a file"));
    }
    // SAFETY: loads the library this process is about to use, and calls the
    // entry point ONNX Runtime has kept stable since 1.0.
    let version = unsafe {
        let library =
            libloading::Library::new(path).map_err(|err| format!("'{shown}' cannot be loaded: {err}"))?;
        let base = {
            let entry: libloading::Symbol<unsafe extern "system" fn() -> *const OrtApiBase> = library
                .get(b"OrtGetApiBase")
                .map_err(|_| format!("'{shown}' is not an ONNX Runtime library"))?;
            entry()
        };
        if base.is_null() {
            return Err(format!("'{shown}' gives no ONNX Runtime API"));
        }
        let version = CStr::from_ptr(((*base).get_version_string)()).to_string_lossy().into_owned();
        std::mem::forget(library);
        version
    };
    let mut parts = version.split('.').map(|part| part.parse::<u32>().unwrap_or(0));
    if parts.next() == Some(1) && parts.next().is_some_and(|minor| minor >= MIN_MINOR) {
        Ok(version)
    } else {
        Err(format!("'{shown}' is ONNX Runtime {version}, but 1.{MIN_MINOR} or newer is needed"))
    }
}

/// The library filename for this platform.
pub fn platform_library_name() -> &'static str {
    if cfg!(windows) {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    }
}

/// Locate the library as [`find_ort_library_with`], then in the plugin's
/// *installs* (`bin/`, `lib/` and the folder itself).
pub fn find_shipped_library(env: Option<&str>, exe_dir: &Path, installs: &[PathBuf]) -> Option<PathBuf> {
    find_ort_library_with(env, exe_dir).or_else(|| {
        let mut dirs = installs.iter().flat_map(|dir| [dir.join("bin"), dir.join("lib"), dir.clone()]);
        dirs.find_map(|dir| library_in_dir(&dir))
    })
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
    use crate::test_support::stub_onnx_runtime;

    #[test]
    fn a_library_is_refused_when_it_is_too_old_or_no_onnx_runtime() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usable = stub_onnx_runtime(&dir.path().join("a"), "1.28.0");
        assert_eq!(check_library(&usable).as_deref(), Ok("1.28.0"));
        let newer = stub_onnx_runtime(&dir.path().join("b"), "1.31.2");
        assert_eq!(check_library(&newer).as_deref(), Ok("1.31.2"));

        let old = stub_onnx_runtime(&dir.path().join("c"), "1.17.1");
        let error = check_library(&old).unwrap_err();
        assert!(error.contains("1.17.1") && error.contains("1.28 or newer"), "{error}");
        assert!(error.contains(&old.display().to_string()), "it names the file: {error}");

        let text = dir.path().join("text");
        std::fs::write(&text, "not a library").unwrap();
        assert!(check_library(&text).unwrap_err().contains("cannot be loaded"));
        assert!(check_library(&dir.path().join("gone")).unwrap_err().contains("not a file"));
    }

    #[test]
    fn the_install_directory_is_searched_after_the_binarys_own() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (exe, install) = (dir.path().join("copy"), dir.path().join("installed"));
        for folder in [exe.clone(), install.join("bin")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let installs = [dir.path().join("absent"), install.clone()];
        assert_eq!(find_shipped_library(None, &exe, &installs), None);
        let shipped = install.join("bin").join(platform_library_name());
        std::fs::write(&shipped, "x").unwrap();
        assert_eq!(find_shipped_library(None, &exe, &installs), Some(shipped));
        let own = exe.join(platform_library_name());
        std::fs::write(&own, "x").unwrap();
        assert_eq!(find_shipped_library(None, &exe, &installs), Some(own));
        assert_eq!(find_shipped_library(Some("named"), &exe, &installs), Some("named".into()));
    }

    #[test]
    fn the_release_ships_the_version_the_check_asks_for() {
        let release = include_str!("../../../.github/workflows/release.yml");
        assert!(release.contains(&format!("releases/download/v1.{MIN_MINOR}.")), "bump both together");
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
