//! Ladybug (`lbug`, linked statically through okfgraph) loads its `vector` and
//! `fts` extensions at runtime, and on Unix those shared objects resolve the
//! engine's C++ symbols from the host executable. Cargo does not pass a
//! dependency's `rustc-link-arg` on to the final link, so every package that
//! produces a binary has to export them itself; without this every graph open
//! fails with "undefined symbol: _ZTI...lbug...". Windows needs no flag.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => {}
        Ok("macos") => println!("cargo:rustc-link-arg=-Wl,-export_dynamic"),
        _ => println!("cargo:rustc-link-arg=-rdynamic"),
    }
}
