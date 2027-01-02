// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The `gossamer.*` method table: service mode, standalone `serve` mode and
//! the nodes all run through these handlers, so their answers cannot drift.
//!
//! Every method returns data (never printed text), takes only its documented
//! arguments (`deny_unknown_fields`), and cannot choose the cache folder, key
//! file, config file, private-address policy or a download destination.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gossamer::sources::{research_sources, source_by_id, ResearchSource, SourceRequest};
use gossamer::tools::{
    CheckOptions, CiteOptions, CrawlOptions, DiscoverOptions, DownloadOptions, ExtractOptions,
    InspectOptions, LocatePdfOptions, SearchOptions,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value as Json};

use crate::state::{shared, CallFailure, PluginState};

/// JSON-RPC: unknown method.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC: invalid params.
pub const INVALID_PARAMS: i64 = -32602;
/// JSON-RPC: internal error.
pub const INTERNAL_ERROR: i64 = -32603;
/// A call failed (source error, tool failure, missing key, blocked address).
pub const CALL_FAILED: i64 = -32000;
/// A time or size limit stopped the call.
pub const LIMIT_EXCEEDED: i64 = -32001;
/// The call was cancelled.
pub const CANCELLED: i64 = -32800;

/// A JSON-RPC error object.
pub fn error(code: i64, message: impl Into<String>) -> Json {
    json!({"code": code, "message": message.into()})
}

/// Map a call failure to the JSON-RPC error object, keeping structured data.
pub fn failure_error(name: &str, failure: CallFailure) -> Json {
    let code = match failure.kind {
        "Cancelled" => CANCELLED,
        "InvalidRequest" => INVALID_PARAMS,
        "LimitExceeded" | "Timeout" => LIMIT_EXCEEDED,
        _ => CALL_FAILED,
    };
    let message = if failure.message.starts_with(name) {
        failure.message.clone()
    } else {
        format!("{name}: {}", failure.message)
    };
    let mut data = Map::new();
    data.insert("kind".into(), Json::String(failure.kind.to_string()));
    if let Some(extra) = failure.data {
        match extra {
            Json::Object(object) => {
                for (key, value) in object {
                    data.insert(key, value);
                }
            }
            other => {
                data.insert("value".into(), other);
            }
        }
    }
    json!({"code": code, "message": message, "data": Json::Object(data)})
}

fn finish(name: &str, result: Result<Json, CallFailure>) -> Result<Json, Json> {
    result.map_err(|failure| failure_error(name, failure))
}

fn decode<T: DeserializeOwned>(params: Json) -> Result<T, String> {
    let value = match params {
        Json::Null => Json::Object(Map::new()),
        Json::Object(object) => Json::Object(object),
        _ => return Err("params must be a JSON object".to_string()),
    };
    serde_json::from_value(value).map_err(|err| err.to_string())
}

/// A method handler: shared state, raw params and a cancellation check.
pub type MethodCall = fn(&PluginState, Json, &dyn Fn() -> bool) -> Result<Json, Json>;
/// A params-only decode/validation check for contract tests.
pub type MethodCheck = fn(Json) -> Result<(), String>;

/// One `gossamer.*` method.
pub struct Method {
    pub name: &'static str,
    pub summary: &'static str,
    pub defaults: fn() -> Json,
    /// JSON types for optional (null-default) fields and empty arrays.
    pub hints: &'static [(&'static str, &'static str)],
    /// Fields a useful call must set.
    pub required: &'static [&'static str],
    pub call: MethodCall,
    /// Decode and validate the params only (contract tests).
    pub check: MethodCheck,
}

fn default_json<T: Default + Serialize>() -> Json {
    serde_json::to_value(T::default()).unwrap_or(Json::Null)
}

// ── Parameters ───────────────────────────────────────────────────────────

/// `gossamer.search`: web search.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchParams {
    /// The search phrase.
    pub query: String,
    /// Search engine provider id; empty uses the default (DuckDuckGo).
    pub provider: Option<String>,
    /// Maximum results, 0 to 100.
    pub max_results: i64,
    /// True returns provider hits only; false also reads the top pages.
    pub search_only: bool,
    /// Pages read when `search_only` is false.
    pub depth: i64,
    /// Optional output token budget for read pages.
    pub max_tokens: Option<i64>,
}

impl Default for SearchParams {
    fn default() -> Self {
        Self {
            query: String::new(),
            provider: None,
            max_results: 5,
            search_only: true,
            depth: 5,
            max_tokens: None,
        }
    }
}

/// `gossamer.research`: one catalogued research source, or one to four
/// same-area sources merged and deduplicated.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResearchParams {
    /// The search text or provider-specific citation/spec.
    pub query: String,
    /// Source id from the catalogue (for example `openalex`, `ecfr`).
    pub provider: String,
    /// One to four same-area source ids merged into one answer, instead of
    /// `provider`.
    pub providers: Vec<String>,
    /// Maximum records, 0 to 100.
    pub max_results: i64,
    /// Provider-specific options from the catalogue (`options`).
    pub options: Map<String, Json>,
}

impl Default for ResearchParams {
    fn default() -> Self {
        Self {
            query: String::new(),
            provider: String::new(),
            providers: Vec::new(),
            max_results: 5,
            options: Map::new(),
        }
    }
}

/// `gossamer.route`: classify a question into a research area and default
/// source, without touching the network.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RouteParams {
    /// The question or search phrase to classify.
    pub query: String,
}

/// `gossamer.inspect`: read a web page as Markdown.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InspectParams {
    /// The absolute http(s) address of the page.
    pub url: String,
    /// Optional focus question: only the most relevant sections return.
    pub query: Option<String>,
    /// Return metadata, tables and links instead of Markdown.
    pub structured: bool,
    /// Character offset to start from.
    pub offset: i64,
    /// Consecutive chunks to return, 1 to 20.
    pub max_chunks: i64,
    /// Optional token limit for the returned Markdown (0 = no limit).
    pub max_tokens: i64,
    /// Store the full Markdown and page resources in a fresh staging folder.
    pub store: bool,
}

impl Default for InspectParams {
    fn default() -> Self {
        Self {
            url: String::new(),
            query: None,
            structured: false,
            offset: 0,
            max_chunks: 1,
            max_tokens: 0,
            store: false,
        }
    }
}

/// `gossamer.extract`: extract text and tables from a web address or local file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtractParams {
    /// The absolute http(s) address of the document.
    pub url: String,
    /// Absolute path to a local document. The caller is responsible for the
    /// right to read this file.
    pub file: Option<String>,
    /// Optional PDF page range, for example `10-20`.
    pub pages: Option<String>,
    /// Return the parsed document payload instead of plain text.
    pub structured: bool,
    /// Save the original bytes and extracted text in the plugin's own folder.
    pub store: bool,
    /// Include images from a PDF (requires `store`).
    pub include_images: bool,
    /// Spreadsheet rendering: json, markdown or csv.
    pub tables_as: String,
    /// Prefer publisher full text for DOI sources.
    pub prefer_jats: bool,
}

impl Default for ExtractParams {
    fn default() -> Self {
        Self {
            url: String::new(),
            file: None,
            pages: None,
            structured: false,
            store: false,
            include_images: false,
            tables_as: "json".to_string(),
            prefer_jats: true,
        }
    }
}

/// `gossamer.check`: probe whether addresses work.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckParams {
    /// Addresses to probe, at most 20.
    pub urls: Vec<String>,
    /// `status` (HEAD) or `content` (GET).
    pub mode: String,
}

impl Default for CheckParams {
    fn default() -> Self {
        Self { urls: Vec::new(), mode: "status".to_string() }
    }
}

/// `gossamer.download`: save a remote file into the plugin's staging folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DownloadParams {
    /// The absolute http(s) address of the file.
    pub source: String,
    /// Minimum accepted byte size.
    pub min_bytes: i64,
    /// Maximum accepted byte size (0 uses the plugin's limit).
    pub max_bytes: i64,
    /// Expected format: auto or pdf.
    pub expect_format: String,
    /// Replace an existing staged file.
    pub overwrite: bool,
    /// Continue an existing partial staged file.
    pub resume: bool,
    /// Ordered mirror addresses tried after the primary one.
    pub try_mirrors: Vec<String>,
}

impl Default for DownloadParams {
    fn default() -> Self {
        Self {
            source: String::new(),
            min_bytes: 1,
            max_bytes: 0,
            expect_format: "auto".to_string(),
            overwrite: false,
            resume: false,
            try_mirrors: Vec::new(),
        }
    }
}

/// `gossamer.locate_pdf`: find open-access PDF addresses for a DOI.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LocatePdfParams {
    /// The DOI to resolve.
    pub doi: String,
}

/// `gossamer.discover`: find feeds and sitemaps on a site.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiscoverParams {
    /// The page address to discover feeds and sitemaps from.
    pub url: String,
}

/// `gossamer.crawl`: crawl a small part of a site.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CrawlParams {
    /// The starting address.
    pub root_url: String,
    /// Optional focus terms.
    pub query: Option<String>,
    /// Maximum link depth, 0 to 5.
    pub max_depth: i64,
    /// Maximum pages, 1 to 50.
    pub max_pages: i64,
    /// Minimum link score.
    pub min_score: f64,
    /// Stay on the starting host.
    pub same_host: bool,
    /// Include excerpts in page records.
    pub excerpts: bool,
    /// Rank earlier candidates with web search.
    pub search_prior: bool,
    /// Extra starting addresses.
    pub seed_urls: Vec<String>,
}

impl Default for CrawlParams {
    fn default() -> Self {
        Self {
            root_url: String::new(),
            query: None,
            max_depth: 3,
            max_pages: 15,
            min_score: 0.05,
            same_host: false,
            excerpts: false,
            search_prior: false,
            seed_urls: Vec::new(),
        }
    }
}

/// `gossamer.cite`: format citations.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CiteParams {
    /// Citation style: bibtex, csl-json, apa or mla.
    pub style: String,
    /// DOIs, http(s) addresses or JSON records.
    pub results: Vec<String>,
    /// Absolute paths to local PDF files. The caller is responsible for the
    /// right to read these files.
    pub files: Vec<String>,
    /// Remove duplicate DOI/URL records.
    pub dedupe: bool,
    /// Enrich metadata (accepted for compatibility).
    pub enrich: bool,
}

impl Default for CiteParams {
    fn default() -> Self {
        Self {
            style: "bibtex".to_string(),
            results: Vec::new(),
            files: Vec::new(),
            dedupe: true,
            enrich: false,
        }
    }
}

/// `gossamer.status`: no parameters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StatusParams {}

/// The plugin never starts a browser; every page fetch uses static mode.
const STATIC_FETCH_MODE: &str = "static";
const TABLE_MODES: [&str; 3] = ["json", "markdown", "csv"];
const CHECK_MODES: [&str; 2] = ["status", "content"];
const CITE_STYLES: [&str; 4] = ["bibtex", "csl-json", "apa", "mla"];

fn require_text(field: &str, value: &str, max_chars: usize) -> Result<String, CallFailure> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CallFailure::invalid(format!("'{field}' is required")));
    }
    if trimmed.chars().count() > max_chars {
        return Err(CallFailure::invalid(format!("'{field}' is longer than {max_chars} characters")));
    }
    Ok(trimmed.to_string())
}

/// A required absolute http:// or https:// web address.
fn require_http_address(field: &str, value: &str, max_chars: usize) -> Result<String, CallFailure> {
    let trimmed = require_text(field, value, max_chars)?;
    crate::util::check_http_address(&trimmed)
        .map_err(|why| CallFailure::invalid(format!("'{field}' {why}")))?;
    Ok(trimmed)
}

/// A required absolute local file path. The caller is responsible for having
/// the right to read it.
fn require_absolute_file(field: &str, value: &str, max_chars: usize) -> Result<String, CallFailure> {
    let trimmed = require_text(field, value, max_chars)?;
    crate::util::check_absolute_path(&trimmed)
        .map_err(|why| CallFailure::invalid(format!("'{field}' {why}")))?;
    Ok(trimmed)
}

fn validate_search(params: &SearchParams) -> Result<(), CallFailure> {
    require_text("query", &params.query, 4000)?;
    if let Some(provider) = &params.provider {
        let trimmed = provider.trim();
        if trimmed.is_empty() {
            return Err(CallFailure::invalid("'provider' must not be blank when given"));
        }
        if gossamer::search::resolve_provider_name(trimmed) == Some("browser") {
            return Err(CallFailure::invalid(
                "'provider' browser requires the browser sidecar, which this plugin never starts; choose duckduckgo, google, bing or exa",
            ));
        }
    }
    if !(0..=100).contains(&params.max_results) {
        return Err(CallFailure::invalid("'max_results' must be between 0 and 100"));
    }
    if !(0..=20).contains(&params.depth) {
        return Err(CallFailure::invalid("'depth' must be between 0 and 20"));
    }
    if let Some(max_tokens) = params.max_tokens {
        if !(0..=32000).contains(&max_tokens) {
            return Err(CallFailure::invalid("'max_tokens' must be between 0 and 32000"));
        }
    }
    Ok(())
}

fn option_is_set(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::String(text) => !text.trim().is_empty(),
        _ => true,
    }
}

/// The source or sources a `gossamer.research` call asks for.
#[derive(Debug, Clone)]
enum ResearchSelection {
    /// One source (`provider`), returning that source's records.
    Single(&'static ResearchSource),
    /// One to four same-area sources (`providers`), merged and deduplicated.
    Multi(Vec<&'static ResearchSource>),
}

fn validate_source_options(
    source: &'static ResearchSource,
    options: &Map<String, Json>,
) -> Result<(), CallFailure> {
    for (name, value) in options {
        let Some(option) = source.options.iter().find(|option| option.name == name) else {
            let accepted: Vec<&str> = source.options.iter().map(|option| option.name).collect();
            let hint = if accepted.is_empty() {
                format!("{} accepts no options", source.name)
            } else {
                format!("{} accepts: {}", source.name, accepted.join(", "))
            };
            return Err(CallFailure::invalid(format!(
                "provider '{}' does not accept option '{name}' ({hint})",
                source.id
            )));
        };
        let ok = match option.kind {
            "string" => value.is_string(),
            "integer" | "int" => value.is_i64() || value.is_u64(),
            "number" | "float" => value.is_number(),
            "boolean" | "bool" => value.is_boolean(),
            _ => !value.is_null(),
        };
        if !ok {
            return Err(CallFailure::invalid(format!(
                "option '{}' for {} must be a {}",
                option.name, source.name, option.kind
            )));
        }
        if value.is_string() && value.as_str().is_some_and(|text| text.chars().count() > 500) {
            return Err(CallFailure::invalid(format!(
                "option '{}' for {} is longer than 500 characters",
                option.name, source.name
            )));
        }
    }
    Ok(())
}

fn validate_research(params: &ResearchParams) -> Result<ResearchSelection, CallFailure> {
    let query = params.query.trim();
    if query.chars().count() > 4000 {
        return Err(CallFailure::invalid("'query' is longer than 4000 characters"));
    }
    if !(0..=100).contains(&params.max_results) {
        return Err(CallFailure::invalid("'max_results' must be between 0 and 100"));
    }
    if params.options.len() > 32 {
        return Err(CallFailure::invalid("'options' has too many entries"));
    }
    if !params.providers.is_empty() {
        if !params.provider.trim().is_empty() {
            return Err(CallFailure::invalid("use either 'provider' or 'providers', not both"));
        }
        if !(1..=4).contains(&params.providers.len()) {
            return Err(CallFailure::invalid("'providers' accepts 1 to 4 source ids"));
        }
        let known: Vec<&str> = research_sources().iter().map(|source| source.id).collect();
        let mut sources: Vec<&'static ResearchSource> = Vec::new();
        for raw in &params.providers {
            let id = raw.trim();
            if id.is_empty() {
                return Err(CallFailure::invalid("'providers' entries must not be blank"));
            }
            if sources.iter().any(|source| source.id == id) {
                return Err(CallFailure::invalid(format!("'providers' lists '{id}' more than once")));
            }
            let Some(source) = source_by_id(id) else {
                return Err(CallFailure::invalid(format!(
                    "unknown provider '{id}'; choose one of: {}",
                    known.join(", ")
                )));
            };
            sources.push(source);
        }
        let area = sources[0].area;
        if let Some(other) = sources.iter().find(|source| source.area != area) {
            return Err(CallFailure::invalid(format!(
                "all 'providers' must belong to the same area: '{}' is {}, '{}' is {}",
                sources[0].id, area, other.id, other.area
            )));
        }
        for source in &sources {
            validate_source_options(source, &params.options)?;
        }
        if query.is_empty() && !params.options.values().any(option_is_set) {
            return Err(CallFailure::invalid("'query' is required unless a provider option is set"));
        }
        return Ok(ResearchSelection::Multi(sources));
    }
    let provider = require_text("provider", &params.provider, 100)?;
    let Some(source) = source_by_id(&provider) else {
        let known: Vec<&str> = research_sources().iter().map(|source| source.id).collect();
        return Err(CallFailure::invalid(format!(
            "unknown provider '{provider}'; choose one of: {}",
            known.join(", ")
        )));
    };
    validate_source_options(source, &params.options)?;
    if query.is_empty() && !params.options.values().any(option_is_set) {
        return Err(CallFailure::invalid("'query' is required unless a provider option is set"));
    }
    Ok(ResearchSelection::Single(source))
}

fn validate_route(params: &RouteParams) -> Result<String, CallFailure> {
    require_text("query", &params.query, 4000)
}

fn validate_inspect(params: &InspectParams) -> Result<(), CallFailure> {
    require_http_address("url", &params.url, 4096)?;
    if params.offset < 0 {
        return Err(CallFailure::invalid("'offset' must be 0 or more"));
    }
    if !(1..=20).contains(&params.max_chunks) {
        return Err(CallFailure::invalid("'max_chunks' must be between 1 and 20"));
    }
    if !(0..=32000).contains(&params.max_tokens) {
        return Err(CallFailure::invalid("'max_tokens' must be between 0 and 32000"));
    }
    Ok(())
}

/// The one source for `extract`: either an http(s) `url` or an absolute local
/// `file`, never both and never anything else.
fn extract_source(params: &ExtractParams) -> Result<String, CallFailure> {
    let url = params.url.trim();
    let file = params.file.as_deref().map(str::trim);
    match (url.is_empty(), file) {
        (false, Some(_)) => Err(CallFailure::invalid("provide either 'url' or 'file', not both")),
        (true, None) => Err(CallFailure::invalid("provide either 'url' or 'file'")),
        (false, None) => require_http_address("url", url, 4096),
        (true, Some(path)) => require_absolute_file("file", path, 4096),
    }
}

fn validate_extract(params: &ExtractParams) -> Result<String, CallFailure> {
    let source = extract_source(params)?;
    if let Some(pages) = &params.pages {
        if pages.chars().count() > 100 {
            return Err(CallFailure::invalid("'pages' is longer than 100 characters"));
        }
    }
    if !TABLE_MODES.contains(&params.tables_as.as_str()) {
        return Err(CallFailure::invalid("'tables_as' must be json, markdown or csv"));
    }
    Ok(source)
}

fn validate_check(params: &CheckParams) -> Result<(), CallFailure> {
    if params.urls.is_empty() {
        return Err(CallFailure::invalid("'urls' must list at least one address"));
    }
    if params.urls.len() > 20 {
        return Err(CallFailure::invalid("'urls' accepts at most 20 addresses"));
    }
    for url in &params.urls {
        require_http_address("urls", url, 4096)?;
    }
    if !CHECK_MODES.contains(&params.mode.as_str()) {
        return Err(CallFailure::invalid("'mode' must be status or content"));
    }
    Ok(())
}

fn validate_download(state: Option<&PluginState>, params: &DownloadParams) -> Result<(), CallFailure> {
    require_http_address("source", &params.source, 4096)?;
    if params.min_bytes < 1 {
        return Err(CallFailure::invalid("'min_bytes' must be at least 1"));
    }
    if params.max_bytes < 0 {
        return Err(CallFailure::invalid("'max_bytes' must be 0 or more"));
    }
    if let Some(state) = state {
        if params.max_bytes > state.settings.max_download_bytes {
            return Err(CallFailure::invalid(format!(
                "'max_bytes' exceeds the plugin's limit of {} bytes",
                state.settings.max_download_bytes
            )));
        }
    }
    if !matches!(params.expect_format.as_str(), "auto" | "pdf") {
        return Err(CallFailure::invalid("'expect_format' must be auto or pdf"));
    }
    if params.try_mirrors.len() > 10 {
        return Err(CallFailure::invalid("'try_mirrors' accepts at most 10 addresses"));
    }
    for mirror in &params.try_mirrors {
        require_http_address("try_mirrors", mirror, 4096)?;
    }
    Ok(())
}

fn validate_locate_pdf(params: &LocatePdfParams) -> Result<(), CallFailure> {
    require_text("doi", &params.doi, 512)?;
    Ok(())
}

fn validate_discover(params: &DiscoverParams) -> Result<(), CallFailure> {
    require_http_address("url", &params.url, 4096)?;
    Ok(())
}

fn validate_crawl(params: &CrawlParams) -> Result<(), CallFailure> {
    require_http_address("root_url", &params.root_url, 4096)?;
    if let Some(query) = &params.query {
        if query.chars().count() > 1000 {
            return Err(CallFailure::invalid("'query' is longer than 1000 characters"));
        }
    }
    if !(0..=5).contains(&params.max_depth) {
        return Err(CallFailure::invalid("'max_depth' must be between 0 and 5"));
    }
    if !(1..=50).contains(&params.max_pages) {
        return Err(CallFailure::invalid("'max_pages' must be between 1 and 50"));
    }
    if !params.min_score.is_finite() || params.min_score < 0.0 {
        return Err(CallFailure::invalid("'min_score' must be a number 0 or more"));
    }
    if params.seed_urls.len() > 50 {
        return Err(CallFailure::invalid("'seed_urls' accepts at most 50 addresses"));
    }
    for seed in &params.seed_urls {
        require_http_address("seed_urls", seed, 4096)?;
    }
    Ok(())
}

/// Why a `results` entry cannot be a remote citation input, if it looks like a
/// local path or a non-http address.
fn result_entry_problem(item: &str) -> Option<&'static str> {
    let trimmed = item.trim();
    if serde_json::from_str::<Json>(trimmed).is_ok_and(|value| value.is_object()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("file:") {
        return Some("is a local file; pass local PDFs in 'files'");
    }
    if trimmed.contains("://") {
        return Some("must be an http:// or https:// address");
    }
    if crate::util::check_absolute_path(trimmed).is_ok() {
        return Some("is an absolute local path; pass local PDFs in 'files'");
    }
    let bytes = trimmed.as_bytes();
    if trimmed.starts_with(['/', '\\', '~'])
        || (bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Some("is a local path; pass local PDFs in 'files'");
    }
    if lower.ends_with(".pdf") {
        return Some("is a local PDF path; pass local PDFs in 'files'");
    }
    None
}

fn validate_cite(params: &CiteParams) -> Result<(), CallFailure> {
    let style = params.style.trim().to_ascii_lowercase();
    if !CITE_STYLES.contains(&style.as_str()) {
        return Err(CallFailure::invalid("'style' must be bibtex, csl-json, apa or mla"));
    }
    if params.results.is_empty() && params.files.is_empty() {
        return Err(CallFailure::invalid("'results' or 'files' must list at least one record"));
    }
    if params.results.len() + params.files.len() > 100 {
        return Err(CallFailure::invalid("'results' and 'files' accept at most 100 records together"));
    }
    for item in &params.results {
        if item.trim().is_empty() {
            return Err(CallFailure::invalid("'results' entries must not be blank"));
        }
        if item.chars().count() > 100_000 {
            return Err(CallFailure::invalid("'results' entries are too long"));
        }
        if let Some(why) = result_entry_problem(item) {
            return Err(CallFailure::invalid(format!("'results' entry '{}' {why}", item.trim())));
        }
    }
    for file in &params.files {
        require_absolute_file("files", file, 4096)?;
    }
    Ok(())
}

// ── Handlers ─────────────────────────────────────────────────────────────

fn parse<T: DeserializeOwned>(name: &str, params: Json) -> Result<T, Json> {
    decode(params).map_err(|message| failure_error(name, CallFailure::invalid(message)))
}

fn taxonomy_rows() -> Vec<Json> {
    serde_json::from_str::<Vec<Json>>(gossamer::taxonomy::CATEGORIES_JSON).unwrap_or_default()
}

fn taxonomy_row(category: &str) -> Option<Json> {
    taxonomy_rows().into_iter().find(|row| row.get("category").and_then(Json::as_str) == Some(category))
}

fn default_provider_for(category: &str) -> Option<String> {
    let row = taxonomy_row(category)?;
    row.get("default_provider").and_then(Json::as_str).map(str::to_string).or_else(|| {
        row.get("providers")
            .and_then(Json::as_array)
            .and_then(|items| items.first())
            .and_then(Json::as_str)
            .map(str::to_string)
    })
}

fn search_provider_rows(state: &PluginState) -> Vec<Json> {
    const PROVIDERS: &[(&str, &str, &[&str], bool)] = &[
        ("duckduckgo", "DuckDuckGo", &[], true),
        ("google", "Google", &["GOOGLE_API_KEY", "GOOGLE_CX"], false),
        ("bing", "Bing", &["BING_API_KEY"], false),
        ("exa", "Exa", &["EXA_API_KEY"], false),
        ("browser", "Browser", &[], false),
    ];
    PROVIDERS
        .iter()
        .map(|(id, name, keys, default)| {
            let browser = *id == "browser";
            let missing: Vec<&str> = keys.iter().copied().filter(|key| !state.setting_present(key)).collect();
            let requires_key = !keys.is_empty();
            let has_key = missing.is_empty();
            let available = has_key && !browser;
            let description = match *id {
                "duckduckgo" => "DuckDuckGo HTML search; the default provider.",
                "google" => "Google Custom Search; needs GOOGLE_API_KEY and GOOGLE_CX.",
                "bing" => "Bing Web Search; needs BING_API_KEY.",
                "exa" => "Exa neural search; needs EXA_API_KEY.",
                "browser" => "Browser search requires the browser sidecar, which this plugin never starts.",
                _ => "",
            };
            json!({
                "id": id,
                "name": name,
                "description": description,
                "default": default,
                "requires_key": requires_key,
                "requires_browser": browser,
                "key_names": keys,
                "missing_keys": missing,
                "has_key": has_key,
                "key_missing": !missing.is_empty(),
                "available": available,
            })
        })
        .collect()
}

fn call_status(state: &PluginState, params: Json, _cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    let _: StatusParams = parse("gossamer.status", params)?;
    let sources: Vec<Json> = research_sources()
        .iter()
        .map(|source| {
            let missing = state.missing_keys(source);
            let options: Vec<Json> = source
                .options
                .iter()
                .map(|option| {
                    json!({
                        "name": option.name,
                        "type": option.kind,
                        "description": option.help,
                    })
                })
                .collect();
            json!({
                "id": source.id,
                "area": source.area,
                "name": source.name,
                "description": source.description,
                "requires_key": source.requires_key,
                "has_key": missing.is_empty(),
                "missing_keys": missing,
                "key_names": source.key_names,
                "optional_keys": source.optional_keys,
                "options": options,
            })
        })
        .collect();
    let areas: Vec<Json> = crate::declarations::AREAS
        .iter()
        .map(|area| {
            let row = taxonomy_row(area.area);
            json!({
                "id": area.area,
                "name": area.name,
                "description": row.as_ref().and_then(|row| row.get("description")).and_then(Json::as_str).unwrap_or(area.description),
                "default_provider": default_provider_for(area.area),
            })
        })
        .collect();
    Ok(json!({
        "ok": true,
        "engine": "gossamer",
        "version": env!("CARGO_PKG_VERSION"),
        "library": gossamer::USER_AGENT,
        "data_dir": state.paths.root.to_string_lossy(),
        "cache_dir": state.paths.cache.to_string_lossy(),
        "downloads_dir": state.paths.downloads.to_string_lossy(),
        "extracts_dir": state.paths.extracts.to_string_lossy(),
        "key_file": state.paths.key_file.to_string_lossy(),
        "config_file": state.paths.config_file.to_string_lossy(),
        "settings": state.settings,
        "areas": areas,
        "default_search_provider": "duckduckgo",
        "search_providers": search_provider_rows(state),
        "sources": sources,
    }))
}

fn call_route(state: &PluginState, params: Json, _cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    let _ = state;
    let params: RouteParams = parse("gossamer.route", params)?;
    let query = validate_route(&params).map_err(|failure| failure_error("gossamer.route", failure))?;
    let category = gossamer::categories::classify_query(Some(&query));
    if category == "general" {
        return Ok(json!({"area": Json::Null, "provider": Json::Null}));
    }
    Ok(json!({
        "area": category,
        "provider": default_provider_for(&category),
    }))
}

fn call_search(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.search", search(state, params, cancel))
}

fn search(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let mut params: SearchParams = decode(params).map_err(CallFailure::invalid)?;
    validate_search(&params)?;
    let query = params.query.trim().to_string();
    let provider = params.provider.take().map(|value| value.trim().to_string());
    if let Some(endpoint) = state.search_endpoint_for_tests.clone() {
        let requested = provider.clone();
        let max_results = params.max_results.max(0) as usize;
        let searched = query.clone();
        let allow_private = state.settings.allow_private_addresses;
        return crate::state::run_limited(state, cancel, move |_token, _limits| {
            let exa =
                gossamer::providers::search::ExaProvider::new("test-key".to_string()).with_endpoint(endpoint);
            let mut engine = gossamer::providers::search::SearchEngine::with_providers(
                vec![gossamer::providers::search::SearchProvider::Exa(exa)],
                false,
            );
            let outcome = gossamer::ssrf::with_allow_private_override(Some(allow_private), || {
                engine.search(&searched, max_results, requested.as_deref())
            });
            match outcome {
                Ok(success) => Ok(Json::Array(success.results)),
                Err(error) => Err(CallFailure::new(
                    "ToolFailed",
                    error.get("error").and_then(Json::as_str).unwrap_or("the search failed").to_string(),
                )
                .with_data(error)),
            }
        });
    }
    let settings = state.tool_settings();
    let options = SearchOptions {
        query,
        provider,
        search_only: params.search_only,
        max_results: params.max_results,
        depth: params.depth,
        use_smart: STATIC_FETCH_MODE.to_string(),
        max_tokens: params.max_tokens,
        settings,
    };
    crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::search(options, &token, &limits)
    })
}

fn call_research(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    let params: ResearchParams = parse("gossamer.research", params)?;
    finish("gossamer.research", research(state, params, cancel))
}

fn research(
    state: &PluginState,
    params: ResearchParams,
    cancel: &dyn Fn() -> bool,
) -> Result<Json, CallFailure> {
    let selection = validate_research(&params)?;
    let query = params.query.trim().to_string();
    let options: BTreeMap<String, Json> = params.options.clone().into_iter().collect();
    match selection {
        ResearchSelection::Single(source) => {
            let request =
                SourceRequest { query: query.clone(), max_results: params.max_results as usize, options };
            let records = crate::state::run_source_search(state, source, request, cancel)?;
            Ok(json!({
                "provider": source.id,
                "name": source.name,
                "area": source.area,
                "query": query,
                "providers": [source.id],
                "results": records,
                "errors": [],
            }))
        }
        ResearchSelection::Multi(sources) => {
            let provider_ids: Vec<&str> = sources.iter().map(|source| source.id).collect();
            let area = sources[0].area;
            let mut pairs: Vec<Json> = Vec::new();
            let mut errors: Vec<Json> = Vec::new();
            let mut failure_kinds: Vec<&'static str> = Vec::new();
            for source in &sources {
                if cancel() {
                    return Err(CallFailure::cancelled());
                }
                let request = SourceRequest {
                    query: query.clone(),
                    max_results: params.max_results as usize,
                    options: options.clone(),
                };
                match crate::state::run_source_search(state, source, request, cancel) {
                    Ok(records) => pairs.push(json!([source.id, records])),
                    Err(failure) => {
                        failure_kinds.push(failure.kind);
                        let mut entry = Map::new();
                        entry.insert("provider".into(), Json::String(source.id.to_string()));
                        entry.insert("name".into(), Json::String(source.name.to_string()));
                        entry.insert("area".into(), Json::String(source.area.to_string()));
                        entry.insert("kind".into(), Json::String(failure.kind.to_string()));
                        entry.insert("message".into(), Json::String(failure.message.clone()));
                        if let Some(Json::Object(data)) = &failure.data {
                            for (key, value) in data {
                                if key != "provider" && key != "kind" {
                                    entry.insert(key.clone(), value.clone());
                                }
                            }
                        }
                        errors.push(Json::Object(entry));
                    }
                }
            }
            if pairs.is_empty() {
                let details: Vec<String> = errors
                    .iter()
                    .map(|error| {
                        let provider = error.get("provider").and_then(Json::as_str).unwrap_or("");
                        let message = error.get("message").and_then(Json::as_str).unwrap_or("");
                        format!("{provider}: {message}")
                    })
                    .collect();
                let kind = if failure_kinds.windows(2).all(|pair| pair[0] == pair[1]) {
                    failure_kinds.first().copied().unwrap_or("ToolFailed")
                } else {
                    "ToolFailed"
                };
                return Err(CallFailure::new(
                    kind,
                    format!("all requested providers failed: {}", details.join("; ")),
                )
                .with_data(json!({
                    "providers": provider_ids,
                    "results": [],
                    "errors": errors,
                })));
            }
            let merged = gossamer::research_merge::merge_scholarly_records(&Json::Array(pairs));
            Ok(json!({
                "providers": provider_ids,
                "area": area,
                "query": query,
                "results": merged,
                "errors": errors,
            }))
        }
    }
}

fn run_inspect_tool(
    state: &PluginState,
    cancel: &dyn Fn() -> bool,
    options: InspectOptions,
) -> Result<Json, CallFailure> {
    crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::inspect(options, &token, &limits)
    })
}

fn run_extract_tool(
    state: &PluginState,
    cancel: &dyn Fn() -> bool,
    options: ExtractOptions,
) -> Result<Json, CallFailure> {
    crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::extract(options, &token, &limits)
    })
}

fn check_returned_path(folder: &Path, raw: &str, what: &str) -> Result<(), CallFailure> {
    let path = Path::new(raw);
    let absolute = if path.is_absolute() { path.to_path_buf() } else { folder.join(path) };
    if absolute.components().any(|component| matches!(component, Component::ParentDir)) {
        return Err(CallFailure::new("InternalError", format!("{what} leaves the call's staging folder")));
    }
    if !absolute.starts_with(folder) && {
        let root = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        !absolute.starts_with(&root)
    } {
        return Err(CallFailure::new("InternalError", format!("{what} leaves the call's staging folder")));
    }
    if absolute.exists() {
        let root = std::fs::canonicalize(folder)
            .map_err(|err| staging_error(format!("cannot resolve the staging folder: {err}")))?;
        let canonical = std::fs::canonicalize(&absolute)
            .map_err(|err| staging_error(format!("cannot check {what}: {err}")))?;
        if !canonical.starts_with(&root) {
            return Err(CallFailure::new(
                "InternalError",
                format!("{what} leaves the call's staging folder"),
            ));
        }
    }
    Ok(())
}

fn validate_stored_report(folder: &Path, stored: &Json, what: &str) -> Result<(), CallFailure> {
    for key in ["directory", "original", "markdown", "markdown_path", "bytes_path", "text_path"] {
        if let Some(raw) = stored.get(key).and_then(Json::as_str) {
            check_returned_path(folder, raw, &format!("{what} {key}"))?;
        }
    }
    if let Some(resources) = stored.get("resources") {
        if let Some(raw) = resources.get("dir").and_then(Json::as_str) {
            check_returned_path(folder, raw, &format!("{what} resources dir"))?;
        }
        if let Some(files) = resources.get("files").and_then(Json::as_array) {
            for file in files.iter().filter_map(Json::as_str) {
                let path = Path::new(file);
                if path.is_absolute() {
                    check_returned_path(folder, file, &format!("{what} resource file"))?;
                } else if path.components().any(|component| matches!(component, Component::ParentDir)) {
                    return Err(CallFailure::new(
                        "InternalError",
                        format!("{what} resource file leaves the staging folder"),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn inspect_stored_report(folder: &Path, report: &Json, source: &str) -> Result<Json, CallFailure> {
    let markdown = report.get("markdown").and_then(Json::as_str).map(str::to_string);
    let resources = report.get("resources").cloned().unwrap_or_else(|| json!({}));
    let chars = markdown
        .as_deref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| text.chars().count())
        .unwrap_or(0);
    let mut stored = json!({
        "stored": true,
        "source": source,
        "directory": folder.to_string_lossy(),
        "dir": folder.to_string_lossy(),
        "chars": chars,
        "resources": resources,
    });
    if let Some(markdown) = markdown {
        stored["markdown"] = Json::String(markdown.clone());
        stored["markdown_path"] = Json::String(markdown);
    }
    validate_stored_report(folder, &stored, "stored page")?;
    Ok(stored)
}

fn format_label(source: &str, bytes: &[u8], content_type: Option<&str>) -> String {
    if bytes.starts_with(b"%PDF-") {
        return "pdf".to_string();
    }
    let clean = source.split(['?', '#']).next().unwrap_or(source);
    let clean = clean.split(['/', '\\']).next_back().unwrap_or(clean);
    let extension = clean
        .rsplit_once('.')
        .map(|(stem, ext)| if stem.is_empty() { String::new() } else { ext.to_ascii_lowercase() })
        .unwrap_or_default();
    let by_extension = match extension.as_str() {
        "pdf" => Some("pdf"),
        "docx" | "doc" | "pptx" | "ppt" | "ods" => Some(extension.as_str()),
        "xlsx" | "xls" | "xlsb" => Some(extension.as_str()),
        "html" | "htm" | "xhtml" => Some("html"),
        "xml" | "rss" | "atom" => Some("feed"),
        "txt" | "md" | "json" | "csv" => Some("text"),
        _ => None,
    };
    let mime = content_type.unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let by_mime = match mime.as_str() {
        "application/pdf" => Some("pdf"),
        "text/html" | "application/xhtml+xml" => Some("html"),
        "text/xml" | "application/xml" | "application/rss+xml" | "application/atom+xml" => Some("feed"),
        "text/plain" | "text/markdown" | "text/csv" | "application/json" => Some("text"),
        "application/msword" => Some("doc"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some("docx"),
        "application/vnd.ms-excel" => Some("xls"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some("xlsx"),
        "application/vnd.ms-powerpoint" => Some("ppt"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some("pptx"),
        "application/vnd.oasis.opendocument.spreadsheet" => Some("ods"),
        _ => None,
    };
    if let Some(label) = by_mime {
        return label.to_string();
    }
    if let Some(label) = by_extension {
        return label.to_string();
    }
    if !bytes.is_empty() {
        if std::str::from_utf8(bytes).is_ok() {
            return "text".to_string();
        }
        if !extension.is_empty() {
            return extension;
        }
    }
    "text".to_string()
}

struct SourceFacts {
    bytes: Option<u64>,
    format: String,
    resolved: String,
    final_url: Option<String>,
    content_type: Option<String>,
}

fn local_source_facts(source: &str) -> SourceFacts {
    let bytes = std::fs::metadata(source).map(|meta| meta.len()).unwrap_or(0);
    let mut sample = Vec::new();
    if let Ok(mut file) = std::fs::File::open(source) {
        use std::io::Read;
        let mut buffer = [0u8; 512];
        if let Ok(read) = file.read(&mut buffer) {
            sample.extend_from_slice(&buffer[..read]);
        }
    }
    SourceFacts {
        bytes: Some(bytes),
        format: format_label(source, &sample, None),
        resolved: source.to_string(),
        final_url: None,
        content_type: None,
    }
}

fn string_field(value: Option<&Json>, key: &str) -> Option<String> {
    value
        .and_then(|value| value.get(key))
        .and_then(Json::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn read_original_sample(path: &str) -> Option<(u64, Vec<u8>)> {
    let metadata = std::fs::metadata(path).ok()?;
    let mut sample = Vec::new();
    if let Ok(mut file) = std::fs::File::open(path) {
        use std::io::Read;
        let mut buffer = [0u8; 512];
        if let Ok(read) = file.read(&mut buffer) {
            sample.extend_from_slice(&buffer[..read]);
        }
    }
    Some((metadata.len(), sample))
}

fn url_source_facts(
    source: &str,
    answer: &Json,
    store_answer: Option<&Json>,
    stored: Option<&Json>,
) -> SourceFacts {
    let final_url = string_field(Some(answer), "final_url")
        .or_else(|| store_answer.and_then(|value| string_field(Some(value), "final_url")));
    let content_type = string_field(Some(answer), "content_type")
        .or_else(|| store_answer.and_then(|value| string_field(Some(value), "content_type")));
    let resolved = final_url
        .clone()
        .or_else(|| string_field(Some(answer), "source"))
        .or_else(|| store_answer.and_then(|value| string_field(Some(value), "source")))
        .unwrap_or_else(|| source.to_string());
    let original = stored
        .and_then(|value| string_field(Some(value), "original"))
        .and_then(|path| read_original_sample(&path).map(|(bytes, sample)| (path, bytes, sample)));
    let (bytes, format) = if let Some((path, bytes, sample)) = original {
        (Some(bytes), format_label(&path, &sample, content_type.as_deref()))
    } else {
        let structured_size = answer
            .get("metadata")
            .and_then(|metadata| metadata.get("file_size_bytes"))
            .and_then(Json::as_u64)
            .or_else(|| answer.get("file_size_bytes").and_then(Json::as_u64));
        let name = final_url.as_deref().unwrap_or(source);
        (structured_size, format_label(name, &[], content_type.as_deref()))
    };
    SourceFacts { bytes, format, resolved, final_url, content_type }
}

fn call_inspect(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.inspect", inspect(state, params, cancel))
}

fn inspect(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let params: InspectParams = decode(params).map_err(CallFailure::invalid)?;
    validate_inspect(&params)?;
    let url = params.url.trim().to_string();
    let query = params.query.map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
    let staging_folder =
        if params.store { Some(fresh_staging_folder(&state.paths.extracts, "extracts")?) } else { None };
    let mut stored_call: Option<(PathBuf, Json)> = None;
    if let Some(folder) = &staging_folder {
        let store_options = InspectOptions {
            url: url.clone(),
            query: None,
            use_smart: STATIC_FETCH_MODE.to_string(),
            structured: false,
            offset: 0,
            max_chunks: 1,
            store_dir: Some(folder.to_string_lossy().into_owned()),
            max_chars: None,
            settings: state.tool_settings(),
        };
        let report = run_inspect_tool(state, cancel, store_options)?;
        stored_call = Some((folder.clone(), report));
    }
    let options = InspectOptions {
        url: url.clone(),
        query: query.clone(),
        use_smart: STATIC_FETCH_MODE.to_string(),
        structured: params.structured,
        offset: params.offset,
        max_chunks: params.max_chunks,
        store_dir: None,
        max_chars: None,
        settings: state.tool_settings(),
    };
    let mut answer = run_inspect_tool(state, cancel, options)?;
    if !params.structured && params.max_tokens > 0 {
        let cut_by_chars = answer.get("has_more").and_then(Json::as_bool) == Some(true)
            || answer.get("next_offset").is_some_and(|value| !value.is_null());
        let tokens = answer.get("markdown_tokens").and_then(Json::as_i64).unwrap_or(0);
        if cut_by_chars && tokens < params.max_tokens {
            let retry_options = InspectOptions {
                url: url.clone(),
                query: query.clone(),
                use_smart: STATIC_FETCH_MODE.to_string(),
                structured: false,
                offset: params.offset,
                max_chunks: params.max_chunks,
                store_dir: None,
                max_chars: Some(crate::state::inspect_markdown_limit(state.settings.max_output_chars)),
                settings: state.tool_settings(),
            };
            answer = run_inspect_tool(state, cancel, retry_options)?;
        }
    }
    if params.structured {
        let plain_options = InspectOptions {
            url: url.clone(),
            query: None,
            use_smart: STATIC_FETCH_MODE.to_string(),
            structured: false,
            offset: 0,
            max_chunks: 1,
            store_dir: None,
            max_chars: None,
            settings: state.tool_settings(),
        };
        let provenance = run_inspect_tool(state, cancel, plain_options).ok();
        let object = answer
            .as_object_mut()
            .ok_or_else(|| CallFailure::new("ToolFailed", "structured inspect did not return an object"))?;
        let source = provenance.as_ref();
        object.insert("url".into(), Json::String(url.clone()));
        for key in ["final_url", "http_status", "content_type", "follow_up_links"] {
            let value = source.and_then(|value| value.get(key)).cloned().unwrap_or_else(|| {
                if key == "follow_up_links" {
                    json!([])
                } else {
                    Json::Null
                }
            });
            object.insert(key.into(), value);
        }
    } else if params.max_tokens > 0 {
        if let Some(markdown) = answer.get("markdown").and_then(Json::as_str).map(str::to_string) {
            if let Ok(truncated) =
                gossamer::tokens::truncate_to_tokens(&markdown, params.max_tokens, "gpt-4o", "")
            {
                if truncated != markdown {
                    if let Some(object) = answer.as_object_mut() {
                        object.insert(
                            "markdown_tokens".into(),
                            json!(gossamer::tokens::count_tokens(&truncated, "gpt-4o").unwrap_or(0)),
                        );
                        object.insert("truncated".into(), Json::Bool(true));
                        object.insert("markdown".into(), Json::String(truncated));
                    }
                }
            }
        }
    }
    if let Some((folder, report)) = stored_call {
        let stored = inspect_stored_report(&folder, &report, &url)?;
        if let Some(object) = answer.as_object_mut() {
            object.insert("stored".into(), stored);
            object.insert("staging_folder".into(), Json::String(folder.to_string_lossy().into_owned()));
        }
    }
    Ok(answer)
}

const EXTRACT_TRUNCATION_MARKER: &str = "\n\n... [truncated]";

fn structured_answer_truncated(answer: &Json, max_chars: usize) -> bool {
    let marker_chars = EXTRACT_TRUNCATION_MARKER.chars().count();
    let mut budgets = Vec::new();
    let mut budget = max_chars;
    while budget > 240 {
        budget /= 2;
        budgets.push(budget);
    }
    let Some(pages) = answer.get("pages").and_then(Json::as_array) else {
        return false;
    };
    for page in pages {
        for key in ["raw_text", "markdown"] {
            let Some(text) = page.get(key).and_then(Json::as_str) else {
                continue;
            };
            if !text.ends_with(EXTRACT_TRUNCATION_MARKER) {
                continue;
            }
            let chars = text.chars().count();
            if chars > marker_chars && budgets.contains(&(chars - marker_chars)) {
                return true;
            }
        }
    }
    false
}

fn call_extract(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.extract", extract(state, params, cancel))
}

fn extract(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let params: ExtractParams = decode(params).map_err(CallFailure::invalid)?;
    let source = validate_extract(&params)?;
    let is_url = source.starts_with("http://") || source.starts_with("https://");
    let pages = params.pages.as_deref().map(str::trim).filter(|value| !value.is_empty()).map(str::to_string);
    let final_structured = params.structured && pages.is_none();
    let text_limit = crate::state::text_answer_limit(state.settings.max_output_chars);
    let structured_limit = crate::state::structured_answer_limit(state.settings.max_output_chars);
    let staging_folder =
        if params.store { Some(fresh_staging_folder(&state.paths.extracts, "extracts")?) } else { None };
    let folder_string = staging_folder.as_ref().map(|folder| folder.to_string_lossy().into_owned());
    let mut stored_report: Option<(PathBuf, Json)> = None;
    let mut store_answer: Option<Json> = None;
    let pages_with_structured = params.structured && pages.is_some();
    let mut answer = if let Some(folder) = &staging_folder {
        let separate_store = params.structured || pages.is_some();
        if separate_store {
            let store_options = ExtractOptions {
                source: source.clone(),
                tables_as: params.tables_as.clone(),
                include_images: params.include_images && !params.structured,
                structured: false,
                store: true,
                store_dir: folder_string.clone(),
                pages: None,
                prefer_jats: params.prefer_jats,
                max_chars: Some(text_limit),
                settings: state.tool_settings(),
            };
            let stored_answer = run_extract_tool(state, cancel, store_options)?;
            if let Some(stored) = stored_answer.get("stored").filter(|value| !value.is_null()).cloned() {
                stored_report = Some((folder.clone(), stored));
            }
            store_answer = Some(stored_answer);
        }
        if final_structured {
            let options = ExtractOptions {
                source: source.clone(),
                tables_as: params.tables_as.clone(),
                include_images: params.include_images,
                structured: true,
                store: false,
                store_dir: None,
                pages: None,
                prefer_jats: params.prefer_jats,
                max_chars: Some(structured_limit),
                settings: state.tool_settings(),
            };
            run_extract_tool(state, cancel, options)?
        } else if pages.is_some() {
            let options = ExtractOptions {
                source: source.clone(),
                tables_as: params.tables_as.clone(),
                include_images: false,
                structured: false,
                store: false,
                store_dir: None,
                pages: pages.clone(),
                prefer_jats: params.prefer_jats,
                max_chars: Some(text_limit),
                settings: state.tool_settings(),
            };
            let mut answer = run_extract_tool(state, cancel, options)?;
            if pages_with_structured {
                if let Some(object) = answer.as_object_mut() {
                    if let Some(content) = object.get("content").cloned() {
                        object.insert("text".into(), content);
                    }
                    object.insert("structured".into(), Json::Null);
                }
            }
            answer
        } else if !separate_store {
            let options = ExtractOptions {
                source: source.clone(),
                tables_as: params.tables_as.clone(),
                include_images: params.include_images,
                structured: false,
                store: true,
                store_dir: folder_string.clone(),
                pages: None,
                prefer_jats: params.prefer_jats,
                max_chars: Some(text_limit),
                settings: state.tool_settings(),
            };
            let answer = run_extract_tool(state, cancel, options)?;
            if let Some(stored) = answer.get("stored").filter(|value| !value.is_null()).cloned() {
                stored_report = Some((folder.clone(), stored));
            }
            store_answer = Some(answer.clone());
            answer
        } else {
            unreachable!("separate store call always answers pages or structured")
        }
    } else {
        let options = ExtractOptions {
            source: source.clone(),
            tables_as: params.tables_as.clone(),
            include_images: params.include_images,
            structured: final_structured,
            store: false,
            store_dir: None,
            pages: pages.clone(),
            prefer_jats: params.prefer_jats,
            max_chars: Some(if final_structured { structured_limit } else { text_limit }),
            settings: state.tool_settings(),
        };
        let mut answer = run_extract_tool(state, cancel, options)?;
        if pages_with_structured {
            if let Some(object) = answer.as_object_mut() {
                if let Some(content) = object.get("content").cloned() {
                    object.insert("text".into(), content);
                }
                object.insert("structured".into(), Json::Null);
            }
        }
        answer
    };
    if let Some((folder, stored)) = stored_report.as_ref() {
        validate_stored_report(folder, stored, "stored document")?;
    }
    let facts = if is_url {
        url_source_facts(
            &source,
            &answer,
            store_answer.as_ref(),
            stored_report.as_ref().map(|(_, stored)| stored),
        )
    } else {
        local_source_facts(&source)
    };
    let content_chars = answer.get("content").and_then(Json::as_str).map(|text| text.chars().count());
    let truncated = if final_structured {
        structured_answer_truncated(&answer, structured_limit)
    } else {
        content_chars.is_some_and(|chars| chars > text_limit)
    };
    let stored_chars =
        stored_report.as_ref().and_then(|(_, stored)| stored.get("markdown_chars").and_then(Json::as_u64));
    let total_chars =
        stored_chars.or_else(|| if !truncated { content_chars.map(|chars| chars as u64) } else { None });
    if let Some((folder, stored)) = stored_report {
        if let Some(object) = answer.as_object_mut() {
            object.insert("stored".into(), stored);
            object.insert("staging_folder".into(), Json::String(folder.to_string_lossy().into_owned()));
        }
    }
    if let Some(object) = answer.as_object_mut() {
        object.insert("bytes".into(), json!(facts.bytes));
        object.insert("format".into(), Json::String(facts.format));
        object.insert("resolved".into(), Json::String(facts.resolved));
        object.insert("final_url".into(), facts.final_url.map(Json::String).unwrap_or(Json::Null));
        object.insert("content_type".into(), facts.content_type.map(Json::String).unwrap_or(Json::Null));
        object.insert("truncated".into(), Json::Bool(truncated));
        if let Some(total_chars) = total_chars {
            object.insert("total_chars".into(), json!(total_chars));
        }
    }
    Ok(answer)
}

fn call_check(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.check", check(state, params, cancel))
}

fn check(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let params: CheckParams = decode(params).map_err(CallFailure::invalid)?;
    validate_check(&params)?;
    let settings = state.tool_settings();
    let options = CheckOptions {
        mode: params.mode,
        urls: params.urls.into_iter().map(|url| url.trim().to_string()).collect(),
        settings,
    };
    crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::check(options, &token, &limits)
    })
}

static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);
const MAX_STAGING_ATTEMPTS: usize = 1000;

fn staging_error(message: impl Into<String>) -> CallFailure {
    CallFailure::new("InternalError", message)
}

/// One plugin-owned staging root, created if needed. A link in its place is
/// refused.
fn prepare_staging_root(directory: &Path, label: &str) -> Result<PathBuf, CallFailure> {
    match std::fs::symlink_metadata(directory) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(staging_error(format!(
                    "the plugin's {label} folder is a link; refusing to follow it"
                )));
            }
            if !meta.is_dir() {
                return Err(staging_error(format!("the plugin's {label} path is not a folder")));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(directory)
                .map_err(|err| staging_error(format!("cannot create {label} folder: {err}")))?;
        }
        Err(err) => return Err(staging_error(format!("cannot inspect {label} folder: {err}"))),
    }
    std::fs::canonicalize(directory)
        .map_err(|err| staging_error(format!("cannot resolve {label} folder: {err}")))
}

/// Ensure *path* still resolves inside the canonical staging root.
fn ensure_within_root(root: &Path, path: &Path, what: &str) -> Result<(), CallFailure> {
    let canonical =
        std::fs::canonicalize(path).map_err(|err| staging_error(format!("cannot check {what}: {err}")))?;
    if !canonical.starts_with(root) {
        return Err(staging_error(format!("{what} leaves the plugin's staging folder")));
    }
    Ok(())
}

/// A new unique folder under one of the plugin's staging roots.
fn fresh_staging_folder(root: &Path, label: &str) -> Result<PathBuf, CallFailure> {
    let canonical_root = prepare_staging_root(root, label)?;
    for _ in 0..MAX_STAGING_ATTEMPTS {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let sequence = NEXT_STAGING.fetch_add(1, Ordering::Relaxed);
        let folder = root.join(format!("{stamp:x}-{:x}-{sequence:x}", std::process::id()));
        match std::fs::create_dir(&folder) {
            Ok(()) => {
                ensure_within_root(&canonical_root, &folder, "the staging folder")?;
                return Ok(folder);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(staging_error(format!("cannot create staging folder: {err}"))),
        }
    }
    Err(staging_error("cannot create a unique staging folder"))
}

/// Reject a path that is itself a link, even a broken one.
fn reject_link(path: &Path, what: &str) -> Result<(), CallFailure> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(staging_error(format!("{what} is a link; refusing to follow it")));
        }
    }
    Ok(())
}

/// The staged file path for a download requested over RPC. Every call gets a
/// new folder inside the plugin's downloads folder, except `resume`, which
/// reuses the source's resume folder. Callers never choose the folder.
fn staging_path(state: &PluginState, source: &str, resume: bool) -> Result<(PathBuf, PathBuf), CallFailure> {
    let downloads = &state.paths.downloads;
    let root = prepare_staging_root(downloads, "downloads")?;
    let name = crate::util::url_file_name(source);
    if !resume {
        let folder = fresh_staging_folder(downloads, "downloads")?;
        return Ok((folder.clone(), folder.join(name)));
    }

    let folder = downloads.join(format!("{:016x}", crate::util::fnv1a64(source.trim())));
    match std::fs::symlink_metadata(&folder) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(staging_error("the staging folder is a link; refusing to follow it"));
            }
            if !meta.is_dir() {
                return Err(staging_error("the resume staging path is not a folder"));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(&folder)
                .map_err(|err| staging_error(format!("cannot create staging folder: {err}")))?;
        }
        Err(err) => return Err(staging_error(format!("cannot inspect staging folder: {err}"))),
    }
    ensure_within_root(&root, &folder, "the staging folder")?;
    let target = folder.join(&name);
    let resume_state = folder.join(format!("{name}.gossamer-resume.json"));
    reject_link(&target, "the staged file")?;
    reject_link(&resume_state, "the resume state file")?;
    for path in [&target, &resume_state] {
        if path.exists() {
            ensure_within_root(&root, path, "the staged file")?;
        }
    }
    Ok((folder, target))
}

fn attempt_error_string(error: Option<&Json>) -> Json {
    match error {
        None | Some(Json::Null) => Json::Null,
        Some(Json::String(text)) => Json::String(text.clone()),
        Some(Json::Object(object)) => Json::String(
            object
                .get("message")
                .and_then(Json::as_str)
                .map(str::to_string)
                .or_else(|| object.get("code").and_then(Json::as_str).map(str::to_string))
                .unwrap_or_else(|| Json::Object(object.clone()).to_string()),
        ),
        Some(other) => Json::String(other.to_string()),
    }
}

fn attempt_row(url: &str, error: Option<&Json>) -> Json {
    json!({"url": url, "error": attempt_error_string(error)})
}

fn normalize_attempt_rows(rows: &[Json], fallback_url: &str) -> Vec<Json> {
    rows.iter()
        .map(|row| {
            let url =
                row.get("url").or_else(|| row.get("source")).and_then(Json::as_str).unwrap_or(fallback_url);
            let error = row.get("error");
            let downloaded = row.get("status").and_then(Json::as_str) == Some("downloaded");
            attempt_row(url, if downloaded { None } else { error })
        })
        .collect()
}

fn download_failure_message(error: Option<&Json>) -> Option<String> {
    match error {
        Some(Json::String(text)) => Some(text.clone()),
        Some(Json::Object(object)) => object
            .get("message")
            .and_then(Json::as_str)
            .map(str::to_string)
            .or_else(|| object.get("code").and_then(Json::as_str).map(str::to_string)),
        _ => None,
    }
}

fn normalize_download_attempts_for_error(data: &Map<String, Json>, source: &str) -> Vec<Json> {
    let array = data
        .get("attempts")
        .and_then(Json::as_array)
        .or_else(|| data.get("error").and_then(|error| error.get("attempts")).and_then(Json::as_array));
    if let Some(rows) = array {
        let normalized = normalize_attempt_rows(rows, source);
        if !normalized.is_empty() {
            return normalized;
        }
    }
    let error_value = data.get("error");
    if let Some(urls) = error_value.and_then(|error| error.get("attempted_urls")).and_then(Json::as_array) {
        let rows: Vec<Json> = urls
            .iter()
            .filter_map(Json::as_str)
            .map(|url| attempt_row(url, Some(error_value.unwrap_or(&Json::Null))))
            .collect();
        if !rows.is_empty() {
            return rows;
        }
    }
    let url = error_value
        .and_then(|error| error.get("url"))
        .and_then(Json::as_str)
        .filter(|url| !url.trim().is_empty())
        .or_else(|| data.get("source").and_then(Json::as_str).filter(|url| !url.trim().is_empty()))
        .unwrap_or(source);
    let message = download_failure_message(error_value);
    vec![json!({
        "url": url,
        "error": message.map(Json::String).unwrap_or(Json::Null),
    })]
}

fn call_download(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.download", download(state, params, cancel))
}

fn download(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let params: DownloadParams = decode(params).map_err(CallFailure::invalid)?;
    validate_download(Some(state), &params)?;
    let source = params.source.trim().to_string();
    let (folder, target) = staging_path(state, &source, params.resume)?;
    let folder_text = folder.to_string_lossy().into_owned();
    let target_text = target.to_string_lossy().into_owned();
    let output_path = target_text.clone();
    let max_bytes = if params.max_bytes == 0 { state.settings.max_download_bytes } else { params.max_bytes };
    let settings = state.tool_settings();
    let request_source = source.clone();
    let options = DownloadOptions {
        source,
        output_path: output_path.clone(),
        overwrite: params.overwrite,
        min_bytes: params.min_bytes,
        max_bytes,
        expect_format: params.expect_format,
        resume: params.resume,
        try_mirrors: params.try_mirrors,
        settings,
    };
    let result = crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::download(options, &token, &limits)
    });
    match result {
        Ok(mut value) => {
            let existing_attempts = value
                .get("attempts")
                .and_then(Json::as_array)
                .map(|rows| normalize_attempt_rows(rows, &request_source));
            let attempts = existing_attempts
                .filter(|rows| !rows.is_empty())
                .unwrap_or_else(|| vec![attempt_row(&request_source, None)]);
            let resumed = value.get("resumed").and_then(Json::as_bool).unwrap_or(false);
            check_returned_path(&folder, &target_text, "the downloaded file")?;
            if let Some(object) = value.as_object_mut() {
                object.insert("file".into(), Json::String(target_text.clone()));
                object.insert("staging_folder".into(), Json::String(folder_text.clone()));
                object.insert("resumed".into(), Json::Bool(resumed));
                object.insert("attempts".into(), Json::Array(attempts));
            }
            Ok(value)
        }
        Err(mut failure) => {
            let mut data = match failure.data.take() {
                Some(Json::Object(object)) => object,
                Some(other) => {
                    let mut object = Map::new();
                    object.insert("value".into(), other);
                    object
                }
                None => Map::new(),
            };
            let attempts = normalize_download_attempts_for_error(&data, &request_source);
            let resumed = data.get("resumed").and_then(Json::as_bool).unwrap_or(false);
            let source_value =
                data.get("source").cloned().unwrap_or_else(|| Json::String(request_source.clone()));
            data.insert("source".into(), source_value);
            data.insert("staging_folder".into(), Json::String(folder_text));
            data.insert("file".into(), Json::String(target_text));
            data.insert("resumed".into(), Json::Bool(resumed));
            data.insert("attempts".into(), Json::Array(attempts));
            failure.data = Some(Json::Object(data));
            Err(failure)
        }
    }
}

fn call_locate_pdf(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.locate_pdf", locate_pdf(state, params, cancel))
}

fn locate_pdf(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let params: LocatePdfParams = decode(params).map_err(CallFailure::invalid)?;
    validate_locate_pdf(&params)?;
    let options = LocatePdfOptions { doi: params.doi.trim().to_string(), settings: state.tool_settings() };
    crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::locate_pdf(options, &token, &limits)
    })
}

fn call_discover(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.discover", discover(state, params, cancel))
}

fn discover(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let params: DiscoverParams = decode(params).map_err(CallFailure::invalid)?;
    validate_discover(&params)?;
    let settings = state.tool_settings();
    let options = DiscoverOptions { url: params.url.trim().to_string(), settings };
    crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::discover(options, &token, &limits)
    })
}

fn call_crawl(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.crawl", crawl(state, params, cancel))
}

fn crawl(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let params: CrawlParams = decode(params).map_err(CallFailure::invalid)?;
    validate_crawl(&params)?;
    let settings = state.tool_settings();
    let options = CrawlOptions {
        root_url: params.root_url.trim().to_string(),
        query: params.query.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()),
        max_depth: params.max_depth,
        max_pages: params.max_pages,
        min_score: params.min_score,
        same_host: params.same_host,
        excerpts: params.excerpts,
        search_prior: params.search_prior,
        seed_urls: params.seed_urls.into_iter().map(|url| url.trim().to_string()).collect(),
        use_smart: STATIC_FETCH_MODE.to_string(),
        settings,
    };
    crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::crawl(options, &token, &limits)
    })
}

fn call_cite(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, Json> {
    finish("gossamer.cite", cite(state, params, cancel))
}

fn cite_group(
    state: &PluginState,
    cancel: &dyn Fn() -> bool,
    style: &str,
    params: &CiteParams,
    items: Vec<String>,
    from_pdf: bool,
) -> Result<Json, CallFailure> {
    let options = CiteOptions {
        style: style.to_string(),
        dedupe: params.dedupe,
        from_pdf,
        results: items,
        enrich: params.enrich,
        settings: state.tool_settings(),
    };
    crate::state::run_tool(state, cancel, move |_, token, limits| {
        gossamer::tools::cite(options, &token, &limits)
    })
}

fn cite(state: &PluginState, params: Json, cancel: &dyn Fn() -> bool) -> Result<Json, CallFailure> {
    let params: CiteParams = decode(params).map_err(CallFailure::invalid)?;
    validate_cite(&params)?;
    let style = params.style.trim().to_ascii_lowercase();
    let mut parts: Vec<Json> = Vec::new();
    if !params.results.is_empty() {
        parts.push(cite_group(state, cancel, &style, &params, params.results.clone(), false)?);
    }
    if !params.files.is_empty() {
        parts.push(cite_group(state, cancel, &style, &params, params.files.clone(), true)?);
    }
    let value = if parts.len() == 1 {
        parts.pop().unwrap_or(Json::Null)
    } else if style == "csl-json" {
        let mut combined: Vec<Json> = Vec::new();
        for part in parts {
            match part {
                Json::Array(items) => combined.extend(items),
                other => {
                    return Err(CallFailure::new(
                        "ToolFailed",
                        format!("csl-json output was not a list: {other}"),
                    ));
                }
            }
        }
        Json::Array(combined)
    } else {
        let texts: Vec<String> = parts
            .into_iter()
            .map(|part| match part {
                Json::String(text) => text,
                other => other.to_string(),
            })
            .collect();
        Json::String(texts.join("\n\n"))
    };
    Ok(match value {
        Json::String(text) => json!({"style": style, "text": text}),
        other => other,
    })
}

// Each check is a tiny function because `fn` pointers cannot capture their
// validator. They only decode and validate; no network or disk is touched.
fn check_search(params: Json) -> Result<(), String> {
    let params: SearchParams = decode(params)?;
    validate_search(&params).map_err(|failure| failure.message)
}
fn check_research(params: Json) -> Result<(), String> {
    let params: ResearchParams = decode(params)?;
    validate_research(&params).map(|_| ()).map_err(|failure| failure.message)
}
fn check_route(params: Json) -> Result<(), String> {
    let params: RouteParams = decode(params)?;
    validate_route(&params).map(|_| ()).map_err(|failure| failure.message)
}
fn check_inspect(params: Json) -> Result<(), String> {
    let params: InspectParams = decode(params)?;
    validate_inspect(&params).map_err(|failure| failure.message)
}
fn check_extract(params: Json) -> Result<(), String> {
    let params: ExtractParams = decode(params)?;
    validate_extract(&params).map(|_| ()).map_err(|failure| failure.message)
}
fn check_check(params: Json) -> Result<(), String> {
    let params: CheckParams = decode(params)?;
    validate_check(&params).map_err(|failure| failure.message)
}
fn check_download(params: Json) -> Result<(), String> {
    let params: DownloadParams = decode(params)?;
    validate_download(None, &params).map_err(|failure| failure.message)
}
fn check_locate_pdf(params: Json) -> Result<(), String> {
    let params: LocatePdfParams = decode(params)?;
    validate_locate_pdf(&params).map_err(|failure| failure.message)
}
fn check_discover(params: Json) -> Result<(), String> {
    let params: DiscoverParams = decode(params)?;
    validate_discover(&params).map_err(|failure| failure.message)
}
fn check_crawl(params: Json) -> Result<(), String> {
    let params: CrawlParams = decode(params)?;
    validate_crawl(&params).map_err(|failure| failure.message)
}
fn check_cite(params: Json) -> Result<(), String> {
    let params: CiteParams = decode(params)?;
    validate_cite(&params).map_err(|failure| failure.message)
}
fn check_status(params: Json) -> Result<(), String> {
    let _: StatusParams = decode(params)?;
    Ok(())
}

/// Every `gossamer.*` method, in contract order.
pub static METHODS: &[Method] = &[
    Method {
        name: "gossamer.status",
        summary:
            "Liveness, the plugin's folders and limits, the research areas, search providers and sources with their key status (never a key value).",
        defaults: || default_json::<StatusParams>(),
        hints: &[],
        required: &[],
        call: call_status,
        check: check_status,
    },
    Method {
        name: "gossamer.route",
        summary: "Classify a question into a research area and its default source without touching the network.",
        defaults: || default_json::<RouteParams>(),
        hints: &[],
        required: &["query"],
        call: call_route,
        check: check_route,
    },
    Method {
        name: "gossamer.search",
        summary: "Search the web; search_only returns hits, otherwise a research plan reads the top pages. Browser engines are refused.",
        defaults: || default_json::<SearchParams>(),
        hints: &[("provider", "string"), ("max_tokens", "integer")],
        required: &["query"],
        call: call_search,
        check: check_search,
    },
    Method {
        name: "gossamer.research",
        summary: "Search one catalogued research source, or one to four same-area sources merged and deduplicated; query may be blank when a provider option is set.",
        defaults: || default_json::<ResearchParams>(),
        hints: &[("providers", "array<string>"), ("options", "object")],
        required: &[],
        call: call_research,
        check: check_research,
    },
    Method {
        name: "gossamer.inspect",
        summary: "Read a web page as Markdown with links and metadata.",
        defaults: || default_json::<InspectParams>(),
        hints: &[("query", "string")],
        required: &["url"],
        call: call_inspect,
        check: check_inspect,
    },
    Method {
        name: "gossamer.extract",
        summary: "Extract text and tables from an http(s) document address or an absolute local file.",
        defaults: || default_json::<ExtractParams>(),
        hints: &[("pages", "string"), ("file", "string")],
        required: &[],
        call: call_extract,
        check: check_extract,
    },
    Method {
        name: "gossamer.check",
        summary: "Probe whether addresses are reachable.",
        defaults: || default_json::<CheckParams>(),
        hints: &[("urls", "array<string>")],
        required: &["urls"],
        call: call_check,
        check: check_check,
    },
    Method {
        name: "gossamer.download",
        summary: "Download a file into a fresh folder in the plugin's staging folder (resume reuses its folder) and name the file in the answer.",
        defaults: || default_json::<DownloadParams>(),
        hints: &[("try_mirrors", "array<string>")],
        required: &["source"],
        call: call_download,
        check: check_download,
    },
    Method {
        name: "gossamer.locate_pdf",
        summary: "Find open-access PDF addresses for a DOI.",
        defaults: || default_json::<LocatePdfParams>(),
        hints: &[],
        required: &["doi"],
        call: call_locate_pdf,
        check: check_locate_pdf,
    },
    Method {
        name: "gossamer.discover",
        summary: "Discover feeds and sitemaps for a site.",
        defaults: || default_json::<DiscoverParams>(),
        hints: &[],
        required: &["url"],
        call: call_discover,
        check: check_discover,
    },
    Method {
        name: "gossamer.crawl",
        summary: "Crawl a small, focused part of a site.",
        defaults: || default_json::<CrawlParams>(),
        hints: &[("query", "string"), ("seed_urls", "array<string>")],
        required: &["root_url"],
        call: call_crawl,
        check: check_crawl,
    },
    Method {
        name: "gossamer.cite",
        summary:
            "Format citations from DOIs, http(s) addresses and records, or from absolute local PDF files.",
        defaults: || default_json::<CiteParams>(),
        hints: &[("results", "array<string>"), ("files", "array<string>")],
        required: &[],
        call: call_cite,
        check: check_cite,
    },
];

/// Every `gossamer.*` method, in contract order.
pub fn methods() -> &'static [Method] {
    METHODS
}

/// Look a method up by name.
pub fn method(name: &str) -> Option<&'static Method> {
    METHODS.iter().find(|method| method.name == name)
}

/// Dispatch one `gossamer.*` call against *state*.
pub fn dispatch(
    state: &PluginState,
    name: &str,
    params: &Json,
    cancelled: &dyn Fn() -> bool,
) -> Result<Json, Json> {
    let Some(method) = method(name) else {
        return Err(error(METHOD_NOT_FOUND, format!("unknown gossamer RPC method '{name}'")));
    };
    if cancelled() {
        return Err(failure_error(name, CallFailure::cancelled()));
    }
    (method.call)(state, params.clone(), cancelled)
}

/// The service-mode RPC handler (`plugin_common::service::ServiceConfig::rpc`).
pub fn service_rpc(name: &str, params: &Json, cancel: &AtomicBool) -> Result<Json, Json> {
    let state = match shared() {
        Ok(state) => state,
        Err(message) => {
            return Err(error(INTERNAL_ERROR, format!("{name}: {message}")));
        }
    };
    let cancelled = || cancel.load(Ordering::Acquire);
    dispatch(&state, name, params, &cancelled)
}

/// Keep the generated contract honest about the source catalogue helper used
/// by the research parameter validation.
#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeSet;

    #[test]
    fn method_names_are_exact_and_unique() {
        let names: Vec<&str> = methods().iter().map(|method| method.name).collect();
        assert_eq!(
            names,
            [
                "gossamer.status",
                "gossamer.route",
                "gossamer.search",
                "gossamer.research",
                "gossamer.inspect",
                "gossamer.extract",
                "gossamer.check",
                "gossamer.download",
                "gossamer.locate_pdf",
                "gossamer.discover",
                "gossamer.crawl",
                "gossamer.cite",
            ]
        );
        let unique: BTreeSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len());
    }

    #[test]
    fn params_reject_unknown_fields() {
        for method in methods() {
            let mut object = (method.defaults)().as_object().cloned().expect("object defaults");
            object.insert("cache_dir".into(), json!("chosen"));
            assert!(
                (method.check)(Json::Object(object)).is_err(),
                "{} accepted a cache_dir argument",
                method.name
            );
        }
    }

    #[test]
    fn research_validation_uses_the_catalogue() {
        let source = research_sources().first().expect("catalogue");
        let params = ResearchParams {
            query: "rust".into(),
            provider: source.id.into(),
            providers: Vec::new(),
            max_results: 1,
            options: Map::new(),
        };
        assert!(validate_research(&params).is_ok());
        let mut bad = params.clone();
        bad.provider = "not-a-source".into();
        let err = validate_research(&bad).unwrap_err();
        assert_eq!(err.kind, "InvalidRequest");
        assert!(err.message.contains(source.id), "{}", err.message);
    }
}
