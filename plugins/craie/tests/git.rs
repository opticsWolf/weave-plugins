// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch creation and committing: local Git writes only, always on small
//! temporary repositories.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use coderadar::api::{Project, ProjectConfig};
use common::{git, git_available, Fixture, NodeClient, ServeClient};
use craie::git::{branch_create, commit, BranchCreateParams, CommitParams};
use craie::rpc::{CODERADAR_ERROR, INVALID_PARAMS};
use serde_json::{json, Value as Json};

fn git_fixture() -> Option<Fixture> {
    if !git_available() {
        return None;
    }
    let fixture = Fixture::new();
    fixture.git.then_some(fixture)
}

/// A fixture whose repository has a local Git author configured.
fn configured() -> Option<Fixture> {
    let fixture = git_fixture()?;
    git(fixture.dir.path(), &["config", "user.name", "Craie Test"]);
    git(fixture.dir.path(), &["config", "user.email", "craie@example.invalid"]);
    // CodeRadar changes branches only where the project allows it.
    write_file(&fixture.dir.path().join(".coderadar.toml"), "[git]\nallow_write = true\n");
    git(fixture.dir.path(), &["add", ".coderadar.toml"]);
    git(fixture.dir.path(), &["commit", "-q", "-m", "allow Git writes"]);
    Some(fixture)
}

fn open(root: &Path) -> Project {
    Project::open(root, ProjectConfig::default()).unwrap()
}

fn branch_params(name: &str, start_point: Option<&str>, switch: bool, dry_run: bool) -> BranchCreateParams {
    BranchCreateParams {
        name: name.to_string(),
        start_point: start_point.map(str::to_string),
        switch,
        dry_run,
        session_id: None,
    }
}

fn commit_params(message: &str, paths: Option<&[&str]>, all: bool, dry_run: bool) -> CommitParams {
    CommitParams {
        message: message.to_string(),
        paths: paths.map(|items| items.iter().map(|item| (*item).to_string()).collect()),
        all,
        dry_run,
        session_id: None,
    }
}

fn error_kind(error: &str) -> String {
    error.split(':').next().unwrap_or_default().trim().to_string()
}

fn git_with_env(root: &Path, args: &[&str], check: bool) -> std::process::Output {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Craie Test")
        .env("GIT_AUTHOR_EMAIL", "craie@example.invalid")
        .env("GIT_COMMITTER_NAME", "Craie Test")
        .env("GIT_COMMITTER_EMAIL", "craie@example.invalid")
        .env("GIT_EDITOR", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("git runs");
    if check {
        assert!(output.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    output
}

fn git_out(root: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_with_env(root, args, true).stdout).trim().to_string()
}

fn git_try(root: &Path, args: &[&str]) -> bool {
    git_with_env(root, args, false).status.success()
}

fn branch_exists(root: &Path, name: &str) -> bool {
    let full = format!("refs/heads/{name}");
    git_try(root, &["show-ref", "--verify", "--quiet", &full])
}

fn current_branch(root: &Path) -> String {
    git_out(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
}

fn head_commit(root: &Path) -> String {
    git_out(root, &["rev-parse", "HEAD"])
}

fn status(root: &Path) -> String {
    git_out(root, &["status", "--porcelain=v1"])
}

fn index_path(root: &Path) -> PathBuf {
    let path = PathBuf::from(git_out(root, &["rev-parse", "--git-path", "index"]));
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

fn index_bytes(root: &Path) -> Vec<u8> {
    std::fs::read(index_path(root)).unwrap_or_default()
}

fn changed_lines(text: &str) -> Vec<String> {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_string).collect()
}

fn write_file(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn install_hook(root: &Path, script: &str) {
    let hook = root.join(".git/hooks/pre-commit");
    write_file(&hook, script);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn branch_create_new_with_and_without_switch_and_start_point() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let project = open(&root);
    let base_branch = current_branch(&root);
    let base = head_commit(&root);

    // A dry run reports the plan and creates nothing.
    let report = branch_create(&project, branch_params("feature", None, true, true), &|| false).unwrap();
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["created"], false);
    assert_eq!(report["switched"], false);
    assert_eq!(report["branch"], "feature");
    assert_eq!(report["commit"], base);
    assert!(!branch_exists(&root, "feature"));
    assert_eq!(current_branch(&root), base_branch);

    // Create and switch to the new branch.
    let report = branch_create(&project, branch_params("feature", None, true, false), &|| false).unwrap();
    assert_eq!(report["dry_run"], false);
    assert_eq!(report["created"], true);
    assert_eq!(report["switched"], true);
    assert_eq!(current_branch(&root), "feature");
    assert_eq!(head_commit(&root), base);

    // Move the current branch ahead, then create a branch without switching.
    write_file(&root.join("pkg/core.py"), "def changed():\n    return 1\n");
    git(&root, &["add", "pkg/core.py"]);
    git(&root, &["commit", "-q", "-m", "change core"]);
    let newer = head_commit(&root);
    let report = branch_create(&project, branch_params("no-switch", None, false, false), &|| false).unwrap();
    assert_eq!(report["created"], true);
    assert_eq!(report["switched"], false);
    assert_eq!(current_branch(&root), "feature");
    assert_eq!(git_out(&root, &["rev-parse", "refs/heads/no-switch"]), newer);

    // Start from an explicit start point.
    let report =
        branch_create(&project, branch_params("from-base", Some(&base_branch), false, false), &|| false)
            .unwrap();
    assert_eq!(report["commit"], base);
    assert_eq!(report["start_point"], base_branch);
    assert_eq!(report["switched"], false);
    assert_eq!(git_out(&root, &["rev-parse", "refs/heads/from-base"]), base);
    assert_eq!(current_branch(&root), "feature");

    // A cancelled call changes nothing.
    let error = branch_create(&project, branch_params("cancelled", None, true, false), &|| true).unwrap_err();
    assert_eq!(error_kind(&error), "Cancelled", "{error}");
    assert!(!branch_exists(&root, "cancelled"));
}

#[test]
fn branch_create_rejects_bad_and_existing_names() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let project = open(&root);
    let base_branch = current_branch(&root);

    for bad in ["", "   ", "bad name", "foo..bar", "a//b", "--force", "-b"] {
        let error = branch_create(&project, branch_params(bad, None, true, false), &|| false).unwrap_err();
        assert_eq!(error_kind(&error), "InvalidRequest", "{bad:?}: {error}");
        assert!(!branch_exists(&root, bad));
    }
    assert_eq!(current_branch(&root), base_branch);

    let base = head_commit(&root);
    branch_create(&project, branch_params("taken", None, false, false), &|| false).unwrap();
    write_file(&root.join("pkg/core.py"), "def later():\n    return 2\n");
    git(&root, &["add", "pkg/core.py"]);
    git(&root, &["commit", "-q", "-m", "later"]);
    let error = branch_create(&project, branch_params("taken", None, true, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "BranchExists", "{error}");
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(git_out(&root, &["rev-parse", "refs/heads/taken"]), base);
    assert_eq!(current_branch(&root), base_branch);
}

#[test]
fn branch_create_switch_never_discards_changes() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let project = open(&root);
    let base_branch = current_branch(&root);
    let base = head_commit(&root);

    git(&root, &["switch", "-q", "-c", "other"]);
    write_file(&root.join("pkg/core.py"), "def from_other():\n    return 2\n");
    git(&root, &["add", "pkg/core.py"]);
    git(&root, &["commit", "-q", "-m", "other core"]);
    git(&root, &["switch", "-q", &base_branch]);
    assert_eq!(head_commit(&root), base);

    let dirty = "def local_change():\n    return 3\n";
    write_file(&root.join("pkg/core.py"), dirty);
    let error = branch_create(&project, branch_params("conflict", Some("other"), true, false), &|| false)
        .unwrap_err();
    assert_eq!(error_kind(&error), "SwitchRefused", "{error}");
    assert!(error.contains("overwritten") || error.contains("local changes"), "{error}");
    assert!(!branch_exists(&root, "conflict"));
    assert_eq!(current_branch(&root), base_branch);
    assert_eq!(std::fs::read_to_string(root.join("pkg/core.py")).unwrap(), dirty);

    // A compatible switch carries the change over and keeps it.
    let report = branch_create(&project, branch_params("carry", None, true, false), &|| false).unwrap();
    assert_eq!(report["switched"], true);
    assert_eq!(current_branch(&root), "carry");
    assert_eq!(std::fs::read_to_string(root.join("pkg/core.py")).unwrap(), dirty);
}

/// The project's own setting decides; without it nothing is created.
#[test]
fn branch_create_follows_the_projects_git_setting() {
    let Some(fixture) = git_fixture() else { return };
    let root = fixture.root();
    let project = open(&root);
    let before = current_branch(&root);
    let plan = branch_create(&project, branch_params("feature", None, true, true), &|| false).unwrap();
    assert_eq!(plan["created"], false);
    let error = branch_create(&project, branch_params("feature", None, true, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "GitWriteDisabled", "{error}");
    assert!(error.contains("allow_write"), "it says how to allow it: {error}");
    assert!(!branch_exists(&root, "feature"));
    assert_eq!(current_branch(&root), before);
}

#[test]
fn branch_create_waits_for_an_unfinished_merge() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let project = open(&root);
    write_file(&root.join(".git/MERGE_HEAD"), &head_commit(&root));
    branch_create(&project, branch_params("feature", None, true, false), &|| false).unwrap_err();
    assert!(!branch_exists(&root, "feature"));
}

/// A linked worktree switches its own branch and leaves the main one alone.
#[test]
fn branch_create_works_in_a_linked_worktree() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let main_branch = current_branch(&root);
    let away = tempfile::tempdir().unwrap();
    let linked = away.path().join("linked");
    git(&root, &["worktree", "add", "-q", "-b", "agent", &linked.to_string_lossy()]);
    let project = open(&linked);
    write_file(&linked.join("pkg/core.py"), "def mine():\n    return 1\n");
    branch_create(&project, branch_params("agent-two", None, true, false), &|| false).unwrap();
    assert_eq!(current_branch(&linked), "agent-two");
    assert_eq!(current_branch(&root), main_branch);
    assert_eq!(status(&linked), "M pkg/core.py");
}

#[test]
fn branch_create_keeps_what_is_staged() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    write_file(&root.join("staged.txt"), "staged\n");
    git(&root, &["add", "staged.txt"]);
    branch_create(&open(&root), branch_params("feature", None, true, false), &|| false).unwrap();
    assert_eq!(status(&root), "A  staged.txt");
}

/// A new branch on the same commit changes no file, so nothing is rebuilt.
#[test]
fn branch_create_leaves_unchanged_files_alone() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let project = open(&root);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let file = std::fs::File::options().write(true).open(root.join("pkg/util.py")).unwrap();
    file.set_modified(old).unwrap();
    drop(file);
    let written = std::fs::metadata(root.join("pkg/util.py")).unwrap().modified().unwrap();
    branch_create(&project, branch_params("feature", None, true, false), &|| false).unwrap();
    assert_eq!(
        std::fs::metadata(root.join("pkg/util.py")).unwrap().modified().unwrap(),
        written,
        "an unchanged file was written again"
    );
}

#[test]
fn commit_by_path_leaves_other_staged_changes_staged() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let core_text = "def core_changed():\n    return 4\n";
    let util_text = "def util_changed():\n    return 5\n";
    write_file(&root.join("pkg/core.py"), core_text);
    write_file(&root.join("pkg/util.py"), util_text);
    write_file(&root.join("other.txt"), "new staged file\n");
    git(&root, &["add", "pkg/util.py", "other.txt"]);
    let staged_before = git_out(&root, &["diff", "--cached"]);
    assert!(staged_before.contains("pkg/util.py") && staged_before.contains("other.txt"), "{staged_before}");

    let report =
        commit(&root, commit_params("Only core", Some(&["pkg/core.py"]), false, false), &|| false).unwrap();
    assert_eq!(report["message"], "Only core");
    assert_eq!(report["branch"], current_branch(&root));
    assert_eq!(report["committed"], true);
    assert_eq!(report["dry_run"], false);
    assert_eq!(report["files"], json!(["pkg/core.py"]));
    let id = report["commit"].as_str().unwrap();
    assert_eq!(id.len(), 40);
    assert_eq!(head_commit(&root), id);

    let committed =
        changed_lines(&git_out(&root, &["show", "--pretty=format:", "--name-only", "--no-renames", id]));
    assert_eq!(committed, ["pkg/core.py"]);

    let staged_after = git_out(&root, &["diff", "--cached", "--name-only"]);
    let staged_after = changed_lines(&staged_after);
    assert!(staged_after.contains(&"pkg/util.py".to_string()), "{staged_after:?}");
    assert!(staged_after.contains(&"other.txt".to_string()), "{staged_after:?}");
    assert!(!staged_after.contains(&"pkg/core.py".to_string()), "{staged_after:?}");
    assert_eq!(git_out(&root, &["show", ":pkg/util.py"]), "def util_changed():\n    return 5");
    assert_eq!(git_out(&root, &["show", "HEAD:pkg/core.py"]), "def core_changed():\n    return 4");
    assert!(git_try(&root, &["diff", "--quiet", "--", "pkg/core.py"]));
    assert_eq!(git_out(&root, &["log", "-1", "--format=%an <%ae>"]), "Craie Test <craie@example.invalid>");
}

#[test]
fn commit_handles_new_deleted_folders_ignored_and_all() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();

    write_file(&root.join(".coderadar/ignored.txt"), "ignored\n");
    write_file(&root.join("new.txt"), "new\n");
    write_file(&root.join("pkg/core.py"), "def core_two():\n    return 2\n");
    write_file(&root.join("pkg/newdir/child.txt"), "child\n");
    std::fs::remove_file(root.join("pkg/util.py")).unwrap();

    let report = commit(
        &root,
        commit_params(
            "New, deleted and folder",
            Some(&["new.txt", ".coderadar/ignored.txt", "pkg"]),
            false,
            false,
        ),
        &|| false,
    )
    .unwrap();
    let mut expected = vec![
        "new.txt".to_string(),
        "pkg/core.py".to_string(),
        "pkg/newdir/child.txt".to_string(),
        "pkg/util.py".to_string(),
    ];
    expected.sort();
    assert_eq!(report["files"], json!(expected));
    assert!(!report["files"].as_array().unwrap().iter().any(|f| f == ".coderadar/ignored.txt"));
    assert!(!git_try(&root, &["cat-file", "-e", "HEAD:.coderadar/ignored.txt"]));
    assert!(git_try(&root, &["cat-file", "-e", "HEAD:new.txt"]));
    assert!(!git_try(&root, &["cat-file", "-e", "HEAD:pkg/util.py"]));

    // `all: true` takes the rest, still leaving ignored files out.
    write_file(&root.join("extra.txt"), "extra\n");
    write_file(&root.join("pkg/core.py"), "def core_three():\n    return 3\n");
    std::fs::remove_file(root.join("new.txt")).unwrap();
    let report = commit(&root, commit_params("Everything else", None, true, false), &|| false).unwrap();
    let files: Vec<String> =
        report["files"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    assert!(files.contains(&"extra.txt".to_string()), "{files:?}");
    assert!(files.contains(&"new.txt".to_string()), "{files:?}");
    assert!(files.contains(&"pkg/core.py".to_string()), "{files:?}");
    assert!(!files.contains(&".coderadar/ignored.txt".to_string()), "{files:?}");
    assert!(!git_out(&root, &["ls-files"]).contains(".coderadar/ignored.txt"));
}

#[test]
fn commit_handles_many_long_file_names() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let mut names = Vec::new();
    for index in 0..600 {
        let relative =
            format!("many_files_directory/a_very_long_file_name_for_the_git_list_test_{index:03}.txt");
        write_file(&root.join(&relative), &format!("file {index}\n"));
        names.push(relative);
    }
    names.sort();
    assert!(names.iter().map(String::len).sum::<usize>() > 8192, "the file list exceeds the message cap");
    let report =
        commit(&root, commit_params("Six hundred long file names", None, true, false), &|| false).unwrap();
    let mut files: Vec<String> =
        report["files"].as_array().unwrap().iter().map(|value| value.as_str().unwrap().to_string()).collect();
    files.sort();
    assert_eq!(files.len(), 600);
    assert_eq!(files, names);
    assert_eq!(git_out(&root, &["status", "--porcelain"]), "");
}

#[test]
fn commit_rejects_paths_outside_the_project_and_missing_choices() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let before = head_commit(&root);
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("outside.txt");
    write_file(&outside_file, "outside\n");
    let outside_text = outside_file.to_string_lossy().into_owned();

    for paths in [vec!["../outside.txt"], vec![outside_text.as_str()], vec!["."], vec![]] {
        let error =
            commit(&root, commit_params("bad paths", Some(&paths), false, false), &|| false).unwrap_err();
        assert_eq!(error_kind(&error), "InvalidRequest", "{paths:?}: {error}");
    }
    let error = commit(&root, commit_params("no paths", None, false, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "InvalidRequest", "{error}");
    let both = CommitParams {
        message: "both".to_string(),
        paths: Some(vec!["pkg/core.py".to_string()]),
        all: true,
        dry_run: false,
        session_id: None,
    };
    let error = commit(&root, both, &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "InvalidRequest", "{error}");
    let error =
        commit(&root, commit_params("   ", Some(&["pkg/core.py"]), false, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "InvalidRequest", "{error}");
    assert_eq!(head_commit(&root), before);
    assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "outside\n");
}

#[test]
fn commit_with_nothing_to_commit_says_so() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let before = head_commit(&root);
    let error =
        commit(&root, commit_params("nothing", Some(&["pkg/core.py"]), false, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "NothingToCommit", "{error}");
    write_file(&root.join(".coderadar/ignored.txt"), "ignored\n");
    let error = commit(
        &root,
        commit_params("ignored only", Some(&[".coderadar/ignored.txt"]), false, false),
        &|| false,
    )
    .unwrap_err();
    assert_eq!(error_kind(&error), "NothingToCommit", "{error}");
    let error = commit(&root, commit_params("all clean", None, true, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "NothingToCommit", "{error}");
    assert_eq!(head_commit(&root), before);
}

#[test]
fn commit_without_author_says_so() {
    let Some(fixture) = git_fixture() else { return };
    let root = fixture.root();
    write_file(&root.join(".coderadar.toml"), "[git]\nallow_write = true\n");
    write_file(&root.join("pkg/core.py"), "def changed():\n    return 1\n");
    let before = head_commit(&root);
    let empty_config = fixture.state_dir().join("empty.gitconfig");
    std::fs::write(&empty_config, "").unwrap();
    let empty_text = empty_config.to_string_lossy().into_owned();
    let state = fixture.state_dir();
    let mut client = ServeClient::start_with_env_removed(
        &root,
        &state,
        &[],
        &[("GIT_CONFIG_GLOBAL", &empty_text), ("GIT_CONFIG_NOSYSTEM", "1")],
        &["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL", "EMAIL"],
    );
    let error = client
        .call(
            "craie.commit",
            json!({"root": fixture.root_text(), "message": "No author", "paths": ["pkg/core.py"], "dry_run": false}),
        )
        .expect_err("no author");
    assert_eq!(error["code"], CODERADAR_ERROR, "{error}");
    assert_eq!(error["data"]["kind"], "GitAuthorMissing", "{error}");
    assert!(error["message"].as_str().unwrap_or_default().contains("author"), "{error}");
    assert_eq!(head_commit(&root), before);
    assert!(status(&root).contains("pkg/core.py"));
    assert!(client.finish().success());
}

#[test]
fn commit_runs_hooks_and_returns_a_hook_refusal_bounded() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    write_file(&root.join("pkg/core.py"), "def core_hook():\n    return 1\n");
    write_file(&root.join("pkg/util.py"), "def util_hook():\n    return 2\n");
    git(&root, &["add", "pkg/util.py"]);
    let staged_before = git_out(&root, &["diff", "--cached"]);
    let before = head_commit(&root);

    let hook = root.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let long = "x".repeat(20_000);
    let script = format!("#!/bin/sh\necho '{long}' >&2\necho 'hook says no' >&2\nexit 1\n");
    std::fs::write(&hook, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let error =
        commit(&root, commit_params("blocked", Some(&["pkg/core.py"]), false, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "CommitRejected", "{error}");
    assert!(error.contains("hook says no"), "hook output missing (length {})", error.len());
    assert!(error.len() < 12_000, "hook output is not bounded: {} characters", error.len());
    assert_eq!(head_commit(&root), before);
    assert_eq!(git_out(&root, &["diff", "--cached"]), staged_before);
    assert_eq!(git_out(&root, &["diff", "--cached", "--name-only"]), "pkg/util.py");
    assert!(!git_out(&root, &["diff", "--name-only"]).is_empty());
}

#[test]
fn commit_refuses_detached_head_merge_and_rebase() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let base_branch = current_branch(&root);

    git(&root, &["checkout", "-q", "--detach", "HEAD"]);
    write_file(&root.join("pkg/core.py"), "def detached_change():\n    return 1\n");
    let error = commit(&root, commit_params("detached", Some(&["pkg/core.py"]), false, false), &|| false)
        .unwrap_err();
    assert_eq!(error_kind(&error), "DetachedHead", "{error}");
    assert!(error.contains("detached"), "{error}");
    assert!(status(&root).contains("pkg/core.py"));

    git(&root, &["checkout", "-q", &base_branch]);
    git(&root, &["checkout", "--", "pkg/core.py"]);

    // A merge with conflicts in progress.
    git(&root, &["switch", "-q", "-c", "other"]);
    write_file(&root.join("pkg/core.py"), "def other_side():\n    return 2\n");
    git(&root, &["add", "pkg/core.py"]);
    git(&root, &["commit", "-q", "-m", "other side"]);
    git(&root, &["switch", "-q", &base_branch]);
    write_file(&root.join("pkg/core.py"), "def base_side():\n    return 3\n");
    git(&root, &["add", "pkg/core.py"]);
    git(&root, &["commit", "-q", "-m", "base side"]);
    assert!(!git_try(&root, &["merge", "-q", "other"]));
    let error = commit(&root, commit_params("merging", None, true, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "MergeInProgress", "{error}");
    assert!(error.contains("merge"), "{error}");
    git(&root, &["merge", "--abort"]);

    // A rebase with conflicts in progress.
    assert!(!git_try(&root, &["rebase", "-q", "other"]));
    let error = commit(&root, commit_params("rebasing", Some(&["pkg/core.py"]), false, false), &|| false)
        .unwrap_err();
    assert_eq!(error_kind(&error), "RebaseInProgress", "{error}");
    assert!(error.contains("rebase"), "{error}");
    git(&root, &["rebase", "--abort"]);
}

#[test]
fn commit_refuses_cherry_pick_in_progress() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let base_branch = current_branch(&root);
    git(&root, &["switch", "-q", "-c", "pick"]);
    write_file(&root.join("pkg/core.py"), "def picked_side():\n    return 8\n");
    git(&root, &["add", "pkg/core.py"]);
    git(&root, &["commit", "-q", "-m", "picked side"]);
    let picked = head_commit(&root);
    git(&root, &["switch", "-q", &base_branch]);
    write_file(&root.join("pkg/core.py"), "def base_side():\n    return 9\n");
    git(&root, &["add", "pkg/core.py"]);
    git(&root, &["commit", "-q", "-m", "base side"]);
    assert!(!git_try(&root, &["cherry-pick", &picked]));
    let error = commit(&root, commit_params("cherry-pick", None, true, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "CherryPickInProgress", "{error}");
    assert!(error.contains("cherry-pick"), "{error}");
    git(&root, &["cherry-pick", "--abort"]);
}

#[test]
fn dry_runs_change_nothing() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let base_branch = current_branch(&root);
    let before_head = head_commit(&root);
    let before_status = status(&root);
    let before_index = index_bytes(&root);

    let report =
        branch_create(&open(&root), branch_params("planned", Some(&base_branch), true, true), &|| false)
            .unwrap();
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["created"], false);
    assert_eq!(report["switched"], false);
    assert!(!branch_exists(&root, "planned"));
    assert_eq!(current_branch(&root), base_branch);
    assert_eq!(head_commit(&root), before_head);
    assert_eq!(index_bytes(&root), before_index);
    assert_eq!(status(&root), before_status);

    write_file(&root.join("pkg/core.py"), "def planned_change():\n    return 4\n");
    write_file(&root.join("pkg/util.py"), "def staged_change():\n    return 5\n");
    git(&root, &["add", "pkg/util.py"]);
    let hook = root.join(".git/hooks/pre-commit");
    write_file(&hook, "#!/bin/sh\necho ran > .git/hook-ran\nexit 1\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let before_status = status(&root);
    let before_index = index_bytes(&root);
    let before_core = std::fs::read(root.join("pkg/core.py")).unwrap();

    let report =
        commit(&root, commit_params("Planned commit", Some(&["pkg/core.py"]), false, true), &|| false)
            .unwrap();
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["committed"], false);
    assert_eq!(report["commit"], Json::Null);
    assert_eq!(report["files"], json!(["pkg/core.py"]));
    assert_eq!(head_commit(&root), before_head);
    assert_eq!(index_bytes(&root), before_index);
    assert_eq!(std::fs::read(root.join("pkg/core.py")).unwrap(), before_core);
    assert_eq!(status(&root), before_status);
    assert!(!root.join(".git/hook-ran").exists());
}

#[test]
fn commit_follows_the_projects_git_setting() {
    let Some(fixture) = git_fixture() else { return };
    let root = fixture.root();
    git(&root, &["config", "user.name", "Craie Test"]);
    git(&root, &["config", "user.email", "craie@example.invalid"]);
    write_file(&root.join(".coderadar.toml"), "[git]\nallow_write = false\n");
    let project = open(&root);
    let changed = "def blocked():\n    return 1\n";
    write_file(&root.join("pkg/core.py"), changed);
    write_file(&root.join("pkg/util.py"), "def staged():\n    return 2\n");
    git(&root, &["add", "pkg/util.py"]);
    install_hook(&root, "#!/bin/sh\necho ran > .git/hook-ran\nexit 0\n");
    let head_before = head_commit(&root);
    let index_before = index_bytes(&root);
    let status_before = status(&root);

    let error =
        commit(&root, commit_params("Blocked", Some(&["pkg/core.py"]), false, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&error), "GitWriteDisabled", "{error}");
    assert_eq!(
        error,
        "GitWriteDisabled: commit is a Git write operation; set [git].allow_write = true to enable Git writes"
    );
    let branch_error =
        branch_create(&project, branch_params("blocked", None, true, false), &|| false).unwrap_err();
    assert_eq!(error_kind(&branch_error), "GitWriteDisabled", "{branch_error}");
    assert_eq!(
        branch_error,
        "GitWriteDisabled: branch create is a Git write operation; set [git].allow_write = true to enable Git writes"
    );
    assert_eq!(head_commit(&root), head_before);
    assert_eq!(index_bytes(&root), index_before);
    assert_eq!(status(&root), status_before);
    assert_eq!(std::fs::read_to_string(root.join("pkg/core.py")).unwrap(), changed);
    assert!(!root.join(".git/hook-ran").exists(), "a hook ran on a refused commit");

    write_file(&root.join(".coderadar.toml"), "[git]\nallow_write = true\n");
    let report =
        commit(&root, commit_params("Allowed", Some(&["pkg/core.py"]), false, false), &|| false).unwrap();
    assert_eq!(report["committed"], true);
    assert_eq!(report["files"], json!(["pkg/core.py"]));
    assert_ne!(head_commit(&root), head_before);
    assert_eq!(std::fs::read_to_string(root.join("pkg/core.py")).unwrap(), changed);
    assert!(root.join(".git/hook-ran").exists(), "the pre-commit hook did not run");
}

#[test]
fn commit_without_a_config_file_refuses() {
    let Some(fixture) = git_fixture() else { return };
    let root = fixture.root();
    assert!(!root.join(".coderadar.toml").exists());
    write_file(&root.join("pkg/core.py"), "def no_config():\n    return 1\n");
    let head_before = head_commit(&root);
    let index_before = index_bytes(&root);
    let status_before = status(&root);

    let error = commit(&root, commit_params("No config", Some(&["pkg/core.py"]), false, false), &|| false)
        .unwrap_err();
    assert_eq!(error_kind(&error), "GitWriteDisabled", "{error}");
    assert_eq!(head_commit(&root), head_before);
    assert_eq!(index_bytes(&root), index_before);
    assert_eq!(status(&root), status_before);

    write_file(&root.join(".coderadar.toml"), "[git\n");
    let status_broken = status(&root);
    let error =
        commit(&root, commit_params("Broken config", Some(&["pkg/core.py"]), false, false), &|| false)
            .unwrap_err();
    assert_eq!(error_kind(&error), "InvalidRequest", "{error}");
    assert_eq!(head_commit(&root), head_before);
    assert_eq!(index_bytes(&root), index_before);
    assert_eq!(status(&root), status_broken);
}

#[test]
fn commit_dry_run_works_with_git_writes_off() {
    let Some(fixture) = git_fixture() else { return };
    let root = fixture.root();
    let changed = "def planned():\n    return 1\n";
    write_file(&root.join("pkg/core.py"), changed);
    install_hook(&root, "#!/bin/sh\necho ran > .git/hook-ran\nexit 1\n");
    let head_before = head_commit(&root);
    let index_before = index_bytes(&root);
    let status_before = status(&root);

    let report =
        commit(&root, commit_params("Planned", Some(&["pkg/core.py"]), false, true), &|| false).unwrap();
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["committed"], false);
    assert_eq!(report["commit"], Json::Null);
    assert_eq!(report["files"], json!(["pkg/core.py"]));
    assert_eq!(head_commit(&root), head_before);
    assert_eq!(index_bytes(&root), index_before);
    assert_eq!(status(&root), status_before);
    assert_eq!(std::fs::read_to_string(root.join("pkg/core.py")).unwrap(), changed);
    assert!(!root.join(".git/hook-ran").exists());
}

#[test]
fn commit_in_a_linked_worktree_follows_its_own_setting() {
    let Some(fixture) = configured() else { return };
    let main = fixture.root();
    let main_branch = current_branch(&main);
    let main_head = head_commit(&main);
    let away = tempfile::tempdir().unwrap();
    let linked = away.path().join("linked");
    git(&main, &["worktree", "add", "-q", "-b", "agent", &linked.to_string_lossy()]);
    let linked_root = core_indexer::engine::canonical_root(&linked);
    write_file(&linked_root.join("pkg/core.py"), "def linked():\n    return 1\n");
    let report =
        commit(&linked_root, commit_params("Linked", Some(&["pkg/core.py"]), false, false), &|| false)
            .unwrap();
    assert_eq!(report["committed"], true);
    assert_eq!(report["branch"], "agent");
    assert_eq!(current_branch(&main), main_branch);
    assert_eq!(head_commit(&main), main_head);
    let linked_head = head_commit(&linked_root);
    assert_ne!(linked_head, main_head);

    // The linked worktree's own .coderadar.toml decides, not the main one's.
    write_file(&linked_root.join(".coderadar.toml"), "[git]\nallow_write = false\n");
    write_file(&linked_root.join("pkg/core.py"), "def linked_blocked():\n    return 2\n");
    let index_before = index_bytes(&linked_root);
    let status_before = status(&linked_root);
    let error =
        commit(&linked_root, commit_params("Blocked", Some(&["pkg/core.py"]), false, false), &|| false)
            .unwrap_err();
    assert_eq!(error_kind(&error), "GitWriteDisabled", "{error}");
    assert_eq!(head_commit(&linked_root), linked_head);
    assert_eq!(index_bytes(&linked_root), index_before);
    assert_eq!(status(&linked_root), status_before);
}

/// The settings file is often not in Git, so a new worktree has none: the main
/// checkout's decides then, for branches and for commits.
#[test]
fn a_linked_worktree_without_its_own_settings_uses_the_main_ones() {
    let Some(fixture) = git_fixture() else { return };
    let main = fixture.root();
    git(&main, &["config", "user.name", "Craie Test"]);
    git(&main, &["config", "user.email", "craie@example.invalid"]);
    let away = tempfile::tempdir().unwrap();
    let linked = away.path().join("linked");
    git(&main, &["worktree", "add", "-q", "-b", "agent", &linked.to_string_lossy()]);
    let linked = core_indexer::engine::canonical_root(&linked);
    write_file(&linked.join("pkg/core.py"), "def linked():\n    return 1\n");
    let commit_it =
        |text: &str| commit(&linked, commit_params(text, Some(&["pkg/core.py"]), false, false), &|| false);
    let branch_it = |name: &str| {
        let opened = craie::embed::open_project(&linked).unwrap();
        branch_create(&opened.project, branch_params(name, None, true, false), &|| false)
    };

    // No settings anywhere.
    assert_eq!(error_kind(&commit_it("No").unwrap_err()), "GitWriteDisabled");
    assert_eq!(error_kind(&branch_it("no").unwrap_err()), "GitWriteDisabled");

    // Only the main checkout has them, and it does not have them in Git.
    write_file(&main.join(".coderadar.toml"), "[git]\nallow_write = true\n");
    let main_head = head_commit(&main);
    branch_it("agent-two").unwrap();
    commit_it("Yes").unwrap();
    assert_eq!(current_branch(&linked), "agent-two");
    assert_eq!(head_commit(&main), main_head);
    assert!(!linked.join(".coderadar.toml").exists());

    // Its own file decides once there is one.
    write_file(&linked.join(".coderadar.toml"), "[git]\nallow_write = false\n");
    write_file(&linked.join("pkg/core.py"), "def linked():\n    return 2\n");
    assert_eq!(error_kind(&commit_it("No").unwrap_err()), "GitWriteDisabled");
    assert_eq!(error_kind(&branch_it("no").unwrap_err()), "GitWriteDisabled");

    // Another repository that points at the worktree's Git folder borrows nothing.
    let stray = away.path().join("stray");
    std::fs::create_dir(&stray).unwrap();
    std::fs::copy(linked.join(".git"), stray.join(".git")).unwrap();
    assert_eq!(craie::embed::config_file_of(&stray), stray.join(".coderadar.toml"));
}

#[test]
fn commit_refusal_reaches_rpc_and_node() {
    let Some(fixture) = git_fixture() else { return };
    let root = fixture.root();
    let root_text = fixture.root_text();
    write_file(&root.join("pkg/core.py"), "def rpc_blocked():\n    return 1\n");
    let head_before = head_commit(&root);
    let index_before = index_bytes(&root);
    let status_before = status(&root);
    let refused = "GitWriteDisabled: commit is a Git write operation; set [git].allow_write = true to enable Git writes";

    let mut client = ServeClient::start(&root, &fixture.state_dir(), &[], &[]);
    let error = client
        .call(
            "craie.commit",
            json!({"root": root_text, "message": "Blocked", "paths": ["pkg/core.py"], "dry_run": false}),
        )
        .unwrap_err();
    assert_eq!(error["code"], CODERADAR_ERROR, "{error}");
    assert_eq!(error["data"]["kind"], "GitWriteDisabled", "{error}");
    assert_eq!(error["message"].as_str(), Some(refused), "{error}");
    assert!(client.finish().success());
    assert_eq!(head_commit(&root), head_before);
    assert_eq!(index_bytes(&root), index_before);
    assert_eq!(status(&root), status_before);

    let Some(nodes_fixture) = git_fixture() else { return };
    let nodes_root = nodes_fixture.root();
    let nodes_root_text = nodes_fixture.root_text();
    write_file(&nodes_root.join("pkg/core.py"), "def node_blocked():\n    return 1\n");
    let nodes_head = head_commit(&nodes_root);
    let nodes_index = index_bytes(&nodes_root);
    let nodes_status = status(&nodes_root);
    let mut node = NodeClient::start(&nodes_fixture.state_dir(), &[]);
    let mut progress = Vec::new();
    let result = node.compute(
        "craie.commit",
        1,
        json!({"root": nodes_root_text, "message": "Blocked", "paths": "pkg/core.py", "dry_run": false}),
        &mut progress,
    );
    let error = result.expect_err("commit must be refused");
    assert!(error.contains(refused), "{error}");
    let status_text = node
        .displays
        .iter()
        .rev()
        .find(|(name, _)| name == "status")
        .and_then(|(_, value)| value.as_str())
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        status_text,
        "Refused, nothing changed: commit is a Git write operation; set [git].allow_write = true to enable Git writes"
    );
    assert_eq!(head_commit(&nodes_root), nodes_head);
    assert_eq!(index_bytes(&nodes_root), nodes_index);
    assert_eq!(status(&nodes_root), nodes_status);
    assert!(node.finish().success());
}

#[test]
fn rpc_git_methods_and_nodes_work() {
    let Some(fixture) = configured() else { return };
    let root = fixture.root();
    let root_text = fixture.root_text();
    let mut client = ServeClient::start(&root, &fixture.state_dir(), &[], &[]);

    let report =
        client.call("craie.branch_create", json!({"root": root_text, "name": "api-branch"})).unwrap();
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["created"], false);
    assert!(!branch_exists(&root, "api-branch"));

    let error = client
        .call("craie.branch_create", json!({"root": root_text, "name": "--force", "dry_run": false}))
        .unwrap_err();
    assert_eq!(error["code"], INVALID_PARAMS, "{error}");
    assert_eq!(error["data"]["kind"], "InvalidRequest", "{error}");

    let report = client
        .call(
            "craie.branch_create",
            json!({"root": root_text, "name": "api-branch", "dry_run": false, "session_id": "api-test"}),
        )
        .unwrap();
    assert_eq!(report["created"], true);
    assert_eq!(report["switched"], true);
    assert_eq!(current_branch(&root), "api-branch");

    let error = client
        .call("craie.branch_create", json!({"root": root_text, "name": "api-branch", "dry_run": false}))
        .unwrap_err();
    assert_eq!(error["code"], CODERADAR_ERROR, "{error}");
    assert_eq!(error["data"]["kind"], "BranchExists", "{error}");

    let error = client.call("craie.commit", json!({"root": root_text, "message": "no paths"})).unwrap_err();
    assert_eq!(error["code"], INVALID_PARAMS, "{error}");
    assert_eq!(error["data"]["kind"], "InvalidRequest", "{error}");

    write_file(&root.join("pkg/core.py"), "def api_changed():\n    return 6\n");
    let report = client
        .call(
            "craie.commit",
            json!({
                "root": root_text,
                "message": "api commit",
                "paths": ["pkg/core.py"],
                "dry_run": false,
                "session_id": "api-test"
            }),
        )
        .unwrap();
    assert_eq!(report["committed"], true);
    assert_eq!(report["branch"], "api-branch");
    assert_eq!(report["message"], "api commit");
    assert_eq!(report["files"], json!(["pkg/core.py"]));
    let id = report["commit"].as_str().unwrap();
    assert_eq!(id.len(), 40);
    assert_eq!(head_commit(&root), id);
    assert!(client.finish().success());

    let Some(nodes_fixture) = configured() else { return };
    let root = nodes_fixture.root();
    let root_text = nodes_fixture.root_text();
    let mut node = NodeClient::start(&nodes_fixture.state_dir(), &[]);
    let mut progress = Vec::new();
    let mut instance = 0u64;
    let mut run = |node: &mut NodeClient, kind: &str, params: Json| {
        instance += 1;
        node.displays.clear();
        let result = node.compute(kind, instance, params, &mut progress);
        let status = node
            .displays
            .iter()
            .rev()
            .find(|(name, _)| name == "status")
            .and_then(|(_, value)| value.as_str())
            .unwrap_or_default()
            .to_string();
        (result, status)
    };

    let (result, status) =
        run(&mut node, "craie.branch_create", json!({"root": root_text, "name": "node-branch"}));
    let outputs = result.unwrap();
    assert!(status.starts_with("Dry run: would create branch node-branch"), "{status}");
    assert_eq!(outputs["created"], false);

    let (result, status) = run(
        &mut node,
        "craie.branch_create",
        json!({"root": root_text, "name": "node-branch", "dry_run": false}),
    );
    let outputs = result.unwrap();
    assert!(status.starts_with("Created branch node-branch"), "{status}");
    assert_eq!(outputs["switched"], true);
    assert_eq!(current_branch(&root), "node-branch");

    let (result, status) = run(
        &mut node,
        "craie.branch_create",
        json!({"root": root_text, "name": "node-branch", "dry_run": false}),
    );
    assert!(result.is_err());
    assert!(status.starts_with("Refused, nothing changed:"), "{status}");

    write_file(&root.join("pkg/core.py"), "def node_changed():\n    return 7\n");
    let before = head_commit(&root);
    let (result, status) = run(
        &mut node,
        "craie.commit",
        json!({"root": root_text, "message": "node commit", "paths": "pkg/core.py"}),
    );
    let outputs = result.unwrap();
    assert!(status.starts_with("Dry run: would commit 1 file(s) on node-branch:"), "{status}");
    assert_eq!(outputs["committed"], false);
    assert_eq!(head_commit(&root), before);

    let (result, status) = run(
        &mut node,
        "craie.commit",
        json!({"root": root_text, "message": "node commit", "paths": "pkg/core.py", "dry_run": false}),
    );
    let outputs = result.unwrap();
    assert!(status.starts_with("Committed "), "{status}");
    assert_eq!(outputs["committed"], true);
    assert_eq!(outputs["files"], json!(["pkg/core.py"]));
    assert_eq!(outputs["commit"].as_str().unwrap().len(), 40);
    assert_ne!(head_commit(&root), before);
    assert!(node.finish().success());
}
