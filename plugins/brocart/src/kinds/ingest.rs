// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `brocart.okf_ingest`: the Knowledge Ingest node moved out of Silk.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde_json::{json, Map, Value as Json};
use weave_node::prelude::*;
use weave_node::{Inputs, Outputs};

use super::common;
use crate::graphs::{self, GraphOptions};

const DECLARATION: &str = include_str!("../../declarations/brocart.okf_ingest.json");
const PATH_SUFFIXES: [&str; 6] = ["md", "markdown", "pdf", "bib", "txt", "text"];
/// PDF and Office suffixes: `import_file` reads text only, so these are refused.
const DOCUMENT_SUFFIXES: [&str; 14] =
    ["pdf", "doc", "docx", "docm", "xls", "xlsx", "xlsm", "ppt", "pptx", "pptm", "odt", "ods", "odp", "rtf"];
const DOCUMENT_REFUSED: &str =
    "a PDF or Office file cannot be imported: convert it to Markdown or text first";
/// Hint appended to `import_file` `BAD_VALUE` errors so users know what to check.
const IMPORT_HINT: &str = "save the file as UTF-8 text, and check its front matter if it has one";
const NO_GRAPH: &str = "No knowledge graph connected: wire a brocart.knowledge_graph handle into \
                        'knowledge_graph', or name a database in 'db_path'.";

#[derive(Default)]
pub struct OkfIngestNode {
    graph: Option<GraphOptions>,
    /// The full `knowledge_graph` handle wired in, preserved on pass-through.
    input_handle: Option<Json>,
    sources: Json,
    tags: String,
    namespace: String,
    ingested_count: i64,
    job_report: Json,
    knowledge_graph: Json,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    File(String),
    Text { text: String, title: String, tags: Vec<String> },
    Missing { path: String, why: String },
    Document { path: String },
}

impl Source {
    fn would(&self) -> Json {
        match self {
            Source::File(path) => json!({"kind": "file", "path": path, "ok": true, "would": "import"}),
            Source::Text { text, title, tags } => json!({
                "kind": "text",
                "title": title,
                "chars": text.chars().count(),
                "tags": tags,
                "ok": true,
                "would": "ingest",
            }),
            Source::Missing { path, why } => {
                json!({"kind": "missing", "path": path, "ok": false, "why": why, "would": "refuse"})
            }
            Source::Document { path } => json!({
                "kind": "file",
                "path": path,
                "ok": false,
                "error": DOCUMENT_REFUSED,
                "would": "refuse",
            }),
        }
    }
}

fn sources_of(value: &Json) -> Result<Vec<Source>, String> {
    match value {
        Json::Null => Ok(Vec::new()),
        Json::String(text) => Ok(one_text(text)),
        Json::Object(map) => Ok(vec![from_map(map)?]),
        Json::Array(items) => {
            let mut sources = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                match item {
                    Json::String(text) => sources.extend(one_text(text)),
                    Json::Object(map) => sources.push(from_map(map)?),
                    other => {
                        return Err(format!("sources[{index}] needs a path, text or a map, got {other}"))
                    }
                }
            }
            Ok(sources)
        }
        other => Err(format!("'sources' needs a list of paths or text, got {other}")),
    }
}

fn one_text(text: &str) -> Vec<Source> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let trimmed = text.trim();
    let expanded = graphs::expand_home(trimmed);
    let path = Path::new(&expanded);
    if path.is_file() {
        if is_document(path) {
            return vec![Source::Document { path: trimmed.to_string() }];
        }
        return vec![Source::File(trimmed.to_string())];
    }
    if looks_like_a_path(trimmed) {
        return vec![Source::Missing {
            path: trimmed.to_string(),
            why: format!("{} is not a file", path.display()),
        }];
    }
    vec![Source::Text { text: trimmed.to_string(), title: title_of(trimmed), tags: Vec::new() }]
}

/// A PDF or Office file, by its suffix or by its first bytes (a renamed one).
fn is_document(path: &Path) -> bool {
    let suffix = path.extension().and_then(|ext| ext.to_str()).unwrap_or_default();
    if DOCUMENT_SUFFIXES.iter().any(|known| known.eq_ignore_ascii_case(suffix)) {
        return true;
    }
    let mut head = Vec::new();
    // A file that cannot be opened is left for `import_file` to refuse.
    if File::open(path).and_then(|file| file.take(8).read_to_end(&mut head)).is_err() {
        return false;
    }
    // `%PDF-1`, not `%PDF`: a note may well start by naming the format.
    head.starts_with(b"%PDF-1")
        || head.starts_with(b"%PDF-2")
        || head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1")
        || head.starts_with(b"{\\rtf")
}

fn looks_like_a_path(text: &str) -> bool {
    let text = text.trim();
    if text.lines().count() > 1 {
        return false;
    }
    if text.contains('/') || text.contains('\\') {
        return true;
    }
    let suffix = Path::new(text).extension().and_then(|ext| ext.to_str()).unwrap_or_default();
    PATH_SUFFIXES.iter().chain(&DOCUMENT_SUFFIXES).any(|known| known.eq_ignore_ascii_case(suffix))
}

fn from_map(map: &Map<String, Json>) -> Result<Source, String> {
    if let Some(path) = map.get("path").and_then(Json::as_str).map(str::trim).filter(|path| !path.is_empty())
    {
        return one_text(path).into_iter().next().ok_or_else(|| "a source map's 'path' is empty".to_string());
    }
    let text = ["text", "content", "value"]
        .iter()
        .find_map(|field| map.get(*field).and_then(Json::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "a source map needs 'path', or 'text' to remember".to_string())?;
    let title = map
        .get("title")
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| title_of(text));
    Ok(Source::Text { text: text.to_string(), title, tags: strings_of(map.get("tags")) })
}

fn title_of(text: &str) -> String {
    let first = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    let short: String = first.chars().take(80).collect();
    if short.trim().is_empty() {
        "Untitled".to_string()
    } else {
        short
    }
}

fn split_list(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|part| !part.is_empty()).map(str::to_string).collect()
}

fn strings_of(value: Option<&Json>) -> Vec<String> {
    match value {
        Some(Json::Array(items)) => items
            .iter()
            .filter_map(Json::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Json::String(text)) => split_list(text),
        _ => Vec::new(),
    }
}

fn skipped_images_count(answer: &Json) -> i64 {
    if let Some(count) = answer.get("skipped_images").and_then(Json::as_i64) {
        return count;
    }
    if let Some(counts) = answer.get("skipped_images").and_then(Json::as_object) {
        return counts.values().filter_map(Json::as_i64).sum();
    }
    answer.get("skipped_image_count").and_then(Json::as_i64).unwrap_or(0)
}

impl Compute for OkfIngestNode {
    fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
        let Some(options) = self.graph.clone() else {
            common::display_status(ctx, NO_GRAPH);
            self.ingested_count = 0;
            self.job_report = json!({"mode": "dry_run", "sources": [], "note": NO_GRAPH});
            self.knowledge_graph = Json::Null;
            return Ok(());
        };
        let db = options.db_path.clone();
        let tags = split_list(&self.tags);
        let namespace = self.namespace.trim().to_string();
        let sources = sources_of(&self.sources)?;
        let manager = graphs::manager();
        let mut rows = Vec::with_capacity(sources.len());
        let mut ingested = 0i64;
        let mut skipped_images = 0i64;
        for source in &sources {
            let (op, params) = match source {
                Source::File(path) => {
                    let mut params = Map::new();
                    params.insert("file_path".into(), json!(graphs::expand_home(path)));
                    ("import_file", params)
                }
                Source::Text { text, title, tags: own } => {
                    let mut all = tags.clone();
                    for tag in own {
                        if !all.contains(tag) {
                            all.push(tag.clone());
                        }
                    }
                    let mut params = Map::new();
                    params.insert("kind".into(), json!("thoughts"));
                    params.insert("thoughts".into(), json!(text));
                    params.insert("title".into(), json!(title));
                    params.insert(
                        "topic".into(),
                        json!(if namespace.is_empty() { "inbox" } else { namespace.as_str() }),
                    );
                    params.insert("tags".into(), json!(all));
                    ("ingest", params)
                }
                Source::Missing { .. } | Source::Document { .. } => {
                    rows.push(source.would());
                    continue;
                }
            };
            let mut row = source.would();
            if let Some(object) = row.as_object_mut() {
                object.insert("op".into(), json!(op));
                match manager.call_op(options.clone(), op, &params, false) {
                    Ok(answer) => {
                        let skipped = skipped_images_count(&answer);
                        skipped_images += skipped;
                        if skipped > 0 {
                            object.insert("skipped_images".into(), json!(skipped));
                        }
                        if let Some(warnings) =
                            answer.get("warnings").and_then(Json::as_array).filter(|w| !w.is_empty())
                        {
                            object.insert("warnings".into(), Json::Array(warnings.clone()));
                        }
                        object.insert("ok".into(), json!(true));
                        object.insert("answer".into(), answer);
                        ingested += 1;
                    }
                    Err(error) => {
                        object.insert("ok".into(), json!(false));
                        let message = if op == "import_file" && error.starts_with("BAD_VALUE:") {
                            format!("{error} ({IMPORT_HINT})")
                        } else {
                            error
                        };
                        object.insert("error".into(), json!(message));
                    }
                }
            }
            rows.push(row);
        }
        let refused = rows.iter().filter(|row| row["ok"] != json!(true)).count();
        let total = sources.len();
        self.ingested_count = ingested;
        let mut report = json!({
            "mode": "live",
            "db_path": db,
            "namespace": namespace,
            "tags": tags,
            "ingested": ingested,
            "refused": refused,
            "sources": rows,
        });
        if skipped_images > 0 {
            report["skipped_images"] = json!(skipped_images);
        }
        self.job_report = report;
        let fallback = json!({
            "db_path": db,
            "bundle_root": options.bundle_root.clone(),
            "model_id": options.model_id.clone(),
            "embedding_dim": options.embedding_dim,
        });
        self.knowledge_graph = self.input_handle.clone().unwrap_or(fallback);
        let status = if total == 0 {
            format!("nothing to ingest · {db}")
        } else if skipped_images > 0 {
            format!("{ingested} of {total} ingested · {refused} refused · {skipped_images} picture(s) skipped · {db}")
        } else {
            format!("{ingested} of {total} ingested · {refused} refused · {db}")
        };
        common::display_status(ctx, status);
        Ok(())
    }
}

impl Node for OkfIngestNode {
    const KIND: &'static str = "brocart.okf_ingest";
    const STATE_API: u32 = 2;

    fn declaration() -> Json {
        common::declaration(DECLARATION)
    }

    fn read(inputs: &Inputs) -> Result<Self, String> {
        Ok(OkfIngestNode {
            graph: common::graph_options(inputs)?,
            input_handle: common::handle_value(inputs)?,
            sources: common::port_json(inputs, "sources"),
            tags: common::text_control(inputs, "tags", "")?,
            namespace: common::text_control(inputs, "namespace", "")?,
            ingested_count: 0,
            job_report: json!({}),
            knowledge_graph: Json::Null,
        })
    }

    fn write(self, outputs: &mut Outputs) {
        outputs.set("ingested_count", self.ingested_count);
        outputs.set("job_report", self.job_report);
        outputs.set("knowledge_graph", self.knowledge_graph);
    }

    fn migrate(from_api: u32, state: &str) -> Result<String, String> {
        weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_document_name_is_not_stored_as_text() {
        for name in ["no-such-report.docx", "no-such-sheet.XLSX"] {
            assert!(matches!(one_text(name).as_slice(), [Source::Missing { .. }]), "{name}");
        }
    }
}
