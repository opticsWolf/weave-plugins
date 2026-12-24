// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The PR and issue workflows: same reports as CodeRadar's own, each
//! repository's own rules, and the nodes on top.

mod common;

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::{git, git_available, open_direct, registry, Fixture, NodeClient};
use craie::rpc::{dispatch, FlagHost, INVALID_PARAMS};
use serde_json::{json, Value as Json};

/// The fixture on `main`, plus a `feature` branch that changes a public
/// signature and calls something that does not exist. `None` without git.
fn branched() -> Option<Fixture> {
    if !git_available() {
        return None;
    }
    let fixture = Fixture::new();
    let root = fixture.dir.path();
    git(root, &["branch", "-M", "main"]);
    git(root, &["switch", "-q", "-c", "feature"]);
    let core = common::CORE.replace(
        "def helper(x):\n    return x + 1",
        "def helper(x, step=1):\n    return missing_call(x) + step",
    );
    assert_ne!(core, common::CORE);
    std::fs::write(root.join("pkg/core.py"), core).unwrap();
    git(root, &["commit", "-q", "-a", "-m", "change helper"]);
    Some(fixture)
}

fn call(
    registry: &craie::registry::Registry,
    root: &Path,
    method: &str,
    mut params: Json,
) -> Result<Json, Json> {
    params["root"] = json!(root.to_string_lossy());
    dispatch(registry, method, &params, None, &mut FlagHost(&AtomicBool::new(false)))
}

#[test]
fn reports_match_coderadars_own() {
    let Some(fixture) = branched() else { return };
    let root = fixture.root();
    let project = open_direct(&root);
    let registry = registry(Duration::from_secs(600));
    let base = json!({"base": "main"});
    let from = |value: &Json| value.clone();

    let expected = project.pr_brief_typed(serde_json::from_value(from(&base)).unwrap()).unwrap();
    assert_eq!(call(registry, &root, "craie.pr_brief", from(&base)).unwrap(), expected.to_json().unwrap());
    let markdown =
        call(registry, &root, "craie.pr_brief", json!({"base": "main", "format": "markdown"})).unwrap();
    assert_eq!(markdown["markdown"], json!(expected.to_markdown()));
    assert_eq!(expected.summary.changed_files, ["pkg/core.py"]);

    let expected = project.pr_check_typed(serde_json::from_value(from(&base)).unwrap()).unwrap();
    assert_eq!(call(registry, &root, "craie.pr_check", from(&base)).unwrap(), expected.to_json().unwrap());
    let rules: Vec<&str> = expected.findings.iter().map(|f| f.rule.as_str()).collect();
    assert!(rules.contains(&"new_unresolved") && rules.contains(&"public_api_break"), "{rules:?}");

    let expected = project.issue_from_diff_typed(serde_json::from_value(from(&base)).unwrap()).unwrap();
    assert_eq!(
        call(registry, &root, "craie.issue_from_diff", from(&base)).unwrap(),
        expected.to_json().unwrap()
    );
    assert_eq!(expected.drafts.len(), rules.len());

    let anchor = json!({"at": ["pkg/core.py:2"]});
    let expected = project.issue_draft_typed(serde_json::from_value(from(&anchor)).unwrap()).unwrap();
    assert_eq!(
        call(registry, &root, "craie.issue_draft", from(&anchor)).unwrap(),
        expected.to_json().unwrap()
    );
    assert_eq!(expected.targets[0].name, "helper");
    let compact = json!({"at": ["pkg/core.py:2"], "compact": true, "format": "markdown"});
    assert_eq!(
        call(registry, &root, "craie.issue_draft", compact).unwrap()["markdown"],
        json!(expected.to_markdown_compact())
    );
}

#[test]
fn each_repository_keeps_its_own_rules() {
    let (Some(strict), Some(relaxed)) = (branched(), branched()) else { return };
    let policy = |fixture: &Fixture, text: &str| {
        std::fs::write(fixture.dir.path().join(".coderadar.toml"), text).unwrap();
    };
    policy(&strict, "[pr.check]\nmode = \"fail\"\n");
    policy(
        &relaxed,
        "[pr.check]\nmax_new_unresolved = 100\nallow_public_breaks = true\n\
         blast_radius_warn_threshold = 0.0\nforbid_new_cycles = false\n",
    );
    let registry = registry(Duration::from_secs(600));
    let verdict = |fixture: &Fixture| {
        call(registry, &fixture.root(), "craie.pr_check", json!({"base": "main"})).unwrap()["status"].clone()
    };
    // Both stay loaded: the second open must not change the first one's rules.
    assert_eq!(verdict(&strict), "fail");
    assert_eq!(verdict(&relaxed), "pass");
    assert_eq!(verdict(&strict), "fail");
    // An edited policy applies to a project that is already loaded.
    policy(&strict, "[pr.check]\nmode = \"warn\"\n");
    assert_eq!(verdict(&strict), "warn");
    // Rules that cannot be read are an error, not a pass.
    policy(&relaxed, "[pr.check\n");
    let err = call(registry, &relaxed.root(), "craie.pr_check", json!({"base": "main"})).unwrap_err();
    assert_eq!(err["code"], INVALID_PARAMS, "{err}");
}

#[test]
fn bad_requests_are_invalid_params() {
    let Some(fixture) = branched() else { return };
    let registry = registry(Duration::from_secs(600));
    for (method, params) in [
        ("craie.pr_brief", json!({"format": "html"})),
        ("craie.pr_brief", json!({"worktree": true, "head": "main"})),
        ("craie.issue_draft", json!({})),
    ] {
        let err = call(registry, &fixture.root(), method, params.clone()).unwrap_err();
        assert_eq!(err["code"], INVALID_PARAMS, "{method} {params}: {err}");
    }
}

#[test]
fn nodes_render_the_reports() {
    let Some(fixture) = branched() else { return };
    let root = fixture.root_text();
    let mut client = NodeClient::start(&fixture.state_dir(), &[]);
    let mut progress = Vec::new();

    let brief = client
        .compute("craie.pr_brief", 1, json!({"root": root, "base": "main"}), &mut progress)
        .expect("PR Brief computes");
    assert_eq!(brief["result"]["summary"]["changed_files"], json!(["pkg/core.py"]));
    assert!(brief["markdown"].as_str().is_some_and(|text| text.contains("helper")), "{brief:?}");

    let check = client
        .compute("craie.pr_check", 2, json!({"root": root, "base": "main", "strict": true}), &mut progress)
        .expect("PR Check computes");
    assert_eq!(check["verdict"], "fail");
    assert_eq!(check["count"], json!(check["findings"].as_array().unwrap().len()));

    let issue = client
        .compute("craie.issue_draft", 3, json!({"root": root, "paths": "pkg/core.py"}), &mut progress)
        .expect("Issue Draft computes");
    assert_eq!(issue["count"], json!(1));
    let export = client
        .compute(
            "craie.issue_draft",
            4,
            json!({"root": root, "source": "pr_check", "base": "main"}),
            &mut progress,
        )
        .expect("Issue Draft computes from a check");
    assert_eq!(export["count"], check["count"]);
    assert!(export["markdown"].as_str().is_some_and(|text| !text.is_empty()));

    // Without a root the nodes report an empty result instead of failing.
    for (instance, kind) in ["craie.pr_brief", "craie.pr_check", "craie.issue_draft"].iter().enumerate() {
        let empty = client.compute(kind, 10 + instance as u64, json!({}), &mut progress).expect(kind);
        assert_eq!(empty["markdown"], "", "{kind}: {empty:?}");
    }
    assert!(client.finish().success());
}
