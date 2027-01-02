// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Paper list files: readable JSON, stable identities, normalised entries,
//! guarded atomic writes and reusable PDF file names.
//!
//! The file is a JSON object:
//!
//! ```json
//! {"format":"gossamer.paper-list","version":1,"papers":[...]}
//! ```
//!
//! Unknown top-level and entry fields are preserved. Stored fields are
//! `title`, `authors`, `year`, `doi`, `address`, `source`, `date_added`,
//! `tags`, `note`, `file` and (when known) `arxiv_id`, `pdf_url`, `venue`,
//! `kind` and `publisher`. The last three come from the library's citation
//! record parser, so whichever source-specific shape a record uses, its
//! journal, work type and publisher are kept. Missing PDFs are marked with the
//! output-only `missing: true` and stored PDF paths are also given as an
//! absolute output-only `resolved_file`; neither is ever written back.

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value as Json};

use crate::util;

/// Top-level format marker for a Gossamer paper list.
pub const LIST_FORMAT: &str = "gossamer.paper-list";
/// Newest list format version this plugin reads and writes.
pub const LIST_VERSION: u64 = 1;

/// The canonical fields every newly added paper carries.
pub const CANONICAL_FIELDS: [&str; 10] =
    ["title", "authors", "year", "doi", "address", "source", "date_added", "tags", "note", "file"];

/// Optional fields kept when known and only filled into existing entries when
/// empty.
pub const OPTIONAL_FIELDS: [&str; 5] = ["arxiv_id", "pdf_url", "venue", "kind", "publisher"];

/// A loaded, validated paper list. `root` preserves unknown top-level fields.
#[derive(Debug, Clone)]
pub struct PaperList {
    /// The path of the list file.
    pub path: PathBuf,
    /// Top-level object; `papers` is updated from [`PaperList::papers`].
    pub root: Map<String, Json>,
    /// Paper entries in file order.
    pub papers: Vec<Map<String, Json>>,
}

impl PaperList {
    /// A brand-new empty list.
    pub fn empty(path: PathBuf) -> PaperList {
        let mut root = Map::new();
        root.insert("format".into(), Json::String(LIST_FORMAT.into()));
        root.insert("version".into(), Json::from(LIST_VERSION));
        root.insert("papers".into(), Json::Array(Vec::new()));
        PaperList { path, root, papers: Vec::new() }
    }

    /// Read and validate an existing list file. A missing file is an error
    /// unless *allow_missing* is set.
    pub fn load(path: &Path, allow_missing: bool) -> Result<PaperList, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if allow_missing {
                    return Ok(PaperList::empty(path.to_path_buf()));
                }
                return Err(format!("paper list file {} does not exist", path.display()));
            }
            Err(err) => return Err(format!("cannot read paper list {}: {err}", path.display())),
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        parse_list_text(path, text)
    }

    /// Serialize the list, keeping unknown top-level fields and writing the
    /// current version and papers.
    pub fn to_text(&self) -> Result<String, String> {
        let mut root = self.root.clone();
        root.insert("format".into(), Json::String(LIST_FORMAT.into()));
        root.insert("version".into(), Json::from(LIST_VERSION));
        root.insert("papers".into(), Json::Array(self.papers.iter().cloned().map(Json::Object).collect()));
        let mut text = serde_json::to_string_pretty(&Json::Object(root))
            .map_err(|err| format!("cannot write paper list: {err}"))?;
        text.push('\n');
        Ok(text)
    }
}

fn parse_list_text(path: &Path, text: &str) -> Result<PaperList, String> {
    let value: Json = serde_json::from_str(text)
        .map_err(|err| format!("paper list {} is damaged: it is not valid JSON ({err})", path.display()))?;
    let Json::Object(root) = value else {
        return Err(format!(
            "{} is not a Gossamer paper list: the top level must be a JSON object",
            path.display()
        ));
    };
    let format = root.get("format").and_then(Json::as_str).unwrap_or("");
    if format != LIST_FORMAT {
        return Err(format!(
            "{} is not a Gossamer paper list: expected format '{LIST_FORMAT}', found '{}'",
            path.display(),
            if format.is_empty() { "(none)" } else { format }
        ));
    }
    let Some(version_value) = root.get("version") else {
        return Err(format!("paper list {} is damaged: it has no format version", path.display()));
    };
    let Some(version) = version_value.as_u64() else {
        return Err(format!(
            "paper list {} is damaged: its format version must be a positive whole number",
            path.display()
        ));
    };
    if version > LIST_VERSION {
        return Err(format!(
            "paper list {} was written by a newer version ({version}); this plugin reads format version {LIST_VERSION}",
            path.display()
        ));
    }
    if version == 0 {
        return Err(format!("paper list {} is damaged: format version 0 is not valid", path.display()));
    }
    let Some(papers_value) = root.get("papers") else {
        return Err(format!("paper list {} is damaged: it has no papers list", path.display()));
    };
    let Some(items) = papers_value.as_array() else {
        return Err(format!("paper list {} is damaged: 'papers' must be a list", path.display()));
    };
    let mut papers = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            return Err(format!(
                "paper list {} is damaged: paper {} is not a JSON object",
                path.display(),
                index + 1
            ));
        };
        papers.push(object.clone());
    }
    Ok(PaperList { path: path.to_path_buf(), root, papers })
}

fn lock_map() -> &'static Mutex<HashMap<String, Arc<Mutex<()>>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve *path* to an absolute path without requiring it to exist.
pub fn absolute_path(path: &str) -> PathBuf {
    let expanded = util::expand_tilde(path);
    if expanded.is_absolute() {
        return expanded;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(expanded)
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn normalise_absolute(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(path)
    };
    // A folder can have two names (a link, a Windows short name). Resolve the
    // part that exists and keep the rest, so both names give the same path.
    for existing in absolute.ancestors() {
        if let Ok(canonical) = std::fs::canonicalize(existing) {
            let canonical = strip_verbatim(canonical);
            return match absolute.strip_prefix(existing) {
                Ok(rest) if !rest.as_os_str().is_empty() => canonical.join(rest),
                _ => canonical,
            };
        }
    }
    absolute
}

fn lock_key(path: &Path) -> String {
    let text = normalise_absolute(path).to_string_lossy().into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

/// Run *work* while holding both an in-process and a cross-process lock for
/// *list_path*. The lock files live under the plugin's own data folder.
pub fn with_list_lock<T>(
    lock_root: &Path,
    list_path: &Path,
    work: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let locks = lock_root.join("locks");
    std::fs::create_dir_all(&locks)
        .map_err(|err| format!("cannot create lock folder {}: {err}", locks.display()))?;
    let key = lock_key(list_path);
    let hash = util::fnv1a64(&key);
    let file_path = locks.join(format!("paper-list-{hash:016x}.lock"));
    let process_lock = {
        let mut map = lock_map().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
    };
    let _process_guard = process_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&file_path)
        .map_err(|err| format!("cannot open paper list lock {}: {err}", file_path.display()))?;
    lock_file.lock().map_err(|err| format!("cannot lock paper list {}: {err}", list_path.display()))?;
    let result = work();
    let _ = lock_file.unlock();
    result
}

/// Atomically replace *target* with *text*: write a sibling temporary file,
/// sync it, then rename it over the target.
pub fn write_atomic(target: &Path, text: &str) -> Result<(), String> {
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|err| format!("cannot create folder {}: {err}", parent.display()))?;
    let name = target
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| format!("invalid file path {}", target.display()))?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let mut temp = parent.join(format!(".{name}.{}.{stamp}.tmp", std::process::id()));
    let mut counter = 0u32;
    while temp.exists() {
        counter += 1;
        temp = parent.join(format!(".{name}.{}.{stamp}.{counter}.tmp", std::process::id()));
    }
    let write_result = (|| -> Result<(), String> {
        use std::io::Write;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)
            .map_err(|err| format!("cannot create temporary file {}: {err}", temp.display()))?;
        file.write_all(text.as_bytes())
            .map_err(|err| format!("cannot write temporary file {}: {err}", temp.display()))?;
        file.sync_all().map_err(|err| format!("cannot sync temporary file {}: {err}", temp.display()))?;
        drop(file);
        std::fs::rename(&temp, target)
            .map_err(|err| format!("cannot replace {}: {err}", target.display()))?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    write_result
}

/// Run *work* with the list locked, loaded afresh (missing files allowed only
/// when *allow_missing* is set), and saved atomically when *work* changes it.
pub fn edit_list<T>(
    lock_root: &Path,
    list_path: &Path,
    allow_missing: bool,
    work: impl FnOnce(&mut PaperList) -> Result<(T, bool), String>,
) -> Result<T, String> {
    with_list_lock(lock_root, list_path, || {
        let mut list = PaperList::load(list_path, allow_missing)?;
        let (value, changed) = work(&mut list)?;
        if changed {
            let text = list.to_text()?;
            write_atomic(list_path, &text)?;
        }
        Ok(value)
    })
}

/// Add records to the list under its lock. Returns `(all papers with missing
/// marks, newly added papers, changed)` and writes the file only when
/// something changed.
pub fn add_records(
    lock_root: &Path,
    list_path: &Path,
    records: &[Map<String, Json>],
    tag: Option<&str>,
    note: Option<&str>,
) -> Result<(Vec<Json>, Vec<Json>, bool), String> {
    let now = utc_now();
    let tags_to_add = split_tags(tag.unwrap_or(""));
    edit_list(lock_root, list_path, !records.is_empty(), |list| {
        let mut changed = false;
        let mut added: Vec<Map<String, Json>> = Vec::new();
        for record in records {
            let incoming = normalise_entry(record, &now, None, None);
            let existing = list.papers.iter().position(|entry| same_paper(entry, &incoming));
            if let Some(index) = existing {
                if fill_empty_fields(&mut list.papers[index], &incoming, &now) {
                    changed = true;
                }
                continue;
            }
            let mut entry = normalise_entry(record, &now, None, None);
            if !tags_to_add.is_empty() {
                let mut tags = entry_tags(&entry);
                for tag in &tags_to_add {
                    if !tags.iter().any(|existing| existing == tag) {
                        tags.push(tag.clone());
                    }
                }
                entry.insert("tags".into(), Json::Array(tags.into_iter().map(Json::String).collect()));
            }
            if let Some(note) = note.map(str::trim).filter(|text| !text.is_empty()) {
                let empty = entry.get("note").and_then(Json::as_str).map(str::trim).unwrap_or("").is_empty();
                if empty {
                    entry.insert("note".into(), Json::String(note.to_string()));
                }
            }
            list.papers.push(entry.clone());
            added.push(entry);
            changed = true;
        }
        let papers = output_papers(list_path, &list.papers);
        let added_json: Vec<Json> = added.into_iter().map(Json::Object).collect();
        Ok(((papers, added_json, changed), changed))
    })
}

/// Read a list and return its output papers (with missing marks) without
/// changing anything.
pub fn read_papers(path: &Path) -> Result<(Vec<Json>, usize), String> {
    let list = PaperList::load(path, false)?;
    let count = list.papers.len();
    Ok((output_papers(path, &list.papers), count))
}

/// Clone entries for output, add the absolute output-only `resolved_file`,
/// and mark stored PDF files that no longer exist. Neither marker is ever
/// written back to the list file.
pub fn output_papers(list_path: &Path, papers: &[Map<String, Json>]) -> Vec<Json> {
    papers
        .iter()
        .map(|paper| {
            let mut entry = paper.clone();
            entry.remove("missing");
            entry.remove("resolved_file");
            if let Some(file) =
                paper.get("file").and_then(Json::as_str).filter(|text| !text.trim().is_empty())
            {
                let resolved = normalise_absolute(&resolve_file(list_path, file));
                entry.insert("resolved_file".into(), Json::String(resolved.to_string_lossy().into_owned()));
                if !resolved.is_file() {
                    entry.insert("missing".into(), Json::Bool(true));
                }
            }
            Json::Object(entry)
        })
        .collect()
}

/// Resolve a stored `file` field: relative paths are relative to the list
/// file's folder, absolute paths and `~` are used as they are.
pub fn resolve_file(list_path: &Path, file: &str) -> PathBuf {
    let expanded = util::expand_tilde(file);
    if expanded.is_absolute() {
        return expanded;
    }
    let base = list_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let mut resolved = base;
    for component in expanded.components() {
        match component {
            Component::CurDir => {}
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// Store *saved* relative to the list file when it is beside or below it;
/// otherwise store the absolute path. Relative paths use `/` separators.
pub fn stored_file_path(list_path: &Path, saved: &Path) -> String {
    let list_abs = normalise_absolute(list_path);
    let saved_abs = normalise_absolute(saved);
    let list_folder = list_abs.parent().unwrap_or_else(|| Path::new("."));
    if let Ok(relative) = saved_abs.strip_prefix(list_folder) {
        let mut parts = Vec::new();
        for component in relative.components() {
            if let Component::Normal(part) = component {
                parts.push(part.to_string_lossy().into_owned());
            }
        }
        if !parts.is_empty() {
            return parts.join("/");
        }
    }
    saved_abs.to_string_lossy().into_owned()
}

/// Update the matching paper's `file` field under the list lock. Returns
/// whether an entry matched.
pub fn update_file(
    lock_root: &Path,
    list_path: &Path,
    record: &Map<String, Json>,
    saved: &Path,
) -> Result<bool, String> {
    let stored = stored_file_path(list_path, saved);
    edit_list(lock_root, list_path, false, |list| {
        let Some(entry) = list.papers.iter_mut().find(|entry| same_paper(entry, record)) else {
            return Ok((false, false));
        };
        if entry.get("file").and_then(Json::as_str) == Some(stored.as_str()) {
            return Ok((true, false));
        }
        entry.insert("file".into(), Json::String(stored.clone()));
        Ok((true, true))
    })
}

/// Normalize a DOI spelling (case, `doi:` prefix, resolver URL) to its bare
/// lowercase form; `None` when the text is not a DOI.
pub fn normalize_doi(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(doi) = gossamer::openaccess::normalize_doi(trimmed) {
        return Some(doi);
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut rest = trimmed;
    if lower.starts_with("doi:") {
        rest = trimmed.get(4..).map(str::trim).unwrap_or("");
    } else if lower.starts_with("http://") || lower.starts_with("https://") {
        if let Some(scheme) = lower.find("://") {
            if let Some(after) = trimmed.get(scheme + 3..) {
                let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
                if let Some(authority) = after.get(..authority_end) {
                    let host = authority
                        .rsplit('@')
                        .next()
                        .unwrap_or("")
                        .split(':')
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if matches!(host.as_str(), "doi.org" | "www.doi.org" | "dx.doi.org") {
                        if let Some(tail) = after.get(authority_end..) {
                            rest = tail.trim_start_matches('/');
                        }
                    }
                }
            }
        }
    }
    let decoded = gossamer::openaccess::percent_decode(rest);
    let candidate = decoded.trim().trim_end_matches('.').to_ascii_lowercase();
    if candidate.starts_with("10.") && candidate.contains('/') {
        Some(candidate)
    } else {
        None
    }
}

fn text_field(map: &Map<String, Json>, names: &[&str]) -> String {
    for name in names {
        match map.get(*name) {
            Some(Json::String(text)) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
            Some(Json::Number(number)) => return number.to_string(),
            _ => {}
        }
    }
    String::new()
}

/// A record's bare DOI, when it has one.
pub fn record_doi(record: &Map<String, Json>) -> Option<String> {
    for key in ["doi", "DOI"] {
        if let Some(Json::String(text)) = record.get(key) {
            if let Some(doi) = normalize_doi(text) {
                return Some(doi);
            }
        }
    }
    for key in ["url", "address", "id"] {
        if let Some(Json::String(text)) = record.get(key) {
            if let Some(doi) = normalize_doi(text) {
                if text.to_ascii_lowercase().contains("doi.org")
                    || text.trim_start().to_ascii_lowercase().starts_with("10.")
                {
                    return Some(doi);
                }
            }
        }
    }
    None
}

fn arxiv_versionless(text: &str) -> Option<String> {
    let mut candidate = text.trim().to_ascii_lowercase();
    if candidate.is_empty() {
        return None;
    }
    if let Some(rest) = candidate.strip_prefix("arxiv:") {
        candidate = rest.trim().to_string();
    }
    if let Some(index) = candidate.find("arxiv.org/abs/") {
        candidate = candidate.get(index + "arxiv.org/abs/".len()..).unwrap_or("").to_string();
    } else if let Some(index) = candidate.find("arxiv.org/pdf/") {
        candidate = candidate.get(index + "arxiv.org/pdf/".len()..).unwrap_or("").to_string();
    }
    if let Some((before, _)) = candidate.split_once(['?', '#']) {
        candidate = before.to_string();
    }
    candidate = candidate.trim_matches('/').to_string();
    candidate = candidate.trim_end_matches(".pdf").to_string();
    if candidate.is_empty() || candidate.chars().any(char::is_whitespace) {
        return None;
    }
    // Drop an arXiv version suffix such as `v2`.
    if let Some(index) = candidate.rfind('v') {
        if let Some(tail) = candidate.get(index + 1..) {
            if !tail.is_empty() && tail.chars().all(|ch| ch.is_ascii_digit()) {
                candidate.truncate(index);
            }
        }
    }
    candidate = candidate.trim_end_matches('/').to_string();
    let bytes = candidate.as_bytes();
    let looks_new = bytes.len() >= 9
        && bytes.get(4) == Some(&b'.')
        && bytes[..4].iter().all(|byte| byte.is_ascii_digit())
        && bytes[5..].iter().all(|byte| byte.is_ascii_digit())
        && (4..=5).contains(&(bytes.len() - 5));
    let looks_old = if let Some((left, right)) = candidate.split_once('/') {
        !left.is_empty()
            && left
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '.'))
            && !right.is_empty()
            && right.chars().all(|ch| ch.is_ascii_digit())
    } else {
        false
    };
    (looks_new || looks_old).then_some(candidate)
}

/// A record's arXiv identifier without its version suffix, when it has one.
pub fn record_arxiv(record: &Map<String, Json>) -> Option<String> {
    let source = record.get("source").and_then(Json::as_str).unwrap_or("");
    for key in ["arxiv_id", "arxiv", "arxivId"] {
        if let Some(Json::String(text)) = record.get(key) {
            if let Some(id) = arxiv_versionless(text) {
                return Some(id);
            }
        }
    }
    let is_arxiv_source = source == "arxiv" || source == "huggingface-papers";
    for key in ["url", "address", "id"] {
        if let Some(Json::String(text)) = record.get(key) {
            let lower = text.to_ascii_lowercase();
            if is_arxiv_source || lower.contains("arxiv.org") || lower.starts_with("arxiv:") {
                if let Some(id) = arxiv_versionless(text) {
                    return Some(id);
                }
            }
        }
    }
    for key in ["tags"] {
        if let Some(Json::Array(items)) = record.get(key) {
            for item in items {
                if let Some(text) = item.as_str() {
                    if text.to_ascii_lowercase().starts_with("arxiv:") {
                        if let Some(id) = arxiv_versionless(text) {
                            return Some(id);
                        }
                    }
                }
            }
        }
    }
    if let Some(fields) = record.get("fields").and_then(Json::as_object) {
        if let Some(hf) = fields.get("huggingface").and_then(Json::as_object) {
            if let Some(Json::Array(items)) = hf.get("arxiv_ids") {
                for item in items {
                    if let Some(text) = item.as_str() {
                        if let Some(id) = arxiv_versionless(text) {
                            return Some(id);
                        }
                    }
                }
            }
        }
    }
    None
}

fn year_from_value(value: &Json) -> String {
    match value {
        Json::String(text) => {
            let trimmed = text.trim();
            let prefix: String = trimmed.chars().take(4).collect();
            if prefix.len() == 4 && prefix.chars().all(|ch| ch.is_ascii_digit()) {
                return prefix;
            }
            let digits: String = trimmed.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            if digits.len() == 4 {
                return digits;
            }
            String::new()
        }
        Json::Number(number) => {
            let integer = number.as_i64().unwrap_or(0);
            if (1000..=9999).contains(&integer) {
                integer.to_string()
            } else {
                String::new()
            }
        }
        Json::Array(items) => {
            items.iter().map(year_from_value).find(|year| !year.is_empty()).unwrap_or_default()
        }
        Json::Object(map) => map
            .get("date-parts")
            .map(year_from_value)
            .or_else(|| map.get("year").map(year_from_value))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// A record's four-digit year, from `year` or a publication date.
pub fn record_year(record: &Map<String, Json>) -> String {
    for key in ["year", "published", "publication_date", "publishedAt", "date"] {
        if let Some(value) = record.get(key) {
            let year = year_from_value(value);
            if !year.is_empty() {
                return year;
            }
        }
    }
    String::new()
}

/// A record's title as plain text.
pub fn record_title(record: &Map<String, Json>) -> String {
    match record.get("title") {
        Some(Json::String(text)) => text.trim().to_string(),
        Some(Json::Array(items)) => {
            items.iter().find_map(Json::as_str).map(str::trim).unwrap_or("").to_string()
        }
        _ => String::new(),
    }
}

fn author_name(value: &Json) -> String {
    match value {
        Json::String(text) => text.trim().to_string(),
        Json::Object(map) => {
            let family = map.get("family").and_then(Json::as_str).unwrap_or("").trim();
            let given = map.get("given").and_then(Json::as_str).unwrap_or("").trim();
            if !family.is_empty() && !given.is_empty() {
                format!("{family}, {given}")
            } else if !family.is_empty() {
                family.to_string()
            } else {
                map.get("name")
                    .or_else(|| map.get("display_name"))
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string()
            }
        }
        _ => String::new(),
    }
}

fn normalize_authors(value: Option<&Json>) -> Json {
    match value {
        Some(Json::String(text)) => Json::String(text.trim().to_string()),
        Some(Json::Array(items)) => Json::Array(
            items.iter().map(author_name).filter(|name| !name.is_empty()).map(Json::String).collect(),
        ),
        Some(Json::Object(_)) => Json::Array(
            vec![Json::String(author_name(value.unwrap()))]
                .into_iter()
                .filter(|item| item.as_str().is_some_and(|text| !text.is_empty()))
                .collect(),
        ),
        _ => Json::String(String::new()),
    }
}

/// Flatten any supported authors shape to a list of names.
pub fn author_names(value: Option<&Json>) -> Vec<String> {
    match value {
        Some(Json::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                // Source records join authors with ", ". A single "Family, Given"
                // is also one author; for first-author and display purposes the
                // entry string itself is still the first author.
                vec![trimmed.to_string()]
            }
        }
        Some(Json::Array(items)) => items.iter().map(author_name).filter(|name| !name.is_empty()).collect(),
        Some(object @ Json::Object(_)) => {
            let name = author_name(object);
            if name.is_empty() {
                Vec::new()
            } else {
                vec![name]
            }
        }
        _ => Vec::new(),
    }
}

fn is_initial_word(word: &str) -> bool {
    let mut letters = 0usize;
    for ch in word.chars() {
        if ch == '.' {
            continue;
        }
        if !ch.is_uppercase() {
            return false;
        }
        letters += 1;
        if letters > 3 {
            return false;
        }
    }
    letters > 0
}

/// The first author's family name, for file names and duplicate matching.
pub fn first_author_family(value: Option<&Json>) -> String {
    let names = author_names(value);
    let Some(first) = names.first() else {
        return String::new();
    };
    let before_comma = first.split([',', ';']).next().unwrap_or(first).trim();
    let words: Vec<&str> = before_comma.split_whitespace().collect();
    if words.is_empty() {
        return String::new();
    }
    if words.len() > 1 && is_initial_word(words[words.len() - 1]) {
        return words[..words.len() - 1].join(" ");
    }
    words[words.len() - 1].to_string()
}

fn extract_tags(value: Option<&Json>) -> Vec<String> {
    let mut tags = Vec::new();
    let mut push = |tag: &str| {
        let trimmed = tag.trim();
        if !trimmed.is_empty() && !tags.iter().any(|existing: &String| existing == trimmed) {
            tags.push(trimmed.to_string());
        }
    };
    match value {
        Some(Json::Array(items)) => {
            for item in items {
                if let Some(text) = item.as_str() {
                    push(text);
                }
            }
        }
        Some(Json::String(text)) => {
            for part in text.split([',', ';', '\n']) {
                push(part);
            }
        }
        _ => {}
    }
    tags
}

fn split_tags(text: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for part in text.split([',', ';', '\n']) {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !tags.iter().any(|existing| existing == trimmed) {
            tags.push(trimmed.to_string());
        }
    }
    tags
}

fn entry_tags(entry: &Map<String, Json>) -> Vec<String> {
    extract_tags(entry.get("tags"))
}

fn normalise_entry(
    record: &Map<String, Json>,
    now: &str,
    extra_tags: Option<&str>,
    extra_note: Option<&str>,
) -> Map<String, Json> {
    let title = record_title(record);
    let authors = normalize_authors(record.get("authors").or_else(|| record.get("author")));
    let year = record_year(record);
    let doi = record_doi(record).unwrap_or_default();
    let pdf_url = record_pdf_candidates(record).into_iter().next().unwrap_or_default();
    let mut address = text_field(record, &["address", "url", "URL"]);
    if address.is_empty() {
        address = pdf_url.clone();
    }
    let source = {
        let value = text_field(record, &["source"]);
        if value.is_empty() {
            "manual".to_string()
        } else {
            value
        }
    };
    let date_added = text_field(record, &["date_added"]).chars().take(64).collect::<String>();
    let date_added = if date_added.is_empty() { now.to_string() } else { date_added };
    let mut tags = extract_tags(record.get("tags"));
    for tag in split_tags(extra_tags.unwrap_or("")) {
        if !tags.iter().any(|existing| existing == &tag) {
            tags.push(tag);
        }
    }
    let note = text_field(record, &["note", "notes"]);
    let note = if note.is_empty() { extra_note.unwrap_or("").trim().to_string() } else { note };
    let file = text_field(record, &["file"]);
    let mut entry = Map::new();
    entry.insert("title".into(), Json::String(title));
    entry.insert("authors".into(), authors);
    entry.insert("year".into(), Json::String(year));
    entry.insert("doi".into(), Json::String(doi));
    entry.insert("address".into(), Json::String(address));
    entry.insert("source".into(), Json::String(source));
    entry.insert("date_added".into(), Json::String(date_added));
    entry.insert("tags".into(), Json::Array(tags.into_iter().map(Json::String).collect()));
    entry.insert("note".into(), Json::String(note));
    entry.insert("file".into(), Json::String(file));
    if let Some(arxiv) = record_arxiv(record) {
        entry.insert("arxiv_id".into(), Json::String(arxiv));
    }
    if !pdf_url.is_empty() {
        entry.insert("pdf_url".into(), Json::String(pdf_url));
    }
    if let Ok(citation) = gossamer::cite::citation_record_from_json(&Json::Object(record.clone()).to_string())
    {
        for (field, value) in
            [("venue", citation.venue), ("kind", citation.kind), ("publisher", citation.publisher)]
        {
            if let Some(text) = value.map(|text| text.trim().to_string()).filter(|text| !text.is_empty()) {
                entry.insert(field.into(), Json::String(text));
            }
        }
    }
    entry
}

fn is_empty_value(value: Option<&Json>) -> bool {
    match value {
        None | Some(Json::Null) => true,
        Some(Json::String(text)) => text.trim().is_empty(),
        Some(Json::Array(items)) => items.is_empty(),
        Some(Json::Object(map)) => map.is_empty(),
        _ => false,
    }
}

fn fill_empty_fields(existing: &mut Map<String, Json>, incoming: &Map<String, Json>, now: &str) -> bool {
    let mut changed = false;
    for key in CANONICAL_FIELDS.iter().chain(OPTIONAL_FIELDS.iter()) {
        let incoming_value = incoming.get(*key);
        if is_empty_value(incoming_value) {
            continue;
        }
        if is_empty_value(existing.get(*key)) {
            existing.insert((*key).to_string(), incoming_value.cloned().unwrap_or(Json::Null));
            changed = true;
        }
    }
    if is_empty_value(existing.get("date_added")) {
        existing.insert("date_added".into(), Json::String(now.to_string()));
        changed = true;
    }
    changed
}

fn normalize_key(text: &str) -> String {
    text.chars().filter(|ch| ch.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn title_key(record: &Map<String, Json>) -> String {
    normalize_key(&record_title(record))
}

fn year_key(record: &Map<String, Json>) -> String {
    record_year(record)
}

fn author_key(record: &Map<String, Json>) -> String {
    normalize_key(&first_author_family(record.get("authors").or_else(|| record.get("author"))))
}

/// Whether two records describe the same paper: same DOI in any spelling,
/// same arXiv number in any version, otherwise same normalised title, year
/// and first author.
pub fn same_paper(a: &Map<String, Json>, b: &Map<String, Json>) -> bool {
    let doi_a = record_doi(a);
    let doi_b = record_doi(b);
    if doi_a.is_some() && doi_a == doi_b {
        return true;
    }
    let arxiv_a = record_arxiv(a);
    let arxiv_b = record_arxiv(b);
    if arxiv_a.is_some() && arxiv_a == arxiv_b {
        return true;
    }
    if doi_a.is_some() && doi_b.is_some() {
        return false;
    }
    if arxiv_a.is_some() && arxiv_b.is_some() {
        return false;
    }
    let title = title_key(a);
    if title.is_empty() {
        return false;
    }
    title == title_key(b) && year_key(a) == year_key(b) && author_key(a) == author_key(b)
}

/// A stable short hash identifying a paper, used only when two different
/// papers would share a base file name.
pub fn identity_tag(record: &Map<String, Json>) -> String {
    let material = if let Some(doi) = record_doi(record) {
        format!("doi:{doi}")
    } else if let Some(arxiv) = record_arxiv(record) {
        format!("arxiv:{arxiv}")
    } else {
        let title = title_key(record);
        if !title.is_empty() {
            format!("{}|{}|{}", title, year_key(record), author_key(record))
        } else {
            record_title(record)
        }
    };
    format!("{:08x}", util::fnv1a64(&material) as u32)
}

fn sanitize_component(text: &str) -> String {
    let mut cleaned = String::new();
    let mut last_space = false;
    for ch in text.chars() {
        let forbidden = ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
        if forbidden || ch.is_whitespace() {
            if !last_space && !cleaned.is_empty() {
                cleaned.push(' ');
                last_space = true;
            }
            continue;
        }
        cleaned.push(ch);
        last_space = false;
    }
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    cleaned
}

fn truncate_chars(text: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut chars = String::new();
    for (index, ch) in text.chars().enumerate() {
        if index >= max_chars || chars.len() + ch.len_utf8() > max_bytes {
            break;
        }
        chars.push(ch);
    }
    chars.trim_end_matches([' ', '.', '-']).trim().to_string()
}

fn is_reserved_stem(stem: &str) -> bool {
    let uppercase = stem.split('.').next().unwrap_or(stem).trim().to_ascii_uppercase();
    if matches!(uppercase.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = uppercase.strip_prefix(prefix) {
            if rest.len() == 1 && matches!(rest.as_bytes()[0], b'1'..=b'9') {
                return true;
            }
        }
    }
    false
}

/// Build a stable, valid PDF file name from a paper record:
/// `year - first author - title.pdf`, shortened to fit beside the target
/// folder and sanitised for Windows, Linux and macOS.
pub fn record_pdf_filename(folder: &Path, record: &Map<String, Json>) -> String {
    let year = sanitize_component(&record_year(record));
    let year = if year.is_empty() { "n.d.".to_string() } else { year };
    let author =
        sanitize_component(&first_author_family(record.get("authors").or_else(|| record.get("author"))));
    let author = if author.is_empty() { "Unknown".to_string() } else { author };
    let title = sanitize_component(&record_title(record));
    let title = if title.is_empty() { "Untitled".to_string() } else { title };
    build_filename(folder, &year, &author, &title, None)
}

/// Like [`record_pdf_filename`], with an explicit deterministic suffix for
/// two different papers whose base names collide.
pub fn record_pdf_filename_with_suffix(
    folder: &Path,
    record: &Map<String, Json>,
    suffix: Option<&str>,
) -> String {
    let year = sanitize_component(&record_year(record));
    let year = if year.is_empty() { "n.d.".to_string() } else { year };
    let author =
        sanitize_component(&first_author_family(record.get("authors").or_else(|| record.get("author"))));
    let author = if author.is_empty() { "Unknown".to_string() } else { author };
    let title = sanitize_component(&record_title(record));
    let title = if title.is_empty() { "Untitled".to_string() } else { title };
    build_filename(folder, &year, &author, &title, suffix)
}

fn pop_last_char(text: &mut String) {
    if let Some((index, _)) = text.char_indices().next_back() {
        text.truncate(index);
    }
}

fn path_chars(path: &Path) -> usize {
    path.to_string_lossy().chars().count()
}

fn build_filename(folder: &Path, year: &str, author: &str, title: &str, suffix: Option<&str>) -> String {
    let absolute_folder = if folder.is_absolute() {
        folder.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(folder)
    };
    let folder_len = path_chars(&absolute_folder);
    let max_chars = if cfg!(windows) { 240usize.saturating_sub(folder_len + 1).clamp(20, 180) } else { 180 };
    let max_bytes = 240usize;
    let extension = ".pdf";
    let suffix_text = suffix.map(|value| format!(" - {value}")).unwrap_or_default();
    let mut year = truncate_chars(year, 12, 24);
    if year.is_empty() {
        year = "n.d.".to_string();
    }
    let mut author = truncate_chars(author, 24, 64);
    if author.is_empty() {
        author = "Unknown".to_string();
    }
    let fixed_chars = year.chars().count() + 3 + author.chars().count() + 3;
    let fixed_bytes = year.len() + 3 + author.len() + 3;
    let tail_chars = suffix_text.chars().count() + extension.len();
    let tail_bytes = suffix_text.len() + extension.len();
    let title_chars = max_chars.saturating_sub(fixed_chars + tail_chars).max(1);
    let title_bytes = max_bytes.saturating_sub(fixed_bytes + tail_bytes).max(4);
    let mut title = truncate_chars(title, title_chars, title_bytes);
    if title.is_empty() {
        title = truncate_chars("Untitled", title_chars, title_bytes);
    }
    while title.is_empty() {
        title.push('_');
    }
    // If even the shortened parts do not fit, shorten the title, then the
    // author, then the year, until the whole path component is valid.
    loop {
        let chars =
            year.chars().count() + 3 + author.chars().count() + 3 + title.chars().count() + tail_chars;
        let bytes = year.len() + 3 + author.len() + 3 + title.len() + tail_bytes;
        if chars <= max_chars && bytes <= max_bytes {
            break;
        }
        if title.chars().count() > 1 {
            pop_last_char(&mut title);
        } else if author.chars().count() > 1 {
            pop_last_char(&mut author);
        } else if year.chars().count() > 1 {
            pop_last_char(&mut year);
        } else {
            break;
        }
    }
    let title = title.trim_end_matches([' ', '.', '-']).trim().to_string();
    let author = author.trim_end_matches([' ', '.', '-']).trim().to_string();
    let year = year.trim_end_matches([' ', '.', '-']).trim().to_string();
    let author = if author.is_empty() { "Unknown".to_string() } else { author };
    let year = if year.is_empty() { "n.d.".to_string() } else { year };
    let title = if title.is_empty() { "Untitled".to_string() } else { title };
    let mut stem = format!("{year} - {author} - {title}{suffix_text}");
    while stem.ends_with([' ', '.']) {
        stem.pop();
    }
    if is_reserved_stem(&stem) {
        stem.insert(0, '_');
    }
    format!("{stem}{extension}")
}

/// Extract PDF addresses already present in a record, in trial order.
pub fn record_pdf_candidates(record: &Map<String, Json>) -> Vec<String> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |value: Option<&Json>| {
        let Some(text) = value.and_then(Json::as_str) else {
            return;
        };
        let url = text.trim();
        if !url.is_empty() && seen.insert(url.to_string()) {
            urls.push(url.to_string());
        }
    };
    for key in [
        "pdf_url",
        "pdf",
        "pdfUrl",
        "full_text_url",
        "fulltext_url",
        "oa_pdf_url",
        "open_access_pdf_url",
        "url_for_pdf",
    ] {
        push(record.get(key));
    }
    for key in ["open_access_pdf", "openAccessPdf"] {
        if let Some(value) = record.get(key) {
            match value {
                Json::String(text) => push(Some(&Json::String(text.clone()))),
                Json::Object(map) => {
                    push(map.get("url"));
                    push(map.get("pdf_url"));
                }
                _ => {}
            }
        }
    }
    if let Some(fields) = record.get("fields").and_then(Json::as_object) {
        for value in fields.values() {
            if let Some(object) = value.as_object() {
                if let Some(pdf) = object.get("open_access_pdf") {
                    match pdf {
                        Json::String(text) => push(Some(&Json::String(text.clone()))),
                        Json::Object(map) => {
                            push(map.get("url"));
                            push(map.get("pdf_url"));
                        }
                        _ => {}
                    }
                }
                push(object.get("pdf_url"));
            }
        }
    }
    for key in ["best_oa_location", "primary_location"] {
        if let Some(location) = record.get(key).and_then(Json::as_object) {
            push(location.get("pdf_url"));
        }
    }
    if let Some(locations) = record.get("locations").and_then(Json::as_array) {
        for location in locations {
            if let Some(object) = location.as_object() {
                push(object.get("pdf_url"));
            }
        }
    }
    // An explicit `address` that clearly names a PDF is a PDF address; a
    // landing page or DOI URL is not.
    for key in ["address", "url"] {
        if let Some(text) = record.get(key).and_then(Json::as_str) {
            let lower = text.trim().to_ascii_lowercase();
            let path = lower.split(['?', '#']).next().unwrap_or(&lower);
            if path.ends_with(".pdf") {
                push(record.get(key));
            }
        }
    }
    urls
}

/// Current UTC time as an RFC 3339 date and time.
pub fn utc_now() -> String {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let remainder = seconds.rem_euclid(86_400);
    let hour = remainder / 3600;
    let minute = (remainder % 3600) / 60;
    let second = remainder % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Construct a canonical entry from a raw record (used by tests and helpers).
pub fn canonical_entry(record: &Map<String, Json>) -> Map<String, Json> {
    normalise_entry(record, &utc_now(), None, None)
}

/// True when *path* ends with `.json` (case-insensitive).
pub fn is_json_path(path: &Path) -> bool {
    path.extension().and_then(|value| value.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}
