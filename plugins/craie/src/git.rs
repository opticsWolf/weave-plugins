// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Local Git writes: creating a branch and committing.
//!
//! Both operations run the user's `git`, never a library that might differ
//! from it: branch names are checked with `git check-ref-format --branch`,
//! commits run the repository's hooks, and the configured Git author is used
//! as it is. Inputs are always fenced from Git options, and every call has a
//! time limit, never reads from a terminal and can be cancelled.

use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};

/// How often a running Git command is checked on.
const POLL: Duration = Duration::from_millis(50);
/// How long to wait for the rest of the output once Git has ended.
const DRAIN: Duration = Duration::from_secs(5);
/// Most Git commands are stopped after this long, like a GitHub CLI call.
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
/// `git commit` may run hooks that build or test, so it gets longer.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The most output kept from a command message, including a refusing hook.
const OUTPUT_LIMIT: usize = 8192;
/// How many paths go into one `git reset` call.
const RESET_CHUNK: usize = 200;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `craie.branch_create`'s parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BranchCreateParams {
    pub name: String,
    pub start_point: Option<String>,
    pub switch: bool,
    pub dry_run: bool,
    pub session_id: Option<String>,
}

impl Default for BranchCreateParams {
    fn default() -> Self {
        BranchCreateParams {
            name: String::new(),
            start_point: None,
            switch: true,
            dry_run: true,
            session_id: None,
        }
    }
}

/// `craie.commit`'s parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitParams {
    pub message: String,
    pub paths: Option<Vec<String>>,
    pub all: bool,
    pub dry_run: bool,
    pub session_id: Option<String>,
}

impl Default for CommitParams {
    fn default() -> Self {
        CommitParams { message: String::new(), paths: None, all: false, dry_run: true, session_id: None }
    }
}

/// Create a local branch, optionally switching to it.
pub fn branch_create(
    root: &Path,
    params: BranchCreateParams,
    cancelled: &dyn Fn() -> bool,
) -> Result<Json, String> {
    let BranchCreateParams { name, start_point, switch, dry_run, session_id: _ } = params;
    let git = Git::new(root, cancelled);
    ensure_repository(&git)?;
    validate_branch_name(&git, &name)?;
    let full_ref = format!("refs/heads/{name}");
    if branch_exists(&git, &full_ref)? {
        return Err(format!(
            "BranchExists: branch {name:?} already exists; choose another name or switch to it"
        ));
    }
    let start_point = start_point.as_deref().map(str::trim).filter(|text| !text.is_empty());
    let oid = resolve_start_point(&git, start_point)?;
    let created = !dry_run;
    let switched = switch && created;
    if !dry_run {
        if switch {
            let args = os_args(&["switch", "--create", &name, &oid]);
            let out = git.run("switch", &args, &[])?;
            if !out.success {
                return Err(format!("SwitchRefused: cannot switch to new branch {name:?}: {}", out.detail()));
            }
        } else {
            let args = os_args(&["branch", &name, &oid]);
            let out = git.run("branch", &args, &[])?;
            if !out.success {
                if branch_exists(&git, &full_ref)? {
                    return Err(format!("BranchExists: branch {name:?} already exists"));
                }
                return Err(format!("GitError: `git branch` failed: {}", out.detail()));
            }
        }
    }
    Ok(json!({
        "branch": name,
        "commit": oid,
        "start_point": start_point,
        "switch": switch,
        "switched": switched,
        "created": created,
        "dry_run": dry_run,
    }))
}

/// Commit the chosen paths, or all changes in the project when `all` is set.
pub fn commit(root: &Path, params: CommitParams, cancelled: &dyn Fn() -> bool) -> Result<Json, String> {
    let CommitParams { message, paths, all, dry_run, session_id: _ } = params;
    let git = Git::new(root, cancelled);
    ensure_repository(&git)?;
    if message.trim().is_empty() {
        return Err("InvalidRequest: a commit message is required".to_string());
    }
    let paths = match (&paths, all) {
        (Some(_), true) => return Err("InvalidRequest: give either paths or all: true, not both".to_string()),
        (Some(paths), false) => {
            if paths.is_empty() {
                return Err("InvalidRequest: give at least one path, or all: true".to_string());
            }
            Some(normalize_paths(root, paths)?)
        }
        (None, true) => None,
        (None, false) => {
            return Err("InvalidRequest: give paths (files or folders) or all: true; nothing is committed \
                 without them"
                .to_string())
        }
    };
    check_operation_in_progress(&git, root)?;
    let head = head_commit(&git)?;
    let branch = match current_branch(&git)? {
        Some(branch) => branch,
        None if head.is_some() => {
            return Err("DetachedHead: HEAD is detached; check out a branch before committing".to_string())
        }
        None => {
            return Err(
                "DetachedHead: HEAD is not on a branch; check out a branch before committing".to_string()
            )
        }
    };
    let index = TempPath::new("index");
    let index_value = index.path.as_os_str().to_os_string();
    let index_env = [("GIT_INDEX_FILE", index_value.clone())];
    let literal_env = [("GIT_INDEX_FILE", index_value), ("GIT_LITERAL_PATHSPECS", OsString::from("1"))];
    let mut read_tree = vec![OsString::from("read-tree")];
    match &head {
        Some(oid) => read_tree.push(OsString::from(oid)),
        None => read_tree.push(OsString::from("--empty")),
    }
    let out = git.run("read-tree", &read_tree, &index_env)?;
    if !out.success {
        return Err(format!("GitError: `git read-tree` failed: {}", out.detail()));
    }
    match &paths {
        Some(paths) => {
            let mut add = vec![OsString::from("add"), OsString::from("-A"), OsString::from("--")];
            add.extend(paths.iter().map(OsString::from));
            let out = git.run("add", &add, &literal_env)?;
            if !out.success {
                let detail = out.detail();
                if detail.contains("did not match any files") || detail.contains("pathspec") {
                    return Err(format!("InvalidRequest: cannot stage the requested path: {detail}"));
                }
                // Git refuses to add an ignored path but still adds the other
                // requested paths. The ignored ones simply stay out.
                if !detail.contains("ignored by one of your .gitignore files") {
                    return Err(format!("GitError: `git add` failed: {detail}"));
                }
            }
        }
        None => {
            let args = os_args(&["add", "-A", "--", "."]);
            let out = git.run("add", &args, &literal_env)?;
            if !out.success {
                return Err(format!("GitError: `git add` failed: {}", out.detail()));
            }
        }
    }
    let files = staged_files(&git, &head, &index_env)?;
    if files.is_empty() {
        return Err("NothingToCommit: no changes in the selected files".to_string());
    }
    if dry_run {
        return Ok(json!({
            "commit": Json::Null,
            "branch": branch,
            "message": message,
            "files": files,
            "committed": false,
            "dry_run": true,
        }));
    }
    check_author(&git)?;
    let message_file = TempPath::new("message");
    fs::write(&message_file.path, message.as_bytes())
        .map_err(|error| format!("GitError: cannot write the commit message: {error}"))?;
    let commit_args = [
        OsString::from("commit"),
        OsString::from("-F"),
        message_file.path.as_os_str().to_os_string(),
        OsString::from("--cleanup=whitespace"),
    ];
    let out = git.run_commit("commit", &commit_args, &index_env)?;
    if !out.success {
        return Err(format!("CommitRejected: the commit was not made: {}", out.detail()));
    }
    let new_oid = head_commit(&git)?
        .ok_or_else(|| "GitError: the commit finished but HEAD has no commit".to_string())?;
    // The staged list was read completely before committing, so falling back
    // to it when the post-commit list cannot be read is safe.
    let committed_files = match committed_files(&git) {
        Ok(files) if !files.is_empty() => files,
        _ => files,
    };
    update_real_index(&git, &committed_files)?;
    Ok(json!({
        "commit": new_oid,
        "branch": branch,
        "message": message,
        "files": committed_files,
        "committed": true,
        "dry_run": false,
    }))
}

/// Lexically normalise *path*, dropping `.` and collapsing `..` where possible.
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Turn the requested paths into Git paths relative to *root*, rejecting any
/// path outside the project.
fn normalize_paths(root: &Path, paths: &[String]) -> Result<Vec<String>, String> {
    let root_abs = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("GitError: cannot resolve project root: {error}"))?
            .join(root)
    };
    let root_abs = normalize_lexical(&root_abs);
    let root_canon =
        fs::canonicalize(&root_abs).map(|path| normalize_lexical(&path)).unwrap_or_else(|_| root_abs.clone());
    let mut out: Vec<String> = Vec::new();
    for raw in paths {
        if raw.is_empty() {
            return Err("InvalidRequest: a path must not be empty".to_string());
        }
        if raw.contains('\0') {
            return Err(format!("InvalidRequest: path {raw:?} contains a null byte"));
        }
        let given = Path::new(raw);
        let joined =
            if given.is_absolute() || given.has_root() { given.to_path_buf() } else { root_abs.join(given) };
        let joined = normalize_lexical(&joined);
        let relative = joined
            .strip_prefix(&root_abs)
            .or_else(|_| joined.strip_prefix(&root_canon))
            .map_err(|_| format!("InvalidRequest: path {raw:?} is outside the project root"))?
            .to_path_buf();
        if relative.as_os_str().is_empty() {
            return Err(format!(
                "InvalidRequest: path {raw:?} is the project root; list files or folders, or use all: true"
            ));
        }
        let mut parts = Vec::new();
        for component in relative.components() {
            match component {
                Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
                Component::CurDir => {}
                _ => return Err(format!("InvalidRequest: path {raw:?} is outside the project root")),
            }
        }
        if parts.is_empty() {
            return Err(format!("InvalidRequest: path {raw:?} is outside the project root"));
        }
        let normalized = parts.join("/");
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    Ok(out)
}

/// Reject control characters before a name is handed to Git.
fn check_text(what: &str, text: &str) -> Result<(), String> {
    if text.chars().any(|c| c.is_control()) {
        return Err(format!("InvalidRequest: {what} {text:?} contains a control character"));
    }
    Ok(())
}

fn ensure_repository(git: &Git) -> Result<(), String> {
    let args = os_args(&["rev-parse", "--git-dir"]);
    let out = git.run("repository check", &args, &[])?;
    if out.success {
        Ok(())
    } else {
        Err(format!("GitError: not a Git repository: {}", out.detail()))
    }
}

fn validate_branch_name(git: &Git, name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("InvalidRequest: a branch name is required".to_string());
    }
    check_text("branch name", name)?;
    if name.starts_with('-') {
        return Err(format!(
            "InvalidRequest: invalid branch name {name:?}: a branch name cannot start with '-'"
        ));
    }
    let args = os_args(&["check-ref-format", "--branch", name]);
    let out = git.run_full("check-ref-format", &args, &[])?;
    if !out.success {
        return Err(format!("InvalidRequest: invalid branch name {name:?}: {}", out.detail()));
    }
    let parsed = out.stdout.trim();
    if parsed != name {
        return Err(format!("InvalidRequest: invalid branch name {name:?}: Git reads it as {parsed:?}"));
    }
    Ok(())
}

fn branch_exists(git: &Git, full_ref: &str) -> Result<bool, String> {
    let args = os_args(&["show-ref", "--verify", "--quiet", full_ref]);
    Ok(git.run("show-ref", &args, &[])?.success)
}

fn resolve_start_point(git: &Git, start_point: Option<&str>) -> Result<String, String> {
    if let Some(point) = start_point {
        check_text("start point", point)?;
        if point.starts_with('-') {
            return Err(format!("InvalidRequest: start point {point:?} is not allowed: it starts with '-'"));
        }
        let spec = format!("{point}^{{commit}}");
        let args = os_args(&["rev-parse", "--verify", "--end-of-options", &spec]);
        let out = git.run_full("rev-parse", &args, &[])?;
        if !out.success {
            return Err(format!("InvalidRequest: start point {point:?} is not a commit: {}", out.detail()));
        }
        let oid = out.stdout.trim().to_string();
        if oid.is_empty() || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("InvalidRequest: start point {point:?} is not a commit"));
        }
        return Ok(oid);
    }
    let args = os_args(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
    let out = git.run_full("rev-parse", &args, &[])?;
    if !out.success {
        return Err(
            "InvalidRequest: cannot create a branch before the first commit (HEAD has no commit)".to_string()
        );
    }
    let oid = out.stdout.trim().to_string();
    if oid.is_empty() || !oid.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("GitError: cannot read the current commit".to_string());
    }
    Ok(oid)
}

fn head_commit(git: &Git) -> Result<Option<String>, String> {
    let args = os_args(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
    let out = git.run_full("rev-parse", &args, &[])?;
    if !out.success {
        return Ok(None);
    }
    let oid = out.stdout.trim().to_string();
    Ok((!oid.is_empty()).then_some(oid))
}

fn current_branch(git: &Git) -> Result<Option<String>, String> {
    let args = os_args(&["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let out = git.run_full("symbolic-ref", &args, &[])?;
    if !out.success {
        return Ok(None);
    }
    Ok(Some(out.stdout.trim().to_string()).filter(|name| !name.is_empty()))
}

fn git_path(git: &Git, root: &Path, name: &str) -> Result<PathBuf, String> {
    let args = os_args(&["rev-parse", "--git-path", name]);
    let out = git.run_full("rev-parse", &args, &[])?;
    if !out.success {
        return Err(format!("GitError: cannot find the Git directory: {}", out.detail()));
    }
    let path = PathBuf::from(out.stdout.trim());
    Ok(if path.is_absolute() { path } else { root.join(path) })
}

fn check_operation_in_progress(git: &Git, root: &Path) -> Result<(), String> {
    for (path, kind, name) in [
        ("MERGE_HEAD", "MergeInProgress", "merge"),
        ("CHERRY_PICK_HEAD", "CherryPickInProgress", "cherry-pick"),
        ("REVERT_HEAD", "RevertInProgress", "revert"),
    ] {
        if git_path(git, root, path)?.exists() {
            return Err(format!("{kind}: a {name} is in progress; finish or abort it before committing"));
        }
    }
    for name in ["rebase-merge", "rebase-apply"] {
        if git_path(git, root, name)?.exists() {
            return Err(
                "RebaseInProgress: a rebase is in progress; finish or abort it before committing".to_string()
            );
        }
    }
    Ok(())
}

fn check_author(git: &Git) -> Result<(), String> {
    for variable in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
        let args = os_args(&["var", variable]);
        let out = git.run("var", &args, &[])?;
        if !out.success {
            return Err(
                "GitAuthorMissing: no Git author is set; configure user.name and user.email with git config"
                    .to_string(),
            );
        }
    }
    Ok(())
}

fn parse_z(text: &str) -> Vec<String> {
    text.split('\0').filter(|item| !item.is_empty()).map(str::to_string).collect()
}

fn staged_files(
    git: &Git,
    head: &Option<String>,
    index_env: &[(&str, OsString)],
) -> Result<Vec<String>, String> {
    let out = match head {
        Some(oid) => {
            let args = os_args(&["diff", "--cached", "--name-only", "--no-renames", "--relative", "-z", oid]);
            git.run_full("diff", &args, index_env)?
        }
        None => {
            let args = os_args(&["ls-files", "--cached", "-z"]);
            git.run_full("ls-files", &args, index_env)?
        }
    };
    if !out.success {
        return Err(format!("GitError: cannot list the staged files: {}", out.detail()));
    }
    if out.stdout_truncated {
        return Err("GitError: the staged file list was not read completely".to_string());
    }
    Ok(parse_z(&out.stdout))
}

fn committed_files(git: &Git) -> Result<Vec<String>, String> {
    let args = os_args(&[
        "diff-tree",
        "--no-commit-id",
        "--name-only",
        "-r",
        "--root",
        "--no-renames",
        "--relative",
        "-z",
        "HEAD",
    ]);
    let out = git.run_full("diff-tree", &args, &[])?;
    if !out.success {
        return Err(format!("GitError: cannot list the committed files: {}", out.detail()));
    }
    if out.stdout_truncated {
        return Err("GitError: the committed file list was not read completely".to_string());
    }
    Ok(parse_z(&out.stdout))
}

fn update_real_index(git: &Git, files: &[String]) -> Result<(), String> {
    if files.is_empty() {
        return Ok(());
    }
    let env = [("GIT_LITERAL_PATHSPECS", OsString::from("1"))];
    for chunk in files.chunks(RESET_CHUNK) {
        let mut args =
            vec![OsString::from("reset"), OsString::from("-q"), OsString::from("HEAD"), OsString::from("--")];
        args.extend(chunk.iter().map(OsString::from));
        let out = git.run("reset", &args, &env)?;
        if !out.success {
            return Err(format!(
                "GitError: the commit was made but the index could not be updated: {}",
                out.detail()
            ));
        }
    }
    Ok(())
}

fn os_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// A temporary file outside the repository, removed when dropped.
struct TempPath {
    path: PathBuf,
}

impl TempPath {
    fn new(kind: &str) -> TempPath {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("craie-git-{}-{}-{kind}", std::process::id(), id));
        let _ = fs::remove_file(&path);
        TempPath { path }
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

enum Stop {
    Cancelled,
    TimedOut(Duration),
}

impl Stop {
    fn error(self, label: &str) -> String {
        match self {
            Stop::Cancelled => format!("Cancelled: `git {label}` was cancelled"),
            Stop::TimedOut(limit) => format!(
                "GitTimeout: `git {label}` did not finish within {} s and was stopped",
                limit.as_secs()
            ),
        }
    }
}

struct Output {
    success: bool,
    stdout: String,
    stdout_truncated: bool,
    stderr: String,
}

impl Output {
    fn detail(&self) -> String {
        let mut parts = Vec::new();
        let stderr = self.stderr.trim();
        let stdout = self.stdout.trim();
        if !stderr.is_empty() {
            parts.push(stderr);
        }
        if !stdout.is_empty() {
            parts.push(stdout);
        }
        let text = parts.join("\n");
        if text.is_empty() {
            "no error message".to_string()
        } else {
            text
        }
    }
}

struct Capped {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Capped {
    fn empty() -> Capped {
        Capped { bytes: Vec::new(), truncated: false }
    }

    fn push(&mut self, chunk: &[u8], limit: Option<usize>) {
        let Some(limit) = limit else {
            self.bytes.extend_from_slice(chunk);
            return;
        };
        if chunk.len() >= limit {
            self.truncated = self.truncated || !self.bytes.is_empty() || chunk.len() > limit;
            self.bytes.clear();
            self.bytes.extend_from_slice(&chunk[chunk.len() - limit..]);
            return;
        }
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > limit {
            let drop = self.bytes.len() - limit;
            self.bytes.drain(..drop);
            self.truncated = true;
        }
    }

    fn text(&self) -> String {
        let text = String::from_utf8_lossy(&self.bytes).into_owned();
        if self.truncated {
            format!("... (earlier output omitted)\n{text}")
        } else {
            text
        }
    }
}

/// Read a pipe to its end; `limit` keeps the tail of a message, while `None`
/// keeps all of it for output that is parsed.
fn drain(
    pipe: Option<impl Read + Send + 'static>,
    limit: Option<usize>,
) -> mpsc::Receiver<Result<Capped, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut capped = Capped::empty();
        if let Some(mut pipe) = pipe {
            let mut buffer = [0u8; 4096];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => capped.push(&buffer[..read], limit),
                    Err(error) => {
                        let _ = tx.send(Err(error.to_string()));
                        return;
                    }
                }
            }
        }
        let _ = tx.send(Ok(capped));
    });
    rx
}

struct Git<'a> {
    root: PathBuf,
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a> Git<'a> {
    fn new(root: &Path, cancelled: &'a dyn Fn() -> bool) -> Git<'a> {
        Git { root: root.to_path_buf(), cancelled }
    }

    fn run(&self, label: &str, args: &[OsString], envs: &[(&str, OsString)]) -> Result<Output, String> {
        self.run_with(label, args, envs, false, GIT_TIMEOUT)
    }

    fn run_full(&self, label: &str, args: &[OsString], envs: &[(&str, OsString)]) -> Result<Output, String> {
        self.run_with(label, args, envs, true, GIT_TIMEOUT)
    }

    fn run_commit(
        &self,
        label: &str,
        args: &[OsString],
        envs: &[(&str, OsString)],
    ) -> Result<Output, String> {
        self.run_with(label, args, envs, false, COMMIT_TIMEOUT)
    }

    fn run_with(
        &self,
        label: &str,
        args: &[OsString],
        envs: &[(&str, OsString)],
        full_stdout: bool,
        limit: Duration,
    ) -> Result<Output, String> {
        let started = Instant::now();
        if (self.cancelled)() {
            return Err(Stop::Cancelled.error(label));
        }
        let mut command = Command::new("git");
        command
            .args(args)
            .current_dir(&self.root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GIT_EDITOR", "true")
            .env("EDITOR", "true")
            .env("VISUAL", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .env("GIT_MERGE_AUTOEDIT", "no")
            .env("GIT_PAGER", "cat")
            .env("PAGER", "cat")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in envs {
            command.env(key, value);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "GitUnavailable: `git` was not found; install Git and put it on PATH".to_string()
            } else {
                format!("GitUnavailable: could not start `git`: {error}")
            }
        })?;
        let stdout = drain(child.stdout.take(), (!full_stdout).then_some(OUTPUT_LIMIT));
        let stderr = drain(child.stderr.take(), Some(OUTPUT_LIMIT));
        let mut stopped = None;
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("GitError: `git {label}` did not finish: {error}"))?
            {
                break status;
            }
            if (self.cancelled)() {
                stopped = Some(Stop::Cancelled);
                let _ = child.kill();
                break child
                    .wait()
                    .map_err(|error| format!("GitError: `git {label}` did not finish: {error}"))?;
            }
            if started.elapsed() >= limit {
                stopped = Some(Stop::TimedOut(limit));
                let _ = child.kill();
                break child
                    .wait()
                    .map_err(|error| format!("GitError: `git {label}` did not finish: {error}"))?;
            }
            std::thread::sleep(POLL);
        };
        if let Some(stop) = stopped.filter(|_| !status.success()) {
            return Err(stop.error(label));
        }
        let stdout = match stdout.recv_timeout(DRAIN) {
            Ok(Ok(captured)) => captured,
            Ok(Err(error)) => {
                return Err(format!("GitError: cannot read `git {label}` stdout: {error}"));
            }
            Err(_) if full_stdout => {
                return Err(format!(
                    "GitError: `git {label}` stdout did not finish; its output may be incomplete"
                ));
            }
            Err(_) => Capped::empty(),
        };
        let stderr = match stderr.recv_timeout(DRAIN) {
            Ok(Ok(captured)) => captured,
            Ok(Err(error)) => {
                return Err(format!("GitError: cannot read `git {label}` stderr: {error}"));
            }
            Err(_) => Capped::empty(),
        };
        Ok(Output {
            success: status.success(),
            stdout: stdout.text(),
            stdout_truncated: stdout.truncated,
            stderr: stderr.text(),
        })
    }
}
