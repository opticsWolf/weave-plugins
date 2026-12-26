// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! CodeRadar's PR and issue workflows: the offline reports `craie.pr_brief`,
//! `craie.pr_check`, `craie.issue_draft` and `craie.issue_from_diff`, and the
//! GitHub filing `craie.issue_create` and `craie.pr_create`.
//!
//! `coderadar::api::Project` has a method for each, run with the settings the
//! project was opened with. Craie calls the explicit-config builders instead
//! and reads the project's `.coderadar.toml` on every call (with the embroider
//! overlay, see [`effective_config`]), so an edited `[pr.check]` or `[github]`
//! policy applies without reloading the project. A repository's rules never
//! apply to another one.
//!
//! Filing runs the user's `gh`, and posts only when `dry_run` is false and the
//! project's own `[github] allow_create` is true.

use coderadar::api::{
    IssueCreateParams, IssueDraftParams, IssueFromDiffParams, PrBriefParams, PrCheckParams, PrCreateParams,
    Project,
};
use core_indexer::workflow::{
    build_issue_draft_with_config, build_issue_from_diff_with_config, build_pr_brief_with_config,
    build_pr_check_with_config, create_issue_cancellable, create_pr_cancellable, WORKFLOW_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};

use crate::embed::effective_config;

/// The `format` tokens, default first.
pub const FORMATS: [&str; 2] = ["json", "markdown"];

/// A CodeRadar workflow parameter type plus the result `format`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowParams<T> {
    #[serde(flatten)]
    pub options: T,
    /// `json` (CodeRadar's report, the default) or `markdown`.
    #[serde(default = "json_format")]
    pub format: String,
}

fn json_format() -> String {
    FORMATS[0].to_string()
}

impl<T: Default> Default for WorkflowParams<T> {
    fn default() -> Self {
        WorkflowParams { options: T::default(), format: json_format() }
    }
}

/// Whether *format* asks for Markdown; an error for an unknown token.
fn wants_markdown(format: &str) -> Result<bool, String> {
    match format.trim() {
        "" | "json" => Ok(false),
        "markdown" => Ok(true),
        other => Err(format!("InvalidRequest: format is json or markdown, not {other:?}")),
    }
}

fn markdown_row(text: String) -> Json {
    json!({"schema_version": WORKFLOW_SCHEMA_VERSION, "format": "markdown", "markdown": text})
}

/// `craie.pr_brief`.
pub fn pr_brief(project: &Project, params: WorkflowParams<PrBriefParams>) -> Result<Json, String> {
    let markdown = wants_markdown(&params.format)?;
    let root = project.root();
    let (config, fingerprint) = effective_config(&root)?;
    let brief = build_pr_brief_with_config(&root, &params.options, &config, fingerprint)?;
    if markdown {
        Ok(markdown_row(brief.to_markdown()))
    } else {
        brief.to_json()
    }
}

/// `craie.pr_check`.
pub fn pr_check(project: &Project, params: WorkflowParams<PrCheckParams>) -> Result<Json, String> {
    let markdown = wants_markdown(&params.format)?;
    let root = project.root();
    let (config, fingerprint) = effective_config(&root)?;
    let report = build_pr_check_with_config(&root, &params.options, &config, fingerprint)?;
    if markdown {
        Ok(markdown_row(report.to_markdown()))
    } else {
        report.to_json()
    }
}

/// `craie.issue_draft`.
pub fn issue_draft(project: &Project, params: WorkflowParams<IssueDraftParams>) -> Result<Json, String> {
    let markdown = wants_markdown(&params.format)?;
    let root = project.root();
    let (config, fingerprint) = effective_config(&root)?;
    let draft = build_issue_draft_with_config(&root, &params.options, &config, fingerprint)?;
    match (markdown, params.options.compact) {
        (false, _) => draft.to_json(),
        (true, false) => Ok(markdown_row(draft.to_markdown())),
        (true, true) => Ok(markdown_row(draft.to_markdown_compact())),
    }
}

/// `craie.issue_from_diff`.
pub fn issue_from_diff(
    project: &Project,
    params: WorkflowParams<IssueFromDiffParams>,
) -> Result<Json, String> {
    let markdown = wants_markdown(&params.format)?;
    let root = project.root();
    let (config, fingerprint) = effective_config(&root)?;
    let report = build_issue_from_diff_with_config(&root, &params.options, &config, fingerprint)?;
    match (markdown, params.options.draft.compact) {
        (false, _) => report.to_json(),
        (true, false) => Ok(markdown_row(report.to_markdown())),
        (true, true) => Ok(markdown_row(report.to_markdown_compact())),
    }
}

/// `craie.issue_create`.
pub fn issue_create(
    project: &Project,
    params: IssueCreateParams,
    cancelled: &dyn Fn() -> bool,
) -> Result<Json, String> {
    let root = project.root();
    let (config, fingerprint) = effective_config(&root)?;
    create_issue_cancellable(&root, &params, &config, fingerprint, cancelled)?.to_json()
}

/// `craie.pr_create`.
pub fn pr_create(
    project: &Project,
    params: PrCreateParams,
    cancelled: &dyn Fn() -> bool,
) -> Result<Json, String> {
    let root = project.root();
    let (config, fingerprint) = effective_config(&root)?;
    create_pr_cancellable(&root, &params, &config, fingerprint, cancelled)?.to_json()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_is_validated() {
        assert!(!wants_markdown("").unwrap());
        assert!(!wants_markdown("json").unwrap());
        assert!(wants_markdown("markdown").unwrap());
        assert!(wants_markdown("html").unwrap_err().starts_with("InvalidRequest:"));
    }

    #[test]
    fn absent_fields_take_coderadars_defaults() {
        let params: WorkflowParams<PrBriefParams> = serde_json::from_value(json!({"base": "main"})).unwrap();
        assert_eq!(params.format, "json");
        assert_eq!(params.options.base.as_deref(), Some("main"));
        assert_eq!(params.options.max_items, PrBriefParams::default().max_items);
        assert!(!params.options.include_emails, "author emails are opt-in");
    }
}
