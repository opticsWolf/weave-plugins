//! Link-time contract with Ladybug (`lbug`): the prebuilt engine matches the
//! crate, and on Unix the binary exports the symbols its extensions need.

use std::path::PathBuf;

fn workspace_file(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

#[test]
fn prebuilt_engine_pin_matches_the_locked_lbug_crate() {
    let lock = workspace_file("Cargo.lock");
    let mut lines = lock.lines();
    lines.find(|line| *line == "name = \"lbug\"").expect("lbug in Cargo.lock");
    let locked = lines
        .next()
        .and_then(|line| line.strip_prefix("version = \""))
        .and_then(|line| line.strip_suffix('"'))
        .expect("lbug version in Cargo.lock");

    let config = workspace_file(".cargo/config.toml");
    let pin = config
        .lines()
        .find(|line| line.starts_with("LBUG_VERSION"))
        .expect(".cargo/config.toml pins LBUG_VERSION");
    assert!(
        pin.contains(&format!("\"{locked}\"")),
        "Cargo.lock has lbug {locked}, but .cargo/config.toml has: {pin}"
    );
}

/// Without `build.rs`'s export flag the vector extension cannot be loaded and
/// every graph open fails.
#[cfg(unix)]
#[test]
fn binary_exports_engine_symbols_for_extensions() {
    let binary = env!("CARGO_BIN_EXE_brocart");
    let args: &[&str] = if cfg!(target_os = "macos") { &["-gU"] } else { &["-D", "--defined-only"] };
    let output = std::process::Command::new("nm").args(args).arg(binary).output().expect("run nm");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let symbols = String::from_utf8_lossy(&output.stdout);
    assert!(
        symbols.contains("_ZTIN4lbug7catalog12IndexAuxInfoE"),
        "{binary} does not export lbug's typeinfo symbols"
    );
}
