// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! What the plugins' tests share (the `test-support` feature).

use std::path::{Path, PathBuf};
use std::process::Command;

const STUB: &str = r#"
use std::ffi::{c_char, c_void};
#[repr(C)]
pub struct Base {
    get_api: extern "system" fn(u32) -> *const c_void,
    get_version_string: extern "system" fn() -> *const c_char,
}
extern "system" fn get_api(_: u32) -> *const c_void { std::ptr::null() }
extern "system" fn version() -> *const c_char { c"@VERSION@".as_ptr() }
static BASE: Base = Base { get_api, get_version_string: version };
#[no_mangle]
pub extern "system" fn OrtGetApiBase() -> *const Base { &BASE }
"#;

/// Build a library in *dir* that says it is ONNX Runtime *version* and can do
/// nothing else, under this platform's name for the real one.
pub fn stub_onnx_runtime(dir: &Path, version: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("stub folder");
    let source = dir.join("stub.rs");
    std::fs::write(&source, STUB.replace("@VERSION@", version)).expect("stub source");
    let library = dir.join(crate::ort::platform_library_name());
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let built = Command::new(rustc)
        .args(["--edition", "2021", "--crate-type", "cdylib", "--crate-name", "onnxruntime", "-o"])
        .arg(&library)
        .arg(&source)
        .output()
        .expect("cannot run rustc");
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    library
}
