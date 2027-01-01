// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The `craie.*` method table (§10.2, §10.3): one table for service mode,
//! standalone `serve` mode and the node kinds, so they cannot drift.
//!
//! Params and results are `coderadar::api`'s serde types: every method takes
//! `root` plus the fields of its CodeRadar parameter struct (absent fields
//! take the struct's defaults, so mutations default to `dry_run: true`), and
//! returns the API's `Row` or `Vec<Row>` unchanged.
//!
//! Reads run concurrently on one project. Mutations and reindexes take the
//! project's write lock, so they serialize per project and never block a read.
//! GitHub filing takes no lock: it changes no source file or graph, and `gh`
//! can be slow on the network, which must not hold up a reindex or a mutation.
//! `craie.reindex` runs on a worker that holds its own project handle: the
//! call reports progress and returns as soon as it is cancelled (`rpc_cancel`
//! or `$/cancelRequest`). A cancel that arrives while the reindex is still
//! queued behind another write skips it; one that arrives after CodeRadar has
//! started building lets that build finish and publish atomically, because a
//! reindex has no safe midpoint.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use coderadar::api::{
    AffectedParams, AnnotationHistoryParams, AnnotationsOnParams, AsOfParams, CalleesParams, CallersParams,
    ChangesBetweenParams, CommentHistoryParams, CommentsOnParams, ComputeEmbeddingsParams, CouplingParams,
    CreateEntityParams, CyclesParams, DeadCodeParams, DiagnoseParams, EmbeddingQuery, ExploreParams,
    FindClonesParams, FindScaffoldingParams, GetSmellsParams, GitBranchesParams, GitDiffParams,
    GitHeadParams, GitIsCleanParams, IssueCreateParams, IssueDraftParams, IssueFromDiffParams,
    ModuleChildrenParams, NodeParams, OpenItemsParams, PrBriefParams, PrCheckParams, PrCreateParams, Project,
    QueryParams, ReindexParams, RenameParams, ReplaceBodyParams, ResolveParams, SearchHybridParams,
    SearchParams, SearchSimilarParams, StatusParams, TraverseParams, UpdateFileParams, UpdateSignatureParams,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value as Json};

use crate::git::{BranchCreateParams, CommitParams};
use crate::registry::{self, Registry};
use crate::workflow::{self, WorkflowParams};

/// JSON-RPC: unknown method.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC: invalid params (also CodeRadar's `InvalidRequest`).
pub const INVALID_PARAMS: i64 = -32602;
/// JSON-RPC: internal error (a handler panicked).
pub const INTERNAL_ERROR: i64 = -32603;
/// A CodeRadar error other than `InvalidRequest`; `data.kind` names it.
pub const CODERADAR_ERROR: i64 = -32000;
/// The call was cancelled (LSP's `RequestCancelled`).
pub const CANCELLED: i64 = -32800;

/// How a method touches its project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Runs concurrently with every other read and with writes.
    Read,
    /// Takes the project's write lock (mutations).
    Write,
    /// Takes the write lock on a cancellable worker with progress.
    Reindex,
    /// Can post outside the machine (GitHub filing); takes no lock.
    Publish,
    /// Touches no project (`craie.ping`, `craie.methods`, `craie.projects`).
    Meta,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::Write => "write",
            Access::Reindex => "reindex",
            Access::Publish => "publish",
            Access::Meta => "meta",
        }
    }
}

/// The result's shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// One CodeRadar row or report object.
    Row,
    /// A list of rows.
    Rows,
}

/// Runs a method; the last argument says whether the caller cancelled.
pub type Call = fn(&Project, Json, &dyn Fn() -> bool) -> Result<Json, String>;

/// One `craie.*` method.
pub struct Method {
    pub name: &'static str,
    /// The `coderadar::api` (or `core_indexer::api`) function behind it.
    pub api: &'static str,
    pub access: Access,
    pub shape: Shape,
    pub summary: &'static str,
    /// The parameter type's serde defaults, as JSON.
    pub defaults: fn() -> Json,
    /// JSON types for fields whose default is `null` (an `Option`) or whose
    /// default does not show the whole type.
    pub hints: &'static [(&'static str, &'static str)],
    /// Fields a useful call must set.
    pub required: &'static [&'static str],
    /// Decode the params and call the project. The last argument says whether
    /// the caller cancelled; only filing asks it, to stop a running `gh`.
    pub call: Call,
    /// Decode the params only (contract tests).
    pub check: fn(Json) -> Result<(), String>,
}

fn decode<T: serde::de::DeserializeOwned>(params: Json) -> Result<T, String> {
    serde_json::from_value(params).map_err(|err| format!("InvalidRequest: {err}"))
}

fn encode<T: Serialize>(value: T) -> Json {
    serde_json::to_value(value).unwrap_or(Json::Null)
}

/// `craie.search`: CodeRadar's `SearchParams` plus a ranking `mode`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CraieSearchParams {
    #[serde(flatten)]
    pub search: SearchParams,
    /// `keyword` (CodeRadar's symbol search, the default), `semantic`
    /// (embedding search over embroider's HTTP lane) or `hybrid`.
    #[serde(default = "keyword")]
    pub mode: String,
}

fn keyword() -> String {
    "keyword".to_string()
}

impl Default for CraieSearchParams {
    fn default() -> Self {
        CraieSearchParams { search: SearchParams::default(), mode: keyword() }
    }
}

/// `craie.history` and `craie.blame`: one file, relative to the root.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileParams {
    pub file: String,
}

/// Validate `craie.search`'s `mode` token.
pub fn validate_search_mode(mode: &str) -> Result<&str, String> {
    match mode.trim() {
        "" | "keyword" => Ok("keyword"),
        "semantic" => Ok("semantic"),
        "hybrid" => Ok("hybrid"),
        other => Err(format!("InvalidRequest: mode is keyword, semantic or hybrid, not {other:?}")),
    }
}

/// Run `craie.search` on a project.
pub fn search(project: &Project, params: CraieSearchParams) -> Result<Json, String> {
    let CraieSearchParams { search, mode } = params;
    match validate_search_mode(&mode)? {
        "keyword" => project.search(search).map(encode),
        "semantic" => project
            .search_similar(SearchSimilarParams {
                query: EmbeddingQuery::Text(search.query),
                top_k: search.top_k,
            })
            .map(encode),
        _ => project
            .search_hybrid(SearchHybridParams {
                query: EmbeddingQuery::Text(search.query.clone()),
                top_k: search.top_k,
                query_text: search.query,
            })
            .map(encode),
    }
}

macro_rules! api {
    ($name:literal, $access:ident, $shape:ident, $method:ident, $params:ty, $summary:literal
     $(, required = [$($req:literal),*])? $(, hints = [$(($field:literal, $ty:literal)),*])?) => {
        Method {
            name: $name,
            api: concat!("coderadar::api::Project::", stringify!($method)),
            access: Access::$access,
            shape: Shape::$shape,
            summary: $summary,
            defaults: || encode(<$params>::default()),
            hints: &[$($(($field, $ty)),*)?],
            required: &[$($($req),*)?],
            call: |project, params, _| {
                let params: $params = decode(params)?;
                project.$method(params).map(encode)
            },
            check: |params| decode::<$params>(params).map(|_| ()),
        }
    };
}

/// A PR or issue report: CodeRadar's options plus `format`, run with the
/// project's own configuration (see [`crate::workflow`]).
macro_rules! workflow {
    ($name:literal, $function:ident, $params:ty, $summary:literal,
     hints = [$(($field:literal, $ty:literal)),*]) => {
        Method {
            name: $name,
            api: concat!("core_indexer::workflow::build_", stringify!($function), "_with_config"),
            access: Access::Read,
            shape: Shape::Row,
            summary: $summary,
            defaults: || encode(WorkflowParams::<$params>::default()),
            hints: &[$(($field, $ty)),*],
            required: &[],
            call: |project, params, _| workflow::$function(project, decode(params)?),
            check: |params| decode::<WorkflowParams<$params>>(params).map(|_| ()),
        }
    };
}

/// GitHub filing: CodeRadar's options (`dry_run` defaults to true), run with
/// the project's own configuration (see [`crate::workflow`]).
macro_rules! filing {
    ($name:literal, $function:ident, $builder:literal, $params:ty, $summary:literal,
     hints = [$(($field:literal, $ty:literal)),*]) => {
        Method {
            name: $name,
            api: concat!("core_indexer::workflow::", $builder),
            access: Access::Publish,
            shape: Shape::Row,
            summary: $summary,
            defaults: || encode(<$params>::default()),
            hints: &[$(($field, $ty)),*],
            required: &[],
            call: |project, params, cancelled| workflow::$function(project, decode(params)?, cancelled),
            check: |params| decode::<$params>(params).map(|_| ()),
        }
    };
}

fn meta(name: &'static str, summary: &'static str) -> Method {
    Method {
        name,
        api: "craie",
        access: Access::Meta,
        shape: Shape::Row,
        summary,
        defaults: || json!({}),
        hints: &[],
        required: &[],
        call: |_, _, _| Err("EngineError: meta methods are answered by the dispatcher".to_string()),
        check: |_| Ok(()),
    }
}

static METHODS: LazyLock<Vec<Method>> = LazyLock::new(|| {
    vec![
        // ── Find symbols and code ────────────────────────────────────────
        Method {
            name: "craie.search",
            api: "coderadar::api::Project::search (mode semantic -> search_similar, hybrid -> search_hybrid)",
            access: Access::Read,
            shape: Shape::Rows,
            summary:
                "Keyword search over symbols; mode semantic or hybrid ranks with embroider's HTTP embeddings.",
            defaults: || encode(CraieSearchParams::default()),
            hints: &[("kind", "string")],
            required: &["query"],
            call: |project, params, _| search(project, decode(params)?),
            check: |params| decode::<CraieSearchParams>(params).map(|_| ()),
        },
        api!(
            "craie.search_similar",
            Read,
            Rows,
            search_similar,
            SearchSimilarParams,
            "Semantic (embedding) search by text or vector.",
            required = ["query"],
            hints = [("query", "string|array<number>")]
        ),
        api!(
            "craie.search_hybrid",
            Read,
            Rows,
            search_hybrid,
            SearchHybridParams,
            "Hybrid keyword and vector search.",
            required = ["query"],
            hints = [("query", "string|array<number>")]
        ),
        api!(
            "craie.explore",
            Read,
            Row,
            explore,
            ExploreParams,
            "Explore the code graph around symbols or a question.",
            hints = [("symbols", "array<string>")]
        ),
        api!(
            "craie.node",
            Read,
            Row,
            node,
            NodeParams,
            "Full details for one entity.",
            required = ["entity_id"]
        ),
        api!(
            "craie.resolve",
            Read,
            Row,
            resolve,
            ResolveParams,
            "Resolve a name against indexed entities.",
            required = ["name"]
        ),
        api!(
            "craie.query",
            Read,
            Rows,
            query,
            QueryParams,
            "Run a structured CodeRadar query.",
            required = ["query"]
        ),
        api!(
            "craie.module_children",
            Read,
            Row,
            module_children,
            ModuleChildrenParams,
            "Children of a module.",
            required = ["module_id"]
        ),
        // ── Call graph and blast radius ──────────────────────────────────
        api!(
            "craie.callers",
            Read,
            Rows,
            callers,
            CallersParams,
            "Direct callers of an entity.",
            required = ["entity_id"]
        ),
        api!(
            "craie.callees",
            Read,
            Rows,
            callees,
            CalleesParams,
            "Direct callees of an entity.",
            required = ["entity_id"]
        ),
        api!(
            "craie.affected",
            Read,
            Row,
            affected,
            AffectedParams,
            "Blast radius of an entity (transitive callers).",
            required = ["entity_id"]
        ),
        api!(
            "craie.traverse",
            Read,
            Row,
            traverse,
            TraverseParams,
            "Breadth-first traversal over call/import edges.",
            required = ["entity_id"],
            hints = [("edge_kinds", "array<string>")]
        ),
        api!("craie.diagnose", Read, Row, diagnose, DiagnoseParams, "Unresolved calls and ambiguous bases."),
        // ── Quality reports ──────────────────────────────────────────────
        api!(
            "craie.smells",
            Read,
            Rows,
            get_smells,
            GetSmellsParams,
            "Code smell findings.",
            hints = [("entity_id", "string"), ("rule_id", "string")]
        ),
        api!("craie.dead_code", Read, Rows, dead_code, DeadCodeParams, "Dead-code findings."),
        api!("craie.clones", Read, Rows, find_clones, FindClonesParams, "Clone groups."),
        api!(
            "craie.scaffolding",
            Read,
            Rows,
            find_scaffolding,
            FindScaffoldingParams,
            "Scaffolding debt (and optional secrets)."
        ),
        api!(
            "craie.cycles",
            Read,
            Rows,
            cycles,
            CyclesParams,
            "Call-edge strongly connected components (file, function or type level)."
        ),
        api!(
            "craie.coupling",
            Read,
            Rows,
            coupling,
            CouplingParams,
            "Function hubs and per-type coupling.",
            hints = [("types", "string")]
        ),
        // ── Annotations, open items, history and blame ───────────────────
        api!(
            "craie.annotations",
            Read,
            Row,
            annotations_on,
            AnnotationsOnParams,
            "Annotations on a target concept.",
            required = ["target"]
        ),
        api!(
            "craie.comments",
            Read,
            Row,
            comments_on,
            CommentsOnParams,
            "Comments on a target concept.",
            required = ["target"]
        ),
        api!(
            "craie.annotation_history",
            Read,
            Row,
            annotation_history,
            AnnotationHistoryParams,
            "Version history of one annotation.",
            required = ["id"]
        ),
        api!(
            "craie.comment_history",
            Read,
            Row,
            comment_history,
            CommentHistoryParams,
            "Version history of one comment.",
            required = ["id"]
        ),
        api!(
            "craie.open_items",
            Read,
            Row,
            open_items,
            OpenItemsParams,
            "Unchecked annotation and comment task items.",
            hints = [("scope", "string")]
        ),
        Method {
            name: "craie.history",
            api: "core_indexer::api::history_of_git",
            access: Access::Read,
            shape: Shape::Row,
            summary: "The Git content history of one file under the root.",
            defaults: || encode(FileParams::default()),
            hints: &[],
            required: &["file"],
            call: |project, params, _| {
                let params: FileParams = decode(params)?;
                core_indexer::api::history_of_git(&project.root(), &params.file)
            },
            check: |params| decode::<FileParams>(params).map(|_| ()),
        },
        Method {
            name: "craie.blame",
            api: "core_indexer::api::git_blame",
            access: Access::Read,
            shape: Shape::Rows,
            summary: "Git blame rows ({line, count, author, commit}) for one file under the root.",
            defaults: || encode(FileParams::default()),
            hints: &[],
            required: &["file"],
            call: |project, params, _| {
                let params: FileParams = decode(params)?;
                core_indexer::api::git_blame(&project.root().to_string_lossy(), &params.file)
            },
            check: |params| decode::<FileParams>(params).map(|_| ()),
        },
        api!(
            "craie.as_of",
            Read,
            Row,
            as_of,
            AsOfParams,
            "Entity lookup as of a point in history.",
            hints = [("symbols", "array<string>"), ("at", "string")]
        ),
        api!(
            "craie.changes_between",
            Read,
            Row,
            changes_between,
            ChangesBetweenParams,
            "Changes between two timestamps.",
            required = ["t1", "t2"],
            hints = [("scope", "string")]
        ),
        // ── Git reads ────────────────────────────────────────────────────
        api!("craie.head", Read, Row, head, GitHeadParams, "The checked-out branch and commit."),
        api!(
            "craie.is_clean",
            Read,
            Row,
            is_clean,
            GitIsCleanParams,
            "Whether the working tree is clean, with its changed files."
        ),
        api!(
            "craie.diff",
            Read,
            Row,
            diff,
            GitDiffParams,
            "Files changed between two revisions.",
            hints = [("old", "string"), ("new", "string")]
        ),
        api!(
            "craie.branches",
            Read,
            Rows,
            branches,
            GitBranchesParams,
            "Local and remote-tracking branches, compared with a parent branch.",
            hints = [("parent_ref", "string")]
        ),
        // ── Git writes (dry_run defaults to true) ──
        Method {
            name: "craie.branch_create",
            api: "coderadar::api::Project::git_branch_create, git_switch",
            access: Access::Write,
            shape: Shape::Row,
            summary: "Create a local branch from the current commit or a start point, and optionally switch to it; applying needs [git].allow_write = true in the project's .coderadar.toml (plan, or apply with dry_run false).",
            defaults: || encode(BranchCreateParams::default()),
            hints: &[("start_point", "string"), ("session_id", "string")],
            required: &["name"],
            call: |project, params, cancelled| {
                let params: BranchCreateParams = decode(params)?;
                crate::git::branch_create(project, params, cancelled)
            },
            check: |params| decode::<BranchCreateParams>(params).map(|_| ()),
        },
        Method {
            name: "craie.commit",
            api: "craie::git::commit",
            access: Access::Write,
            shape: Shape::Row,
            summary: "Commit the listed files or folders, or all changes in the project when all is true; runs Git hooks and uses the configured author. Applying needs [git].allow_write = true in the project's .coderadar.toml (plan, or apply with dry_run false).",
            defaults: || encode(CommitParams::default()),
            hints: &[("paths", "array<string>"), ("session_id", "string")],
            required: &["message"],
            call: |project, params, cancelled| {
                let params: CommitParams = decode(params)?;
                crate::git::commit(&project.root(), params, cancelled)
            },
            check: |params| decode::<CommitParams>(params).map(|_| ()),
        },
        // ── Pull requests and issues (offline; format markdown renders the report) ──
        workflow!(
            "craie.pr_brief",
            pr_brief,
            PrBriefParams,
            "What a branch changes: entities, public API, blast radius, call graph and suggested reviewers.",
            hints = [("base", "string"), ("head", "string"), ("exclude_authors", "array<string>")]
        ),
        workflow!(
            "craie.pr_check",
            pr_check,
            PrCheckParams,
            "Check a branch against the repository's [pr.check] rules.",
            hints = [("base", "string"), ("head", "string")]
        ),
        workflow!(
            "craie.issue_draft",
            issue_draft,
            IssueDraftParams,
            "Draft an issue about symbols, file lines, paths or a stack trace; needs at least one of them.",
            hints = [
                ("symbols", "array<string>"),
                ("at", "array<string>"),
                ("paths", "array<string>"),
                ("trace", "string"),
                ("exclude_authors", "array<string>")
            ]
        ),
        workflow!(
            "craie.issue_from_diff",
            issue_from_diff,
            IssueFromDiffParams,
            "One issue draft per craie.pr_check finding; draft takes craie.issue_draft's options.",
            hints = [("base", "string"), ("head", "string")]
        ),
        // ── GitHub filing (dry_run defaults to true; runs the user's gh) ──
        filing!(
            "craie.issue_create",
            issue_create,
            "create_issue_cancellable",
            IssueCreateParams,
            "File an issue on GitHub through the user's gh; draft takes craie.issue_draft's options and needs a target. A dry run unless dry_run is false, which posts publicly and needs [github] allow_create in the project's .coderadar.toml.",
            hints = [("title", "string"), ("body", "string"), ("labels", "array<string>"), ("repo", "string")]
        ),
        filing!(
            "craie.pr_create",
            pr_create,
            "create_pr_cancellable",
            PrCreateParams,
            "Open a pull request on GitHub through the user's gh, with the PR brief as its description; brief takes craie.pr_brief's options. A dry run unless dry_run is false, which posts publicly, needs [github] allow_create and an already pushed branch.",
            hints = [("title", "string"), ("body", "string"), ("labels", "array<string>"), ("repo", "string")]
        ),
        // ── Index ────────────────────────────────────────────────────────
        api!("craie.status", Read, Row, status, StatusParams, "Index and store status for the project."),
        api!(
            "craie.reindex",
            Reindex,
            Row,
            reindex,
            ReindexParams,
            "Rebuild or refresh the index; reports progress, returns -32800 promptly on cancel while an already-started build finishes under its write lock."
        ),
        api!(
            "craie.compute_embeddings",
            Reindex,
            Row,
            compute_embeddings,
            ComputeEmbeddingsParams,
            "Compute and store embeddings (over embroider's HTTP lane when configured); returns -32800 promptly on cancel while an already-started run finishes under its write lock."
            , hints = [("model_name", "string")]
        ),
        // ── Mutations (dry_run defaults to true; session_id flows into provenance) ──
        api!(
            "craie.replace_body",
            Write,
            Row,
            replace_body,
            ReplaceBodyParams,
            "Replace one function or method body (plan, or apply with dry_run false).",
            required = ["entity_id", "new_body"],
            hints = [("expected_hash", "string"), ("session_id", "string")]
        ),
        api!(
            "craie.update_signature",
            Write,
            Row,
            update_signature,
            UpdateSignatureParams,
            "Update one function or method signature (plan or apply).",
            required = ["entity_id", "new_signature"],
            hints = [("session_id", "string")]
        ),
        api!(
            "craie.rename",
            Write,
            Row,
            rename,
            RenameParams,
            "Rename one entity (plan or apply).",
            required = ["entity_id", "new_name"],
            hints = [("session_id", "string")]
        ),
        api!(
            "craie.create_entity",
            Write,
            Row,
            create_entity,
            CreateEntityParams,
            "Create a new entity in a file (plan or apply).",
            required = ["file_path", "language", "kind", "name", "body"],
            hints = [("decorators", "array<string>"), ("signature", "string"), ("session_id", "string")]
        ),
        api!(
            "craie.update_file",
            Write,
            Row,
            update_file,
            UpdateFileParams,
            "Sync one file into the graph, or drop it when absent.",
            required = ["file_path"],
            hints = [("content", "string"), ("session_id", "string")]
        ),
        // ── Craie itself ─────────────────────────────────────────────────
        meta("craie.ping", "Liveness check."),
        meta("craie.methods", "The craie-rpc-1 contract: every method with its parameter schema."),
        meta("craie.projects", "The projects this process holds, with users and idle time."),
    ]
});

/// Every `craie.*` method, in contract order.
pub fn methods() -> &'static [Method] {
    &METHODS
}

/// Look a method up by name.
pub fn method(name: &str) -> Option<&'static Method> {
    METHODS.iter().find(|method| method.name == name)
}

/// What a running call reports to and learns from its caller.
pub trait CallHost {
    /// Whether the caller cancelled the call.
    fn cancelled(&self) -> bool;
    /// Progress of a long call (`craie.reindex`, `craie.compute_embeddings`).
    fn progress(&mut self, _done: f32, _message: &str) {}
}

/// A host with only a cancellation flag (service-mode RPC: weave-node 2.0
/// has no RPC progress frame, so progress is dropped).
pub struct FlagHost<'a>(pub &'a AtomicBool);

impl CallHost for FlagHost<'_> {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl CallHost for weave_node::Ctx<'_> {
    fn cancelled(&self) -> bool {
        weave_node::Ctx::cancelled(self)
    }
    fn progress(&mut self, done: f32, message: &str) {
        self.progress_labeled(done, message);
    }
}

/// A JSON-RPC error object.
pub fn error(code: i64, message: impl Into<String>) -> Json {
    json!({"code": code, "message": message.into()})
}

/// Map a CodeRadar error string (`"Kind: message"`) to a JSON-RPC error.
pub fn api_error(message: String) -> Json {
    let kind = message
        .split_once(':')
        .map(|(kind, _)| kind.trim())
        .filter(|kind| !kind.is_empty() && kind.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_string);
    let code = match kind.as_deref() {
        Some("InvalidRequest") => INVALID_PARAMS,
        Some("Cancelled") => CANCELLED,
        _ => CODERADAR_ERROR,
    };
    let mut value = error(code, message);
    if let Some(kind) = kind {
        value["data"] = json!({"kind": kind});
    }
    value
}

fn cancelled(name: &str) -> Json {
    error(CANCELLED, format!("{name} cancelled"))
}

/// Split `root` out of *params*: the explicit root, else *default_root*.
fn split_root(name: &str, params: &Json, default_root: Option<&Path>) -> Result<(PathBuf, Json), Json> {
    let mut object = match params {
        Json::Null => Map::new(),
        Json::Object(object) => object.clone(),
        _ => return Err(error(INVALID_PARAMS, format!("{name}: params must be a JSON object"))),
    };
    let root = match object.remove("root") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) if text.trim().is_empty() => None,
        Some(Json::String(text)) => Some(PathBuf::from(text.trim())),
        Some(other) => {
            return Err(error(INVALID_PARAMS, format!("{name}: 'root' must be a path string, got {other}")))
        }
    };
    let root = root
        .or_else(|| default_root.map(Path::to_path_buf))
        .ok_or_else(|| error(INVALID_PARAMS, format!("{name} needs 'root' (the project directory)")))?;
    Ok((root, Json::Object(object)))
}

/// Dispatch one `craie.*` call against *registry*.
///
/// *default_root* is `serve --root`'s root, used when a call names none.
pub fn dispatch(
    registry: &Registry,
    name: &str,
    params: &Json,
    default_root: Option<&Path>,
    host: &mut dyn CallHost,
) -> Result<Json, Json> {
    let method =
        method(name).ok_or_else(|| error(METHOD_NOT_FOUND, format!("unknown craie RPC method '{name}'")))?;
    match method.name {
        "craie.ping" => {
            return Ok(json!({"pong": true, "engine": "craie", "version": env!("CARGO_PKG_VERSION")}))
        }
        "craie.methods" => return Ok(crate::contract::generate()),
        "craie.projects" => {
            let stats = registry.stats();
            return Ok(json!({
                "idle_ms": registry.idle().as_millis() as u64,
                "projects": registry.list(),
                "loads": stats.loads.load(Ordering::SeqCst),
                "evictions": stats.evictions.load(Ordering::SeqCst),
            }));
        }
        _ => {}
    }
    let (root, params) = split_root(name, params, default_root)?;
    if host.cancelled() {
        return Err(cancelled(name));
    }
    let handle = registry.acquire(&root).map_err(api_error)?;
    match method.access {
        Access::Read | Access::Meta => {
            (method.call)(handle.project(), params, &|| host.cancelled()).map_err(api_error)
        }
        Access::Publish => {
            // Opening the project can take a while: a call cancelled in the
            // meantime must not post. While `gh` runs, it checks this flag too.
            if host.cancelled() {
                return Err(cancelled(name));
            }
            (method.call)(handle.project(), params, &|| host.cancelled()).map_err(api_error)
        }
        Access::Write => {
            let _write = handle.write();
            if host.cancelled() {
                return Err(cancelled(name));
            }
            (method.call)(handle.project(), params, &|| host.cancelled()).map_err(api_error)
        }
        Access::Reindex => run_long(registry, method, handle, params, host),
    }
}

enum Event {
    Progress(f32, &'static str),
    Done(Result<Json, String>),
}

/// Run a reindex-class call on a tracked worker holding its own handle,
/// forwarding progress and returning early on cancellation.
fn run_long(
    registry: &Registry,
    method: &'static Method,
    handle: registry::Handle,
    params: Json,
    host: &mut dyn CallHost,
) -> Result<Json, Json> {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Event>();
    let worker_stop = Arc::clone(&stop);
    let label = if method.name == "craie.compute_embeddings" { "embedding" } else { "indexing" };
    host.progress(0.0, "waiting for the project's write lock");
    let spawned = std::thread::Builder::new().name("craie-reindex".to_string()).spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if worker_stop.load(Ordering::Acquire) {
                return None;
            }
            let _write = handle.write();
            if worker_stop.load(Ordering::Acquire) {
                return None;
            }
            let _ = tx.send(Event::Progress(0.1, label));
            Some((method.call)(handle.project(), params, &|| worker_stop.load(Ordering::Acquire)))
        }));
        let result = match result {
            Ok(Some(result)) => result,
            Ok(None) => return,
            Err(_) => Err(format!("EngineError: {} panicked", method.name)),
        };
        let _ = tx.send(Event::Done(result));
    });
    let worker = match spawned {
        Ok(worker) => worker,
        Err(err) => {
            return Err(error(INTERNAL_ERROR, format!("cannot start the {} worker: {err}", method.name)));
        }
    };
    registry.track_worker(Arc::clone(&stop), worker);
    loop {
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Event::Progress(done, message)) => host.progress(done, message),
            Ok(Event::Done(result)) => {
                host.progress(1.0, "done");
                return result.map_err(api_error);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if host.cancelled() {
                    stop.store(true, Ordering::Release);
                    return Err(cancelled(method.name));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(cancelled(method.name));
            }
        }
    }
}

/// The service-mode RPC handler (`plugin_common::service::ServiceConfig::rpc`).
pub fn service_rpc(name: &str, params: &Json, cancel: &AtomicBool) -> Result<Json, Json> {
    dispatch(registry::global(), name, params, None, &mut FlagHost(cancel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_names_are_unique_and_namespaced() {
        let mut seen = std::collections::BTreeSet::new();
        for method in methods() {
            assert!(method.name.starts_with("craie."), "{}", method.name);
            assert!(seen.insert(method.name), "duplicate {}", method.name);
        }
        for required in [
            "craie.search",
            "craie.explore",
            "craie.callers",
            "craie.callees",
            "craie.affected",
            "craie.smells",
            "craie.dead_code",
            "craie.clones",
            "craie.cycles",
            "craie.coupling",
            "craie.annotations",
            "craie.open_items",
            "craie.history",
            "craie.blame",
            "craie.pr_brief",
            "craie.pr_check",
            "craie.issue_draft",
            "craie.issue_from_diff",
            "craie.issue_create",
            "craie.pr_create",
            "craie.branch_create",
            "craie.commit",
            "craie.status",
            "craie.reindex",
            "craie.replace_body",
            "craie.update_signature",
            "craie.rename",
            "craie.create_entity",
        ] {
            assert!(method(required).is_some(), "{required} missing");
        }
    }

    #[test]
    fn mutations_default_to_dry_run() {
        for method in methods().iter().filter(|m| m.access == Access::Write) {
            let defaults = (method.defaults)();
            if let Some(dry_run) = defaults.get("dry_run") {
                assert_eq!(dry_run, &json!(true), "{}", method.name);
                assert!(defaults.get("session_id").is_some(), "{} takes session_id", method.name);
            }
        }
    }

    #[test]
    fn filing_defaults_to_dry_run() {
        let filing: Vec<&str> =
            methods().iter().filter(|m| m.access == Access::Publish).map(|m| m.name).collect();
        assert_eq!(filing, ["craie.issue_create", "craie.pr_create"]);
        for name in filing {
            assert_eq!((method(name).unwrap().defaults)()["dry_run"], json!(true), "{name}");
        }
    }

    #[test]
    fn errors_map_coderadar_kinds() {
        let invalid = api_error("InvalidRequest: nope".to_string());
        assert_eq!(invalid["code"], INVALID_PARAMS);
        assert_eq!(invalid["data"]["kind"], "InvalidRequest");
        let engine = api_error("EngineError: boom".to_string());
        assert_eq!(engine["code"], CODERADAR_ERROR);
        let stopped = api_error("Cancelled: `gh issue list` was cancelled; nothing was posted".to_string());
        assert_eq!(stopped["code"], CANCELLED);
        assert_eq!(stopped["data"]["kind"], "Cancelled");
        let timed_out =
            api_error("GitHubTimeout: `gh issue list` did not finish; nothing was posted".to_string());
        assert_eq!(timed_out["code"], CODERADAR_ERROR);
        assert_eq!(timed_out["data"]["kind"], "GitHubTimeout");
        let unconfirmed = api_error(
            "FilingUnconfirmed: `gh pr create` was cancelled; it may have been posted, so check GitHub before trying again"
                .to_string(),
        );
        assert_eq!(unconfirmed["code"], CODERADAR_ERROR);
        assert_eq!(unconfirmed["data"]["kind"], "FilingUnconfirmed");
        let plain = api_error("something odd happened".to_string());
        assert_eq!(plain["code"], CODERADAR_ERROR);
        assert!(plain.get("data").is_none());
    }

    #[test]
    fn root_is_required_without_a_default_and_must_be_text() {
        let registry = Registry::new(Duration::from_secs(1), false, Box::new(|_| Err("unused".into())));
        let flag = AtomicBool::new(false);
        let err = dispatch(&registry, "craie.status", &json!({}), None, &mut FlagHost(&flag)).unwrap_err();
        assert_eq!(err["code"], INVALID_PARAMS);
        let err =
            dispatch(&registry, "craie.status", &json!({"root": 3}), None, &mut FlagHost(&flag)).unwrap_err();
        assert_eq!(err["code"], INVALID_PARAMS);
        let err = dispatch(&registry, "craie.status", &json!([]), None, &mut FlagHost(&flag)).unwrap_err();
        assert_eq!(err["code"], INVALID_PARAMS);
        let err = dispatch(&registry, "craie.nope", &json!({}), None, &mut FlagHost(&flag)).unwrap_err();
        assert_eq!(err["code"], METHOD_NOT_FOUND);
        let pong = dispatch(&registry, "craie.ping", &Json::Null, None, &mut FlagHost(&flag)).unwrap();
        assert_eq!(pong["pong"], true);
    }

    #[test]
    fn search_mode_is_validated() {
        assert_eq!(validate_search_mode("").unwrap(), "keyword");
        assert_eq!(validate_search_mode("keyword").unwrap(), "keyword");
        assert_eq!(validate_search_mode("semantic").unwrap(), "semantic");
        assert_eq!(validate_search_mode("hybrid").unwrap(), "hybrid");
        let err = validate_search_mode("fuzzy").unwrap_err();
        assert!(err.starts_with("InvalidRequest:"), "{err}");
        let defaults: CraieSearchParams = decode(json!({"query": "x"})).unwrap();
        assert_eq!(defaults.mode, "keyword");
        assert_eq!(defaults.search.top_k, 10);
    }
}
