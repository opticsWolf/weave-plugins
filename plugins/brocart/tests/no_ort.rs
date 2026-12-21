//! No-ORT proof for Brocart: the plugin's resolved normal dependency tree
//! must not contain `ort`, and its manifests must not ask okfgraph for the
//! in-process `embed`/`vision` features.

use std::path::PathBuf;
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .expect("plugins/brocart -> workspace root")
        .to_path_buf()
}

#[test]
fn brocart_manifest_does_not_ask_for_in_process_embeddings_or_ort() {
    let manifest = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("brocart Cargo.toml");
    assert!(!manifest.contains("ort ="), "brocart must not depend on ort:\n{manifest}");
    assert!(
        !manifest.lines().any(|line| line.trim_start().starts_with("embroider =")),
        "brocart talks to embroider over HTTP and must not link the crate:\n{manifest}"
    );

    let workspace =
        std::fs::read_to_string(workspace_root().join("Cargo.toml")).expect("workspace Cargo.toml");
    let okfgraph_line = workspace
        .lines()
        .find(|line| line.trim_start().starts_with("okfgraph ="))
        .expect("workspace okfgraph dependency");
    assert!(okfgraph_line.contains("default-features = false"), "{okfgraph_line}");
    assert!(!okfgraph_line.contains("\"embed\""), "okfgraph embed feature pulls ort: {okfgraph_line}");
    assert!(!okfgraph_line.contains("\"vision\""), "okfgraph vision feature pulls ort: {okfgraph_line}");
    assert!(!okfgraph_line.contains("ort"), "{okfgraph_line}");
}

#[test]
fn brocart_normal_dependency_tree_contains_no_ort() {
    let root = workspace_root();
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .current_dir(&root)
        .args(["tree", "-p", "brocart-plugin", "-e", "normal", "--prefix", "none", "--offline"])
        .output()
        .expect("run cargo tree");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "cargo tree failed: {}\n{stderr}", output.status);
    let mut offenders = Vec::new();
    let mut saw_okfgraph = false;
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let name = line.split_whitespace().next().unwrap_or("");
        if name == "okfgraph" {
            saw_okfgraph = true;
        }
        if name == "ort" || name.starts_with("ort-") || name.starts_with("ort_") {
            offenders.push(line.to_string());
        }
    }
    assert!(saw_okfgraph, "the tree should include okfgraph:\n{stdout}");
    assert!(offenders.is_empty(), "ort reached brocart's dependency tree: {offenders:?}\n{stdout}");

    // The root lock file names the brocart package but never links ort to it.
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).expect("Cargo.lock");
    let brocart_block = lock
        .split("[[package]]")
        .find(|block| block.contains("name = \"brocart-plugin\""))
        .expect("brocart-plugin in Cargo.lock");
    assert!(!brocart_block.contains("\"ort\""), "brocart-plugin lock deps name ort:\n{brocart_block}");
}
