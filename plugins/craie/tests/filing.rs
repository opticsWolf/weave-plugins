// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub filing: a dry run by default, refused without the project's opt-in,
//! and posted through a stand-in `gh`.
//!
//! The real `gh` is out of reach: every call with `dry_run: false` goes to a
//! `craie` child process whose whole `PATH` is the stand-in's directory.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::{git, git_available, registry, Fixture, NodeClient, ServeClient};
use craie::rpc::{dispatch, FlagHost, CANCELLED, CODERADAR_ERROR};
use serde_json::{json, Value as Json};
use tempfile::TempDir;

const ALLOW: &str = "[github]\nallow_create = true\n";

/// The fixture with a one-commit `feature` branch and a GitHub remote that
/// nothing has been pushed to. `None` without git.
fn repository(owner: &str) -> Option<Fixture> {
    if !git_available() {
        return None;
    }
    let fixture = Fixture::new();
    let root = fixture.dir.path();
    git(root, &["branch", "-M", "main"]);
    git(root, &["switch", "-q", "-c", "feature"]);
    std::fs::write(root.join("pkg/extra.py"), "def extra():\n    return 1\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "add extra"]);
    let url = format!("https://github.com/{owner}/widgets.git");
    git(root, &["remote", "add", "origin", &url]);
    Some(fixture)
}

/// Make `feature` look pushed, without a server.
fn pretend_pushed(fixture: &Fixture) {
    git(fixture.dir.path(), &["update-ref", "refs/remotes/origin/feature", "refs/heads/feature"]);
}

fn settings(fixture: &Fixture, text: &str) {
    std::fs::write(fixture.dir.path().join(".coderadar.toml"), text).unwrap();
}

/// A `gh` of our own, and the only thing on a child's `PATH`.
struct StandIn {
    dir: TempDir,
    path: String,
}

impl StandIn {
    fn new() -> StandIn {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join(format!("gh{}", std::env::consts::EXE_SUFFIX));
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let built = Command::new(rustc)
            .args(["--edition", "2021", "-o"])
            .arg(&exe)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/common/gh.rs"))
            .status()
            .expect("rustc runs");
        assert!(built.success(), "the stand-in gh builds");
        // Windows looks beside the program and in the system directory before
        // `PATH`: neither may hold a `gh`.
        let mut before_path =
            vec![PathBuf::from(env!("CARGO_BIN_EXE_craie")).parent().unwrap().to_path_buf()];
        before_path.extend(std::env::var_os("SystemRoot").map(|root| PathBuf::from(root).join("System32")));
        before_path.extend(std::env::var_os("SystemRoot").map(PathBuf::from));
        for place in before_path {
            assert!(!place.join("gh.exe").exists(), "a real gh in {} would be found first", place.display());
        }
        let path = dir.path().to_string_lossy().into_owned();
        StandIn { dir, path }
    }

    /// The child's environment: only the stand-in on `PATH`, and no account.
    fn env(&self) -> [(&str, &str); 4] {
        [("PATH", &self.path), ("GH_CONFIG_DIR", &self.path), ("GH_TOKEN", ""), ("GITHUB_TOKEN", "")]
    }

    fn calls(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.dir.path().join("calls.log")).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }
}

fn kind(error: Result<Json, Json>) -> String {
    let error = error.expect_err("refused");
    error["data"]["kind"].as_str().unwrap_or_else(|| panic!("no kind: {error}")).to_string()
}

fn issue(root: &str, dry_run: Option<bool>) -> Json {
    let mut params = json!({"root": root, "draft": {"paths": ["pkg/extra.py"]}});
    if let Some(dry_run) = dry_run {
        params["dry_run"] = json!(dry_run);
    }
    params
}

#[test]
fn rpc_filing_is_opt_in_per_project() {
    let (Some(allowed), Some(other)) = (repository("acme"), repository("other")) else { return };
    let gh = StandIn::new();
    let (root, other_root) = (allowed.root_text(), other.root_text());
    let mut client = ServeClient::start(&allowed.root(), &allowed.state_dir(), &[], &gh.env());
    let timeout = Duration::from_secs(120);
    let mut call = |method: &str, params: Json| {
        let id = client.request(method, params);
        client.wait(id, timeout)
    };

    // With no settings: previews work, posting is refused.
    let preview = call("craie.issue_create", issue(&root, None)).unwrap();
    assert_eq!((&preview["dry_run"], &preview["created"]), (&json!(true), &json!(false)), "{preview}");
    assert_eq!(preview["repo"], "github.com/acme/widgets");
    let preview = call("craie.pr_create", json!({"root": root})).unwrap();
    assert_eq!((&preview["base"], &preview["head"]), (&json!("main"), &json!("feature")), "{preview}");
    assert_eq!(preview["created"], false);
    assert_eq!(kind(call("craie.issue_create", issue(&root, Some(false)))), "GitHubWriteDisabled");
    let post = json!({"root": root, "dry_run": false});
    assert_eq!(kind(call("craie.pr_create", post.clone())), "GitHubWriteDisabled");
    assert!(gh.calls().is_empty(), "{:?}", gh.calls());

    // The opt-in applies to the loaded project, and to that project only.
    settings(&allowed, ALLOW);
    settings(&other, "[github]\nrepo = \"elsewhere/things\"\n");
    assert_eq!(kind(call("craie.pr_create", post.clone())), "BranchNotPushed");
    pretend_pushed(&allowed);
    let opened = call("craie.pr_create", post.clone()).unwrap();
    assert_eq!(opened["url"], "https://github.com/acme/widgets/pull/8", "{opened}");
    let filed = call("craie.issue_create", issue(&root, Some(false))).unwrap();
    assert_eq!(filed["url"], "https://github.com/acme/widgets/issues/7", "{filed}");
    assert_eq!(kind(call("craie.issue_create", issue(&other_root, Some(false)))), "GitHubWriteDisabled");
    let preview = call("craie.issue_create", issue(&other_root, None)).unwrap();
    assert_eq!(preview["repo"], "github.com/elsewhere/things");
    let calls = gh.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].starts_with("pr create --repo github.com/acme/widgets --title add extra "), "{calls:?}");
    assert!(calls[1].starts_with("issue list ") && calls[2].starts_with("issue create "), "{calls:?}");

    // A failing `gh` is an error, and taking the opt-in away applies at once.
    std::fs::write(gh.dir.path().join("fail"), "").unwrap();
    assert_eq!(kind(call("craie.pr_create", post.clone())), "GitHubError");
    settings(&allowed, "");
    assert_eq!(kind(call("craie.pr_create", post)), "GitHubWriteDisabled");
    assert!(client.finish().success());
}

#[test]
fn filing_nodes_preview_refuse_and_create() {
    let Some(fixture) = repository("acme") else { return };
    let gh = StandIn::new();
    let root = fixture.root_text();
    let mut client = NodeClient::start_with_env(&fixture.state_dir(), &[], &gh.env());
    let mut progress = Vec::new();
    let mut instance = 0;
    let mut run = |client: &mut NodeClient, kind: &str, params: Json| {
        instance += 1;
        client.displays.clear();
        let outputs = client.compute(kind, instance, params, &mut progress);
        let status = client.displays.iter().rev().find(|(name, _)| name == "status");
        (outputs, status.and_then(|(_, value)| value.as_str()).unwrap_or_default().to_string())
    };
    pretend_pushed(&fixture);
    for (node, url) in [
        ("craie.issue_create", "https://github.com/acme/widgets/issues/7"),
        ("craie.pr_create", "https://github.com/acme/widgets/pull/8"),
    ] {
        let params = json!({"root": root, "paths": "pkg/extra.py", "body": "Please look."});
        let post = {
            let mut post = params.clone();
            post["dry_run"] = json!(false);
            post
        };
        settings(&fixture, "");
        let (outputs, status) = run(&mut client, node, params);
        let outputs = outputs.expect(node);
        assert!(status.starts_with("Dry run, nothing posted"), "{node}: {status}");
        assert_eq!((&outputs["url"], &outputs["created"]), (&json!(""), &json!(false)), "{node}");
        assert!(outputs["markdown"].as_str().unwrap().starts_with("Please look.\n\n"), "{node}");

        let (outputs, status) = run(&mut client, node, post.clone());
        assert!(outputs.unwrap_err().contains("GitHubWriteDisabled"), "{node}");
        assert!(status.starts_with("Refused, nothing posted:"), "{node}: {status}");

        settings(&fixture, ALLOW);
        let (outputs, status) = run(&mut client, node, post);
        let outputs = outputs.expect(node);
        assert_eq!(status, format!("Created {url}"), "{node}");
        assert_eq!((&outputs["url"], &outputs["created"]), (&json!(url), &json!(true)), "{node}");

        // Without a root the node reports an empty result and posts nothing.
        let calls = gh.calls().len();
        let (outputs, _) = run(&mut client, node, json!({"dry_run": false}));
        assert_eq!(outputs.expect(node)["created"], false, "{node}");
        assert_eq!(gh.calls().len(), calls, "{node}");
    }
    assert_eq!(gh.calls().len(), 3, "{:?}", gh.calls());
    assert!(client.finish().success());
}

fn wait_for_file(path: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !path.exists() {
        assert!(Instant::now() < deadline, "{} was not created within {timeout:?}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_hanging_create_is_stopped_by_cancel_and_reports_unconfirmed() {
    let Some(fixture) = repository("acme") else { return };
    pretend_pushed(&fixture);
    settings(&fixture, ALLOW);
    let gh = StandIn::new();
    std::fs::write(gh.dir.path().join("hang-create"), "").unwrap();
    let post = json!({"root": fixture.root_text(), "dry_run": false});

    // `$/cancelRequest` over `craie serve`.
    let mut serve = ServeClient::start(&fixture.root(), &fixture.state_dir(), &[], &gh.env());
    let id = serve.request("craie.pr_create", post.clone());
    wait_for_file(&gh.dir.path().join("started-create"), Duration::from_secs(30));
    let cancelled_at = Instant::now();
    serve.send(&json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": id}}));
    let err = serve.wait(id, Duration::from_secs(10)).expect_err("unconfirmed error");
    assert!(cancelled_at.elapsed() < Duration::from_secs(10), "took {:?}", cancelled_at.elapsed());
    assert_eq!(err["code"], CODERADAR_ERROR, "{err}");
    assert_eq!(err["data"]["kind"], "FilingUnconfirmed", "{err}");
    let message = err["message"].as_str().unwrap_or_default();
    assert!(message.contains("check GitHub") && !message.contains("nothing was posted"), "{message}");
    assert!(serve.finish().success());

    // `rpc_cancel` over `craie --weave-node`.
    std::fs::remove_file(gh.dir.path().join("started-create")).unwrap();
    let mut node = NodeClient::start_with_env(&fixture.state_dir(), &[], &gh.env());
    let id = node.rpc_send("craie.pr_create", post);
    wait_for_file(&gh.dir.path().join("started-create"), Duration::from_secs(30));
    let cancelled_at = Instant::now();
    node.send(&json!({"op": "rpc_cancel", "id": id}), &[]);
    let err = node.rpc_wait(id, Duration::from_secs(10)).expect_err("unconfirmed error");
    assert!(cancelled_at.elapsed() < Duration::from_secs(10), "took {:?}", cancelled_at.elapsed());
    assert_eq!(err["code"], CODERADAR_ERROR, "{err}");
    assert_eq!(err["data"]["kind"], "FilingUnconfirmed", "{err}");
    let message = err["message"].as_str().unwrap_or_default();
    assert!(message.contains("check GitHub") && !message.contains("nothing was posted"), "{message}");
    assert!(node.finish().success());
}

#[test]
fn a_hanging_list_is_stopped_by_cancel_with_cancelled_code() {
    let Some(fixture) = repository("acme") else { return };
    settings(&fixture, ALLOW);
    let gh = StandIn::new();
    std::fs::write(gh.dir.path().join("hang-list"), "").unwrap();
    let mut client = ServeClient::start(&fixture.root(), &fixture.state_dir(), &[], &gh.env());
    let id = client.request("craie.issue_create", issue(&fixture.root_text(), Some(false)));
    wait_for_file(&gh.dir.path().join("started-list"), Duration::from_secs(30));
    let cancelled_at = Instant::now();
    client.send(&json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": id}}));
    let err = client.wait(id, Duration::from_secs(10)).expect_err("cancelled error");
    assert!(cancelled_at.elapsed() < Duration::from_secs(10), "took {:?}", cancelled_at.elapsed());
    assert_eq!(err["code"], CANCELLED, "{err}");
    assert_eq!(err["data"]["kind"], "Cancelled", "{err}");
    let message = err["message"].as_str().unwrap_or_default();
    assert!(message.contains("nothing was posted"), "{message}");
    assert!(client.finish().success());
}

#[test]
fn timeout_secs_stops_a_hanging_gh() {
    let Some(fixture) = repository("acme") else { return };
    settings(&fixture, "[github]\nallow_create = true\ntimeout_secs = 1\n");
    let gh = StandIn::new();
    std::fs::write(gh.dir.path().join("hang-list"), "").unwrap();
    let mut client = ServeClient::start(&fixture.root(), &fixture.state_dir(), &[], &gh.env());
    let started = Instant::now();
    let err = client
        .call("craie.issue_create", issue(&fixture.root_text(), Some(false)))
        .expect_err("timeout error");
    assert!(started.elapsed() < Duration::from_secs(15), "took {:?}", started.elapsed());
    assert_eq!(err["code"], CODERADAR_ERROR, "{err}");
    assert_eq!(err["data"]["kind"], "GitHubTimeout", "{err}");
    let message = err["message"].as_str().unwrap_or_default();
    assert!(message.contains("nothing was posted"), "{message}");
    assert!(client.finish().success());
}

#[test]
fn a_dry_run_does_not_wait_for_the_write_lock() {
    let Some(fixture) = repository("acme") else { return };
    let registry = registry(Duration::from_secs(600));
    let handle = registry.acquire(&fixture.root()).unwrap();
    let _write = handle.write();
    let params = issue(&fixture.root_text(), None);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let flag = AtomicBool::new(false);
        let report = dispatch(registry, "craie.issue_create", &params, None, &mut FlagHost(&flag));
        let _ = tx.send(report);
    });
    let report = rx.recv_timeout(Duration::from_secs(120)).expect("not blocked by the writer").unwrap();
    assert_eq!(report["created"], false);
}
