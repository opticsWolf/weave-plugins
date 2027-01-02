// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch Download File work: lists of addresses and scholarly records,
//! PDF-only staging, per-file deadlines, stable names and paper-list updates.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gossamer::openaccess::{normalize_doi, oa_candidate, unpaywall_candidates};
use gossamer::sources::{openalex_work_by_doi, SourceContext};
use gossamer::tools::DownloadOptions;
use serde_json::{Map, Value as Json};

use crate::papers;
use crate::state::{self, CallFailure, PluginState};

/// One input item for Download File.
#[derive(Debug, Clone)]
pub enum DownloadItem {
    /// A plain http(s) address.
    Address(String),
    /// A scholarly or paper-list record.
    Record(Map<String, Json>),
}

/// Parsed `address` input. A plain one-line address keeps the original
/// single-file behaviour.
#[derive(Debug, Clone)]
pub enum ParsedInput {
    /// One plain address.
    SingleAddress(String),
    /// A list of addresses and/or records.
    Items(Vec<DownloadItem>),
}

/// Parse the `address` control/input: one string (or several whitespace-
/// separated lines), a JSON list, a single record or a list from another
/// node.
pub fn parse_input(value: &Json) -> Result<ParsedInput, String> {
    match value {
        Json::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Err("'address' is required".into());
            }
            if trimmed.starts_with('[') || trimmed.starts_with('{') {
                if let Ok(parsed) = serde_json::from_str::<Json>(trimmed) {
                    if !matches!(parsed, Json::String(_)) {
                        return parse_structured(&parsed);
                    }
                }
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() == 1 {
                Ok(ParsedInput::SingleAddress(parts[0].to_string()))
            } else {
                Ok(ParsedInput::Items(
                    parts.into_iter().map(|part| DownloadItem::Address(part.to_string())).collect(),
                ))
            }
        }
        Json::Array(_) | Json::Object(_) => parse_structured(value),
        Json::Null => Err("'address' is required".into()),
        _ => Err("'address' must be an http(s) address, a list of addresses or records".into()),
    }
}

fn parse_structured(value: &Json) -> Result<ParsedInput, String> {
    let mut items = Vec::new();
    match value {
        Json::Array(entries) => {
            for entry in entries {
                match entry {
                    Json::String(text) => {
                        for part in text.split_whitespace() {
                            items.push(DownloadItem::Address(part.to_string()));
                        }
                    }
                    Json::Object(object) => items.push(DownloadItem::Record(object.clone())),
                    Json::Null => {}
                    _ => {
                        return Err("'address' list entries must be addresses or paper records".into());
                    }
                }
            }
        }
        Json::Object(object) => {
            if object.get("format").and_then(Json::as_str) == Some(papers::LIST_FORMAT) {
                if let Some(list) = object.get("papers").and_then(Json::as_array) {
                    for entry in list {
                        let Some(record) = entry.as_object() else {
                            return Err("paper list entries must be records".into());
                        };
                        items.push(DownloadItem::Record(record.clone()));
                    }
                    if items.is_empty() {
                        return Err("'address' paper list has no papers".into());
                    }
                    return Ok(ParsedInput::Items(items));
                }
            }
            items.push(DownloadItem::Record(object.clone()));
        }
        _ => return Err("'address' is required".into()),
    }
    if items.is_empty() {
        return Err("'address' list is empty".into());
    }
    Ok(ParsedInput::Items(items))
}

/// Pick a non-existing path in *folder*, adding `-1`, `-2`, ... when needed.
pub fn unique_target(folder: &Path, name: &str) -> PathBuf {
    let candidate = folder.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or("download");
    let extension = path.extension().and_then(|value| value.to_str());
    for index in 1..10_000 {
        let next = match extension {
            Some(ext) => format!("{stem}-{index}.{ext}"),
            None => format!("{stem}-{index}"),
        };
        let candidate = folder.join(next);
        if !candidate.exists() {
            return candidate;
        }
    }
    folder.join(format!("{stem}-{}", std::process::id()))
}

fn temp_sibling(target: &Path) -> PathBuf {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let name = target.file_name().and_then(|value| value.to_str()).unwrap_or("download.pdf");
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let mut path = parent.join(format!(".{name}.{}.{stamp}.part", std::process::id()));
    let mut counter = 0u32;
    while path.exists() {
        counter += 1;
        path = parent.join(format!(".{name}.{}.{stamp}.{counter}.part", std::process::id()));
    }
    path
}

/// The outcome of one batch run.
#[derive(Debug, Clone)]
pub struct BatchResult {
    /// First saved (or already present) file path.
    pub first_file: String,
    /// Every saved or already present file path, in input order.
    pub files: Vec<String>,
    /// Input records with `file` added where known.
    pub records: Vec<Json>,
    /// Failures, each with `title`, `doi`, `reason` and `message`.
    pub failures: Vec<Json>,
    /// Totals for the status display.
    pub saved: usize,
    pub skipped: usize,
    pub failed: usize,
    pub processed: usize,
    pub not_attempted: usize,
    pub list_update_failures: usize,
    pub total: usize,
}

struct RecordNames {
    base: String,
    tag: String,
    collides: bool,
}

fn plan_record_names(folder: &Path, items: &[DownloadItem]) -> HashMap<usize, RecordNames> {
    let mut records: Vec<(usize, String, String)> = Vec::new();
    let mut base_identities: HashMap<String, HashSet<String>> = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        let DownloadItem::Record(record) = item else {
            continue;
        };
        let base = papers::record_pdf_filename(folder, record);
        let tag = papers::identity_tag(record);
        base_identities.entry(base.clone()).or_default().insert(tag.clone());
        records.push((index, base, tag));
    }
    let mut planned = HashMap::new();
    for (index, base, tag) in records {
        let collides = base_identities.get(&base).is_some_and(|set| set.len() > 1);
        planned.insert(index, RecordNames { base, tag, collides });
    }
    planned
}

enum TargetChoice {
    Existing(PathBuf),
    New(PathBuf),
}

fn record_target(
    state: &PluginState,
    folder: &Path,
    record: &Map<String, Json>,
    names: &RecordNames,
) -> TargetChoice {
    let base = folder.join(&names.base);
    if base.is_file() {
        let owner = index_owner(state, &base);
        if owner.as_deref() == Some(names.tag.as_str()) || (owner.is_none() && !names.collides) {
            return TargetChoice::Existing(base);
        }
    } else if !names.collides {
        return TargetChoice::New(base);
    }
    let mut attempt = 1usize;
    loop {
        let suffix = if attempt == 1 { names.tag.clone() } else { format!("{}-{attempt}", names.tag) };
        let path = folder.join(papers::record_pdf_filename_with_suffix(folder, record, Some(&suffix)));
        if path.is_file() {
            let owner = index_owner(state, &path);
            if owner.is_none() || owner.as_deref() == Some(names.tag.as_str()) {
                return TargetChoice::Existing(path);
            }
            attempt += 1;
        } else {
            return TargetChoice::New(path);
        }
    }
}

thread_local! {
    static ARXIV_PDF_BASE_FOR_TESTS: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Point arXiv PDF links at a local test server on this thread only.
#[doc(hidden)]
pub fn set_arxiv_base_for_tests(base: Option<String>) {
    ARXIV_PDF_BASE_FOR_TESTS.with(|slot| *slot.borrow_mut() = base);
}

fn arxiv_pdf_address(id: &str) -> String {
    let base = ARXIV_PDF_BASE_FOR_TESTS.with(|slot| slot.borrow().clone());
    match base {
        Some(base) => format!("{}/{}.pdf", base.trim_end_matches('/'), id),
        None => format!("https://arxiv.org/pdf/{id}.pdf"),
    }
}

enum ToolStop {
    Cancelled,
    Timeout(String),
    Failed(CallFailure),
}

fn classify_failure(failure: &CallFailure) -> (String, String) {
    let code = failure
        .data
        .as_ref()
        .and_then(|data| data.get("error"))
        .and_then(|error| error.get("code"))
        .and_then(Json::as_str)
        .unwrap_or("");
    let status = failure
        .data
        .as_ref()
        .and_then(|data| data.get("error"))
        .and_then(|error| error.get("http_status"))
        .and_then(Json::as_i64);
    let message = failure.message.clone();
    if failure.kind == "Cancelled" {
        return ("cancelled".into(), message);
    }
    if failure.kind == "LimitExceeded" || failure.kind == "Timeout" {
        return ("timed out".into(), message);
    }
    match code {
        "too_large" | "too_small" => ("too large".into(), message),
        "access_denied" | "bot_wall" | "url_rejected" | "robots_disallowed" => ("refused".into(), message),
        "unexpected_content" | "invalid_file" => ("not a PDF".into(), message),
        "http_error" if matches!(status, Some(401 | 403 | 406 | 451)) => ("refused".into(), message),
        "not_found" | "http_error" if matches!(status, Some(404 | 410)) => ("not available".into(), message),
        "local_write_error" => ("write failed".into(), message),
        "network_error" => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("limit") || lower.contains("too large") || lower.contains("exceed") {
                ("too large".into(), message)
            } else {
                ("download failed".into(), message)
            }
        }
        _ => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("too large") || lower.contains("exceed") {
                ("too large".into(), message)
            } else if lower.contains("pdf") || lower.contains("html") {
                ("not a PDF".into(), message)
            } else if lower.contains("denied") || lower.contains("blocked") || lower.contains("robots") {
                ("refused".into(), message)
            } else {
                ("download failed".into(), message)
            }
        }
    }
}

fn run_download(
    state: &PluginState,
    source: &str,
    target: &Path,
    expect_format: &str,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Json, ToolStop> {
    let source = source.to_string();
    let target_text = target.to_string_lossy().into_owned();
    let expect_format = expect_format.to_string();
    let max_bytes = state.settings.max_download_bytes;
    let cleanup = target.to_path_buf();
    let result = state::run_tool_until(state, cancelled, deadline, move |settings, token, limits| {
        let options = DownloadOptions {
            source,
            output_path: target_text,
            overwrite: false,
            min_bytes: 1,
            max_bytes,
            expect_format,
            resume: false,
            try_mirrors: Vec::new(),
            settings,
        };
        let result = gossamer::tools::download(options, &token, &limits);
        if result.is_err() {
            // A cancelled or failed attempt never leaves a staging file.
            let _ = fs::remove_file(&cleanup);
        }
        result
    });
    match result {
        Ok(value) => Ok(value),
        Err(failure) if failure.kind == "Cancelled" || cancelled() => {
            let _ = fs::remove_file(target);
            Err(ToolStop::Cancelled)
        }
        Err(failure) if failure.kind == "LimitExceeded" || failure.kind == "Timeout" => {
            let _ = fs::remove_file(target);
            Err(ToolStop::Timeout(failure.message))
        }
        Err(failure) => {
            let _ = fs::remove_file(target);
            Err(ToolStop::Failed(failure))
        }
    }
}

fn wait_for_thread<T: Send + 'static>(
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ToolStop> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("gossamer-pdf-lookup".to_string()).spawn(move || {
        let _ = tx.send(work());
    });
    if let Err(err) = spawned {
        return Err(ToolStop::Failed(CallFailure::new(
            "InternalError",
            format!("cannot start a lookup thread: {err}"),
        )));
    }
    loop {
        if cancelled() {
            return Err(ToolStop::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(ToolStop::Timeout("the per-file time limit was reached".into()));
        }
        let wait = (deadline - now).min(Duration::from_millis(15));
        match rx.recv_timeout(wait) {
            Ok(value) => return Ok(value),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(ToolStop::Failed(CallFailure::new(
                    "InternalError",
                    "the lookup worker stopped unexpectedly",
                )));
            }
        }
    }
}

fn candidate_urls(candidates: &[Json]) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for candidate in candidates {
        let pdf = candidate
            .get("pdf_url")
            .and_then(Json::as_str)
            .filter(|url| !url.trim().is_empty())
            .map(str::to_string)
            .or_else(|| {
                if candidate.get("kind").and_then(Json::as_str) == Some("pdf") {
                    candidate
                        .get("url")
                        .and_then(Json::as_str)
                        .filter(|url| !url.trim().is_empty())
                        .map(str::to_string)
                } else {
                    None
                }
            });
        if let Some(url) = pdf {
            if seen.insert(url.clone()) {
                urls.push(url);
            }
        }
    }
    urls
}

fn unpaywall_pdf_urls(doi: &str, email: &str) -> Result<Vec<String>, String> {
    let query = email.replace('%', "%25").replace('&', "%26").replace('#', "%23").replace(' ', "%20");
    let url = format!("https://api.unpaywall.org/v2/{doi}?email={query}");
    let (body, _) = gossamer::discovery::fetch_text(&url, 20.0)
        .map_err(|error| error.strip_prefix("ValueError: ").unwrap_or(&error).to_string())?;
    let payload: Json = serde_json::from_str(&body).map_err(|error| error.to_string())?;
    let (candidates, _) = unpaywall_candidates(&payload);
    Ok(candidate_urls(&candidates))
}

fn locate_pdf_sync(state: &PluginState, doi: &str) -> Result<Vec<String>, String> {
    let normalized = normalize_doi(doi)
        .map_err(|error| error.strip_prefix("ValueError: ").unwrap_or(&error).to_string())?;
    let ctx: SourceContext = state.sources.clone();
    let email = std::env::var("GOSSAMER_UNPAYWALL_EMAIL").unwrap_or_default().trim().to_string();
    let openalex_result = openalex_work_by_doi(&ctx, &normalized);
    if let Ok(payload) = &openalex_result {
        let work = payload.pointer("/results/0").cloned().unwrap_or(Json::Null);
        if !work.is_null() {
            let is_oa = work
                .get("open_access")
                .and_then(|value| value.get("is_oa"))
                .and_then(Json::as_bool)
                .unwrap_or(false);
            let mut ordered: Vec<(Json, bool)> = Vec::new();
            if let Some(best) = work.get("best_oa_location").filter(|value| value.is_object()) {
                ordered.push((best.clone(), true));
            }
            if let Some(locations) = work.get("locations").and_then(Json::as_array) {
                ordered.extend(locations.iter().map(|item| (item.clone(), false)));
            }
            let mut candidates = Vec::new();
            for (location, is_best) in ordered {
                if let Some(candidate) = oa_candidate(&location, is_best, is_oa) {
                    candidates.push(candidate);
                }
            }
            let urls = candidate_urls(&candidates);
            if !urls.is_empty() {
                return Ok(urls);
            }
        }
    }
    if !email.is_empty() {
        if let Ok(urls) = unpaywall_pdf_urls(&normalized, &email) {
            if !urls.is_empty() {
                return Ok(urls);
            }
        }
    }
    match openalex_result {
        Ok(_) => Ok(Vec::new()),
        Err(error) => Err(error.message().to_string()),
    }
}

fn lookup_pdf_candidates(
    state: &PluginState,
    doi: &str,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<String>, ToolStop> {
    let lookup_state = PluginState {
        paths: state.paths.clone(),
        settings: state.settings.clone(),
        sources: state.sources.clone(),
        search_endpoint_for_tests: None,
    };
    let doi = doi.to_string();
    wait_for_thread(deadline, cancelled, move || locate_pdf_sync(&lookup_state, &doi)).and_then(|result| {
        result.map_err(|message| ToolStop::Failed(CallFailure::new("LookupFailed", message)))
    })
}

fn download_index_path(state: &PluginState) -> PathBuf {
    state.paths.root.join("download-index.json")
}

fn index_key(target: &Path) -> String {
    let text = papers::absolute_path(&target.to_string_lossy()).to_string_lossy().into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn read_download_index(path: &Path) -> Map<String, Json> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Json>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn index_owner(state: &PluginState, target: &Path) -> Option<String> {
    read_download_index(&download_index_path(state))
        .get(&index_key(target))
        .and_then(Json::as_str)
        .map(str::to_string)
}

fn remember_owner(state: &PluginState, target: &Path, tag: &str) {
    let index_path = download_index_path(state);
    let key = index_key(target);
    let tag = tag.to_string();
    let _ = papers::with_list_lock(&state.paths.root, &index_path, || {
        let mut map = read_download_index(&index_path);
        map.insert(key, Json::String(tag));
        papers::write_atomic(&index_path, &Json::Object(map).to_string())
    });
}

fn failure_entry(title: &str, doi: &str, reason: &str, message: &str) -> Json {
    serde_json::json!({
        "title": title,
        "doi": doi,
        "reason": reason,
        "message": message
    })
}

fn first_five(path: &Path) -> Vec<u8> {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let mut bytes = vec![0u8; 5];
    match file.read(&mut bytes) {
        Ok(read) => bytes.truncate(read),
        Err(_) => bytes.clear(),
    }
    bytes
}

/// Progress and cancellation seen by one batch run.
pub trait BatchObserver {
    /// Whether the host cancelled the node.
    fn is_cancelled(&self) -> bool;
    /// Show a status update.
    fn report(&mut self, message: String);
}

/// Run a batch for a list input. The caller has already validated the folder
/// and checked `max_files`.
pub fn run_batch(
    state: &PluginState,
    folder: &Path,
    items: &[DownloadItem],
    list_path: Option<&Path>,
    max_files: usize,
    observer: &mut dyn BatchObserver,
) -> Result<BatchResult, BatchStop> {
    if observer.is_cancelled() {
        return Err(BatchStop::Cancelled);
    }
    let timeout = state.settings.timeout_seconds;
    let planned_names = plan_record_names(folder, items);
    let record_positions: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| matches!(item, DownloadItem::Record(_)).then_some(index))
        .collect();
    let mut record_outputs: Vec<Json> = record_positions
        .iter()
        .filter_map(|index| match &items[*index] {
            DownloadItem::Record(record) => Some(Json::Object(record.clone())),
            DownloadItem::Address(_) => None,
        })
        .collect();
    let total = items.len();
    let mut result = BatchResult {
        first_file: String::new(),
        files: Vec::new(),
        records: Vec::new(),
        failures: Vec::new(),
        saved: 0,
        skipped: 0,
        failed: 0,
        processed: 0,
        not_attempted: 0,
        list_update_failures: 0,
        total,
    };
    let mut attempts = 0usize;

    for (index, item) in items.iter().enumerate() {
        if observer.is_cancelled() {
            return Err(BatchStop::Cancelled);
        }
        let position = index + 1;
        match item {
            DownloadItem::Address(address) => {
                if attempts >= max_files {
                    result.not_attempted += 1;
                    continue;
                }
                attempts += 1;
                result.processed += 1;
                observer.report(format!("{position} of {total} · starting {address}"));
                if let Err(why) = crate::util::check_http_address(address) {
                    let message = format!("address '{address}' {why}");
                    result.failures.push(failure_entry(address, "", "refused", &message));
                    result.failed += 1;
                    observer.report(format!(
                        "{position} of {total} · {} saved, {} already there, {} failed",
                        result.saved, result.skipped, result.failed
                    ));
                    continue;
                }
                let file_name = crate::util::url_file_name(address);
                let target = unique_target(folder, &file_name);
                let deadline = Instant::now() + Duration::from_secs_f64(timeout);
                let cancel_check = || observer.is_cancelled();
                match run_download(state, address, &target, "auto", deadline, &cancel_check) {
                    Ok(_) => {
                        let saved = target.to_string_lossy().into_owned();
                        if result.first_file.is_empty() {
                            result.first_file = saved.clone();
                        }
                        result.files.push(saved);
                        result.saved += 1;
                    }
                    Err(ToolStop::Cancelled) => return Err(BatchStop::Cancelled),
                    Err(ToolStop::Timeout(message)) => {
                        result.failures.push(failure_entry(address, "", "timed out", &message));
                        result.failed += 1;
                    }
                    Err(ToolStop::Failed(failure)) => {
                        let (reason, message) = classify_failure(&failure);
                        result.failures.push(failure_entry(address, "", &reason, &message));
                        result.failed += 1;
                    }
                }
                observer.report(format!(
                    "{position} of {total} · {} saved, {} already there, {} failed",
                    result.saved, result.skipped, result.failed
                ));
            }
            DownloadItem::Record(record) => {
                let out_slot = record_positions.iter().position(|position| *position == index);
                let title = papers::record_title(record);
                let title_label = if title.is_empty() { "paper".to_string() } else { title.clone() };
                let doi = papers::record_doi(record).unwrap_or_default();
                let raw_file = record
                    .get("file")
                    .and_then(Json::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string);

                let existing_from_record = raw_file.as_ref().map(|file| {
                    if let Some(list) = list_path {
                        papers::resolve_file(list, file)
                    } else {
                        let expanded = crate::util::expand_tilde(file);
                        if expanded.is_absolute() {
                            expanded
                        } else {
                            folder.join(expanded)
                        }
                    }
                });
                if let Some(existing) = existing_from_record.filter(|path| path.is_file()) {
                    let existing_text = existing.to_string_lossy().into_owned();
                    if let Some(slot) = out_slot {
                        if let Some(Json::Object(map)) = record_outputs.get_mut(slot) {
                            map.insert("file".into(), Json::String(existing_text.clone()));
                        }
                    }
                    if result.first_file.is_empty() {
                        result.first_file = existing_text.clone();
                    }
                    result.files.push(existing_text);
                    result.skipped += 1;
                    result.processed += 1;
                    observer.report(format!(
                        "{position} of {total} · {} saved, {} already there, {} failed",
                        result.saved, result.skipped, result.failed
                    ));
                    continue;
                }

                let planned = planned_names.get(&index).expect("planned record");
                let target = match record_target(state, folder, record, planned) {
                    TargetChoice::Existing(existing) => {
                        let target_text = existing.to_string_lossy().into_owned();
                        if let Some(slot) = out_slot {
                            if let Some(Json::Object(map)) = record_outputs.get_mut(slot) {
                                map.insert("file".into(), Json::String(target_text.clone()));
                            }
                        }
                        if let Some(list) = list_path {
                            if let Err(message) =
                                papers::update_file(&state.paths.root, list, record, &existing)
                            {
                                result.failures.push(failure_entry(
                                    &title_label,
                                    &doi,
                                    "list update failed",
                                    &message,
                                ));
                                result.list_update_failures += 1;
                            }
                        }
                        if result.first_file.is_empty() {
                            result.first_file = target_text.clone();
                        }
                        result.files.push(target_text);
                        result.skipped += 1;
                        result.processed += 1;
                        observer.report(format!(
                            "{position} of {total} · {} saved, {} already there, {} failed",
                            result.saved, result.skipped, result.failed
                        ));
                        continue;
                    }
                    TargetChoice::New(path) => path,
                };

                if attempts >= max_files {
                    result.not_attempted += 1;
                    continue;
                }
                attempts += 1;
                result.processed += 1;
                observer.report(format!("{position} of {total} · starting {title_label}"));

                let deadline = Instant::now() + Duration::from_secs_f64(timeout);
                let arxiv_url = papers::record_arxiv(record).map(|id| arxiv_pdf_address(&id));
                let mut candidates = papers::record_pdf_candidates(record);
                let mut arxiv_added =
                    arxiv_url.as_ref().is_some_and(|url| candidates.iter().any(|item| item == url));
                let mut lookup_done = false;
                let mut lookup_problem: Option<(String, String)> = None;
                if candidates.is_empty() {
                    if let Some(doi_value) = papers::record_doi(record) {
                        lookup_done = true;
                        let cancel_check = || observer.is_cancelled();
                        match lookup_pdf_candidates(state, &doi_value, deadline, &cancel_check) {
                            Ok(found) if !found.is_empty() => candidates = found,
                            Ok(_) => {
                                lookup_problem = Some((
                                    "no free PDF".into(),
                                    format!("No open-access PDF was found for DOI {doi_value}."),
                                ));
                            }
                            Err(ToolStop::Cancelled) => return Err(BatchStop::Cancelled),
                            Err(ToolStop::Timeout(message)) => {
                                lookup_problem = Some(("timed out".into(), message));
                            }
                            Err(ToolStop::Failed(failure)) => {
                                lookup_problem = Some((
                                    "lookup failed".into(),
                                    format!("DOI lookup failed: {}", failure.message),
                                ));
                            }
                        }
                    }
                    if !arxiv_added {
                        if let Some(url) = &arxiv_url {
                            if !candidates.iter().any(|item| item == url) {
                                candidates.push(url.clone());
                            }
                            arxiv_added = true;
                        }
                    }
                }
                if candidates.is_empty() {
                    let (reason, message) = if papers::record_doi(record).is_some() {
                        lookup_problem.unwrap_or_else(|| {
                            ("no free PDF".into(), "No open-access PDF could be downloaded.".into())
                        })
                    } else {
                        (
                            "no identifier".into(),
                            "The record has no PDF address, DOI or arXiv identifier.".into(),
                        )
                    };
                    result.failures.push(failure_entry(&title_label, &doi, &reason, &message));
                    result.failed += 1;
                    observer.report(format!(
                        "{position} of {total} · {} saved, {} already there, {} failed",
                        result.saved, result.skipped, result.failed
                    ));
                    continue;
                }

                let mut saved_path: Option<PathBuf> = None;
                let mut last_failure: Option<(String, String)> = None;
                let mut cursor = 0usize;
                loop {
                    while cursor < candidates.len() {
                        if observer.is_cancelled() {
                            return Err(BatchStop::Cancelled);
                        }
                        if Instant::now() >= deadline {
                            last_failure = Some((
                                "timed out".into(),
                                "The per-file time limit was reached before this PDF was saved.".into(),
                            ));
                            break;
                        }
                        let candidate = candidates[cursor].clone();
                        cursor += 1;
                        if let Err(why) = crate::util::check_http_address(&candidate) {
                            last_failure =
                                Some(("refused".into(), format!("PDF address '{candidate}' {why}")));
                            continue;
                        }
                        let temp = temp_sibling(&target);
                        let cancel_check = || observer.is_cancelled();
                        match run_download(state, &candidate, &temp, "pdf", deadline, &cancel_check) {
                            Ok(_) => {
                                if observer.is_cancelled() {
                                    let _ = fs::remove_file(&temp);
                                    return Err(BatchStop::Cancelled);
                                }
                                let bytes = first_five(&temp);
                                if !bytes.starts_with(b"%PDF-") {
                                    let _ = fs::remove_file(&temp);
                                    last_failure = Some((
                                        "not a PDF".into(),
                                        format!("{candidate} did not return PDF content."),
                                    ));
                                    continue;
                                }
                                if target.exists() {
                                    let _ = fs::remove_file(&temp);
                                    last_failure = Some((
                                        "already exists".into(),
                                        format!("The target {} already exists.", target.display()),
                                    ));
                                    break;
                                }
                                match fs::rename(&temp, &target) {
                                    Ok(()) => {
                                        saved_path = Some(target.clone());
                                        break;
                                    }
                                    Err(err) => {
                                        let _ = fs::remove_file(&temp);
                                        last_failure = Some((
                                            "write failed".into(),
                                            format!("Cannot save {}: {err}", target.display()),
                                        ));
                                    }
                                }
                            }
                            Err(ToolStop::Cancelled) => {
                                let _ = fs::remove_file(&temp);
                                return Err(BatchStop::Cancelled);
                            }
                            Err(ToolStop::Timeout(message)) => {
                                let _ = fs::remove_file(&temp);
                                last_failure = Some(("timed out".into(), message));
                                break;
                            }
                            Err(ToolStop::Failed(failure)) => {
                                let _ = fs::remove_file(&temp);
                                last_failure = Some(classify_failure(&failure));
                            }
                        }
                    }
                    if saved_path.is_some() {
                        break;
                    }
                    let mut added = false;
                    if !lookup_done {
                        lookup_done = true;
                        if let Some(doi_value) = papers::record_doi(record) {
                            if Instant::now() < deadline {
                                let cancel_check = || observer.is_cancelled();
                                match lookup_pdf_candidates(state, &doi_value, deadline, &cancel_check) {
                                    Ok(found) => {
                                        for url in found {
                                            if !candidates.iter().any(|item| item == &url) {
                                                candidates.push(url);
                                                added = true;
                                            }
                                        }
                                    }
                                    Err(ToolStop::Cancelled) => return Err(BatchStop::Cancelled),
                                    Err(ToolStop::Timeout(message)) => {
                                        last_failure = Some(("timed out".into(), message));
                                    }
                                    Err(ToolStop::Failed(_)) => {}
                                }
                            }
                        }
                    }
                    if !arxiv_added {
                        if let Some(url) = &arxiv_url {
                            if !candidates.iter().any(|item| item == url) {
                                candidates.push(url.clone());
                                added = true;
                            }
                        }
                        arxiv_added = true;
                    }
                    if !added {
                        break;
                    }
                    if Instant::now() >= deadline {
                        last_failure = Some((
                            "timed out".into(),
                            "The per-file time limit was reached before this PDF was saved.".into(),
                        ));
                        break;
                    }
                }

                if let Some(saved) = saved_path {
                    remember_owner(state, &saved, &planned.tag);
                    let saved_text = saved.to_string_lossy().into_owned();
                    if let Some(slot) = out_slot {
                        if let Some(Json::Object(map)) = record_outputs.get_mut(slot) {
                            map.insert("file".into(), Json::String(saved_text.clone()));
                        }
                    }
                    // Record the file in the connected list through the same
                    // locked read-modify-write used by Paper List.
                    if let Some(list) = list_path {
                        if let Err(message) = papers::update_file(&state.paths.root, list, record, &saved) {
                            result.failures.push(failure_entry(
                                &title_label,
                                &doi,
                                "list update failed",
                                &message,
                            ));
                            result.list_update_failures += 1;
                        }
                    }
                    if result.first_file.is_empty() {
                        result.first_file = saved_text.clone();
                    }
                    result.files.push(saved_text);
                    result.saved += 1;
                } else {
                    let (reason, message) = last_failure.unwrap_or_else(|| {
                        ("no free PDF".into(), "No candidate PDF could be downloaded.".into())
                    });
                    result.failures.push(failure_entry(&title_label, &doi, &reason, &message));
                    result.failed += 1;
                }
                observer.report(format!(
                    "{position} of {total} · {} saved, {} already there, {} failed",
                    result.saved, result.skipped, result.failed
                ));
            }
        }
    }

    result.records = record_outputs;
    Ok(result)
}

/// Why a batch stopped without returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchStop {
    Cancelled,
}
