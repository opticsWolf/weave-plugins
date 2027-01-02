// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The plugin's own folder, its settings, and the one shared state all callers
//! use.
//!
//! Everything a call needs to find on disk lives under the plugin's data folder:
//!
//! | file / folder | purpose |
//! |---|---|
//! | `settings.json` | the plugin's own settings (private addresses, limits) |
//! | `keys.json` | Gossamer's key file for this plugin |
//! | `gossamer.json` | Gossamer's config file for this plugin |
//! | `cache/` | the shared HTTP cache for every caller |
//! | `downloads/` | the staging folder for downloads made through RPC |
//! | `extracts/` | fresh staging folders for stored inspect and extract answers |
//!
//! Callers (RPC arguments, node settings, graphs) never choose any of these
//! paths. `GOSSAMER_PLUGIN_DATA` overrides the folder for standalone runs and
//! tests; Weave installs the set under `<plugins>/opticswolf/gossamer`, so its
//! data folder is that set's `data/` folder.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use gossamer::config::{
    legacy_names, load_config_file, load_keystore, py_str_value, short_names, ConfigStore, Paths, ProcessEnv,
};
use gossamer::sources::{
    search_controlled, ResearchSource, SourceContext, SourceError, SourceErrorKind, SourceRequest,
};
use gossamer::tools::{CancelToken, Limits, ToolError, ToolErrorKind, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

/// The environment variable that overrides the plugin's own data folder.
pub const DATA_ENV: &str = "GOSSAMER_PLUGIN_DATA";

/// The set's full Weave id.
pub const SET_ID: &str = "opticswolf/gossamer";

/// How long a cancelled worker may keep running in the background before its
/// own library deadline ends it. The caller is answered immediately.
const CANCEL_POLL: Duration = Duration::from_millis(15);

/// Staged download files older than this are deleted when the service starts.
const STALE_DOWNLOAD_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// The plugin's own settings from `settings.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Whether URLs that resolve to private, loopback or link-local addresses
    /// may be fetched. Off by default.
    pub allow_private_addresses: bool,
    /// Wall-clock limit for one call, in seconds.
    pub timeout_seconds: f64,
    /// Largest tool answer (or research records list) in characters.
    pub max_output_chars: usize,
    /// Largest download accepted by this plugin, in bytes.
    pub max_download_bytes: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            allow_private_addresses: false,
            timeout_seconds: 60.0,
            max_output_chars: 1_000_000,
            max_download_bytes: 32 * 1024 * 1024,
        }
    }
}

impl Settings {
    /// Load `settings.json` from *dir*, or the defaults when it does not exist.
    pub fn load(dir: &Path) -> Result<Settings, String> {
        let path = dir.join("settings.json");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
            Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
        };
        if text.trim().is_empty() {
            return Ok(Settings::default());
        }
        let settings: Settings = serde_json::from_str(&text)
            .map_err(|err| format!("{} is not valid plugin settings: {err}", path.display()))?;
        settings.validate()?;
        Ok(settings)
    }

    fn validate(&self) -> Result<(), String> {
        if !self.timeout_seconds.is_finite() || self.timeout_seconds <= 0.0 {
            return Err("settings: timeout_seconds must be a positive number".to_string());
        }
        if self.max_output_chars == 0 {
            return Err("settings: max_output_chars must be at least 1".to_string());
        }
        if self.max_download_bytes <= 0 {
            return Err("settings: max_download_bytes must be a positive number".to_string());
        }
        Ok(())
    }
}

/// Worst-case JSON expansion of one text character (a control character
/// written as `\u0000`), used to choose text budgets that keep answers inside
/// `max_output_chars`.
const JSON_ESCAPE_WIDTH: usize = 6;
/// Largest part of `max_output_chars` held back for the JSON envelope, added
/// fields and links.
const ANSWER_RESERVE_CAP: usize = 16 * 1024;

fn answer_reserve(max_output_chars: usize) -> usize {
    max_output_chars.min(ANSWER_RESERVE_CAP) / 4
}

/// Largest plain text a tool may return while its JSON answer, including
/// escaping, stays within `max_output_chars`.
pub fn text_answer_limit(max_output_chars: usize) -> usize {
    let available = max_output_chars.saturating_sub(answer_reserve(max_output_chars));
    (available / JSON_ESCAPE_WIDTH).max(1)
}

/// `InspectOptions::max_chars` for plain pages when tokens, not the library's
/// default 8000-character page budget, should decide the cut. The library
/// reserves 25% of the character budget for links, so scale it so Markdown gets
/// the plain text answer limit.
pub fn inspect_markdown_limit(max_output_chars: usize) -> usize {
    let limit = text_answer_limit(max_output_chars);
    limit.saturating_mul(4).saturating_add(3) / 3
}

/// `ExtractOptions::max_chars` for structured answers, whose limit is applied
/// to the JSON payload itself (the library accounts for escaping as it shrinks).
pub fn structured_answer_limit(max_output_chars: usize) -> usize {
    max_output_chars.saturating_sub(answer_reserve(max_output_chars)).max(1)
}

/// Every path owned by the plugin.
#[derive(Debug, Clone)]
pub struct PluginPaths {
    /// The plugin's data folder.
    pub root: PathBuf,
    /// Shared HTTP cache for every caller.
    pub cache: PathBuf,
    /// Staging folder for downloads requested over RPC.
    pub downloads: PathBuf,
    /// Folder for stored extraction results.
    pub extracts: PathBuf,
    /// Gossamer's key file for this plugin.
    pub key_file: PathBuf,
    /// Gossamer's config file for this plugin.
    pub config_file: PathBuf,
    /// The plugin's own settings file.
    pub settings_file: PathBuf,
}

impl PluginPaths {
    /// Paths under *root*, creating the root folder.
    pub fn from_root(root: PathBuf) -> Result<PluginPaths, String> {
        std::fs::create_dir_all(&root)
            .map_err(|err| format!("cannot create plugin data folder {}: {err}", root.display()))?;
        Ok(PluginPaths {
            cache: root.join("cache"),
            downloads: root.join("downloads"),
            extracts: root.join("extracts"),
            key_file: root.join("keys.json"),
            config_file: root.join("gossamer.json"),
            settings_file: root.join("settings.json"),
            root,
        })
    }

    /// The plugin's own key file, only when it exists. When it does not, key
    /// resolution falls back to Gossamer's normal discovery (environment,
    /// config keystore, `~/.gossamer/keys.json`).
    fn existing_key_file(&self) -> Option<String> {
        self.key_file.is_file().then(|| self.key_file.to_string_lossy().into_owned())
    }

    /// The plugin's own config file, only when it exists.
    fn existing_config_file(&self) -> Option<String> {
        self.config_file.is_file().then(|| self.config_file.to_string_lossy().into_owned())
    }
}

/// The plugin's data folder: `GOSSAMER_PLUGIN_DATA`, else the installed set's
/// `data/` folder.
pub fn data_dir() -> Result<PathBuf, String> {
    if let Ok(raw) = std::env::var(DATA_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    let install = plugin_common::user_plugin_dir(SET_ID)
        .ok_or_else(|| format!("cannot find the user plugin folder for {SET_ID}"))?;
    Ok(install.join("data"))
}

/// The process-wide shared state.
pub struct PluginState {
    /// The plugin's folders.
    pub paths: PluginPaths,
    /// The plugin's own settings.
    pub settings: Settings,
    /// One source context for all callers: shared key resolution, pacing and
    /// rate-limit state.
    pub sources: SourceContext,
    /// Test seam: when set, `gossamer.search` asks this local endpoint instead
    /// of the public web. Production state never sets it.
    #[doc(hidden)]
    pub search_endpoint_for_tests: Option<String>,
}

impl std::fmt::Debug for PluginState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginState").field("paths", &self.paths).field("settings", &self.settings).finish()
    }
}

impl PluginState {
    /// State rooted at *root*.
    pub fn at(root: PathBuf) -> Result<PluginState, String> {
        let paths = PluginPaths::from_root(root)?;
        cleanup_stale_downloads(&paths.downloads);
        cleanup_stale_downloads(&paths.extracts);
        let settings = Settings::load(&paths.root)?;
        let mut sources = SourceContext::new().with_private_addresses(settings.allow_private_addresses);
        if let Some(key_file) = paths.existing_key_file() {
            sources = sources.with_key_file(key_file);
        }
        if let Some(config_file) = paths.existing_config_file() {
            sources = sources.with_config_file(config_file);
        }
        Ok(PluginState { paths, settings, sources, search_endpoint_for_tests: None })
    }

    /// State at the configured plugin data folder.
    pub fn from_env() -> Result<PluginState, String> {
        PluginState::at(data_dir()?)
    }

    /// The `ToolSettings` every library tool call receives. The cache is always
    /// the plugin's own; the plugin's config and key file are used when they
    /// exist, otherwise Gossamer's normal config/key discovery applies. Private
    /// addresses follow the plugin's settings only.
    pub fn tool_settings(&self) -> gossamer::tools::ToolSettings {
        gossamer::tools::ToolSettings {
            cache_dir: Some(self.paths.cache.to_string_lossy().into_owned()),
            config: self.paths.existing_config_file(),
            keystore: self.paths.existing_key_file(),
            log_level: None,
            fetch_mode: Some("static".to_string()),
            allow_private: Some(self.settings.allow_private_addresses),
        }
    }

    /// Whether the setting *name* resolves to a non-empty value from the
    /// environment, the plugin's key file or its config file's `keys` section.
    ///
    /// The value is never returned or logged.
    pub fn setting_present(&self, name: &str) -> bool {
        let env = ProcessEnv;
        if present_env(&env, name) {
            return true;
        }
        for old in legacy_names(name, None) {
            if present_env(&env, &old) {
                return true;
            }
        }
        let paths = Paths::from_process().unwrap_or_else(|_| Paths::new(".", "."));
        let mut store = ConfigStore::new();
        let names = short_names(name, None);
        if let Ok(keystore) =
            load_keystore(&mut store, &env, &paths, self.paths.existing_key_file().as_deref())
        {
            for key in &names {
                if let Some(Json::String(value)) = keystore.values.get(key) {
                    if !value.is_empty() {
                        return true;
                    }
                }
            }
        }
        if let Ok(config) =
            load_config_file(&mut store, &env, &paths, self.paths.existing_config_file().as_deref())
        {
            if let Some(Json::Object(keys)) = config.get("keys") {
                for key in &names {
                    match keys.get(key) {
                        Some(Json::String(value)) if !value.is_empty() => return true,
                        Some(Json::Null) | None => {}
                        Some(value) if !py_str_value(value).is_empty() => return true,
                        _ => {}
                    }
                }
            }
        }
        false
    }

    /// Required key names a source is missing, in catalogue order.
    pub fn missing_keys(&self, source: &ResearchSource) -> Vec<&'static str> {
        if !source.requires_key {
            return Vec::new();
        }
        source.key_names.iter().copied().filter(|name| !self.setting_present(name)).collect()
    }

    /// Whether all required keys for *source* are present. Keyless sources
    /// always report true.
    pub fn has_key(&self, source: &ResearchSource) -> bool {
        self.missing_keys(source).is_empty()
    }
}

fn present_env(env: &ProcessEnv, name: &str) -> bool {
    use gossamer::config::Env;
    env.get(name).is_some_and(|value| !value.is_empty())
}

static SHARED: OnceLock<Result<Arc<PluginState>, String>> = OnceLock::new();

thread_local! {
    /// A state installed on this thread only, for node tests that need a
    /// local source base URL. Production code never sets it.
    static THREAD_STATE: RefCell<Option<Arc<PluginState>>> = const { RefCell::new(None) };
}

/// Install (or clear) a thread-local state used by [`shared`] on this thread.
/// Node tests use it to point a catalogue source at a local test server; it
/// never changes settings, keys or the plugin data folder for any caller.
#[doc(hidden)]
pub fn set_thread_state_for_tests(state: Option<Arc<PluginState>>) {
    THREAD_STATE.with(|slot| *slot.borrow_mut() = state);
}

/// The thread-local test state, when one is installed.
#[doc(hidden)]
pub fn thread_state_for_tests() -> Option<Arc<PluginState>> {
    THREAD_STATE.with(|slot| slot.borrow().clone())
}

/// Initialise and return the process-wide state (idempotent).
pub fn init_global() -> Result<Arc<PluginState>, String> {
    SHARED.get_or_init(|| PluginState::from_env().map(Arc::new)).clone()
}

/// The process-wide state, initialising it on first use.
pub fn shared() -> Result<Arc<PluginState>, String> {
    if let Some(state) = THREAD_STATE.with(|slot| slot.borrow().clone()) {
        return Ok(state);
    }
    init_global()
}

/// Why a call did not return data.
#[derive(Debug, Clone)]
pub struct CallFailure {
    /// Short category: `Cancelled`, `Timeout`, `LimitExceeded`,
    /// `InvalidRequest`, `MissingKey`, `Blocked`, `SourceAuth`, ... or
    /// `ToolFailed`.
    pub kind: &'static str,
    /// Plain description; never contains a key value.
    pub message: String,
    /// Extra structured details for the answer.
    pub data: Option<Json>,
}

impl CallFailure {
    /// A failure of one kind with a message.
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        CallFailure { kind, message: message.into(), data: None }
    }

    /// Attach structured details.
    pub fn with_data(mut self, data: Json) -> Self {
        self.data = Some(data);
        self
    }

    /// The cancelled failure.
    pub fn cancelled() -> Self {
        CallFailure::new("Cancelled", "the call was cancelled")
    }

    /// An invalid request argument.
    pub fn invalid(message: impl Into<String>) -> Self {
        CallFailure::new("InvalidRequest", message)
    }

    /// A time or size limit was hit.
    pub fn limit(message: impl Into<String>) -> Self {
        CallFailure::new("LimitExceeded", message)
    }
}

/// Map a library `ToolError` to a call failure.
pub fn tool_failure(error: ToolError, cancelled: bool) -> CallFailure {
    if cancelled || error.kind() == ToolErrorKind::Cancelled {
        return CallFailure::cancelled();
    }
    let kind = match error.kind() {
        ToolErrorKind::Cancelled => "Cancelled",
        ToolErrorKind::InvalidOptions => "InvalidRequest",
        ToolErrorKind::LimitExceeded => "LimitExceeded",
        ToolErrorKind::Failed => "ToolFailed",
    };
    let mut failure = CallFailure::new(kind, error.message().to_string());
    if kind == "InvalidRequest" {
        failure.message =
            failure.message.strip_prefix("ValueError: ").unwrap_or(&failure.message).to_string();
    }
    failure
}

/// Map a source error to a call failure; includes the provider id in the
/// message and keeps retry hints as data.
pub fn source_failure(source_id: &str, error: SourceError) -> CallFailure {
    let kind = match error.kind() {
        SourceErrorKind::Cancelled => "Cancelled",
        SourceErrorKind::Timeout => "Timeout",
        SourceErrorKind::MissingKey => "MissingKey",
        SourceErrorKind::Auth => "SourceAuth",
        SourceErrorKind::RateLimit => "SourceRateLimit",
        SourceErrorKind::BadRequest => "InvalidRequest",
        SourceErrorKind::NotFound => "SourceNotFound",
        SourceErrorKind::Server => "SourceServer",
        SourceErrorKind::Transport => "SourceTransport",
        SourceErrorKind::Blocked => "Blocked",
        SourceErrorKind::Parse => "SourceParse",
    };
    let message = format!("{source_id}: {}", error.message());
    let mut failure = CallFailure::new(kind, message);
    let mut data = Map::new();
    data.insert("provider".into(), Json::String(source_id.to_string()));
    data.insert("source_kind".into(), Json::String(format!("{:?}", error.kind())));
    data.insert("retryable".into(), Json::Bool(error.retryable()));
    if let Some(retry_after) = error.retry_after() {
        data.insert("retry_after".into(), serde_json::json!(retry_after));
    }
    failure.data = Some(Json::Object(data));
    failure
}

/// Run blocking *work* on a fresh thread with a cancellation token, a wall
/// clock deadline and the output size limit.
///
/// The library blocks its caller and must not run on an async worker; this
/// helper and the service's own threads are plain OS threads. When the caller
/// cancels, the token is set and the caller is answered immediately; the
/// worker stops at its next check or deadline.
pub fn run_limited<T, F>(state: &PluginState, cancelled: &dyn Fn() -> bool, work: F) -> Result<T, CallFailure>
where
    T: Send + 'static,
    F: FnOnce(CancelToken, Limits) -> Result<T, CallFailure> + Send + 'static,
{
    let timeout = state.settings.timeout_seconds;
    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    run_limited_until(state, cancelled, deadline, timeout, work)
}

/// Like [`run_limited`], but with a caller-supplied deadline. Batch nodes use
/// this so every file gets its own fresh time limit.
fn run_limited_until<T, F>(
    _state: &PluginState,
    cancelled: &dyn Fn() -> bool,
    deadline: Instant,
    timeout: f64,
    work: F,
) -> Result<T, CallFailure>
where
    T: Send + 'static,
    F: FnOnce(CancelToken, Limits) -> Result<T, CallFailure> + Send + 'static,
{
    if cancelled() {
        return Err(CallFailure::cancelled());
    }
    if Instant::now() >= deadline {
        return Err(CallFailure::limit(format!("the call timed out after {timeout} seconds")));
    }
    let token = CancelToken::new();
    let worker_token = token.clone();
    let limits = Limits { max_output_chars: None, timeout_seconds: Some(timeout), deadline: Some(deadline) };
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("gossamer-call".to_string()).spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(worker_token, limits)));
        let result = result.unwrap_or_else(|_| Err(CallFailure::new("InternalError", "the call panicked")));
        let _ = tx.send(result);
    });
    if let Err(err) = spawned {
        return Err(CallFailure::new("InternalError", format!("cannot start a worker thread: {err}")));
    }
    loop {
        let now = Instant::now();
        if cancelled() {
            token.cancel();
            let _ = rx.recv_timeout(Duration::from_millis(120));
            return Err(CallFailure::cancelled());
        }
        if now >= deadline {
            token.cancel();
            let _ = rx.recv_timeout(Duration::from_millis(120));
            return Err(CallFailure::limit(format!("the call timed out after {timeout} seconds")));
        }
        let wait = (deadline - now).min(CANCEL_POLL);
        match rx.recv_timeout(wait) {
            Ok(result) => return result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(CallFailure::new("InternalError", "the call worker stopped unexpectedly"));
            }
        }
    }
}

/// Run a library tool with the plugin's shared settings and limits; return
/// the parsed JSON value (never printed text).
pub fn run_tool<F>(state: &PluginState, cancelled: &dyn Fn() -> bool, work: F) -> Result<Json, CallFailure>
where
    F: FnOnce(gossamer::tools::ToolSettings, CancelToken, Limits) -> Result<ToolOutput, ToolError>
        + Send
        + 'static,
{
    let timeout = state.settings.timeout_seconds;
    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    run_tool_until(state, cancelled, deadline, work)
}

/// Like [`run_tool`], but every call gets the caller's deadline (one file in
/// a batch).
pub fn run_tool_until<F>(
    state: &PluginState,
    cancelled: &dyn Fn() -> bool,
    deadline: Instant,
    work: F,
) -> Result<Json, CallFailure>
where
    F: FnOnce(gossamer::tools::ToolSettings, CancelToken, Limits) -> Result<ToolOutput, ToolError>
        + Send
        + 'static,
{
    let settings = state.tool_settings();
    let max_chars = state.settings.max_output_chars;
    let timeout = state.settings.timeout_seconds;
    let output = run_limited_until(state, cancelled, deadline, timeout, move |token, mut limits| {
        limits.timeout_seconds = Some(timeout);
        limits.deadline = Some(deadline);
        limits.max_output_chars = Some(max_chars);
        work(settings, token, limits).map_err(|error| tool_failure(error, false))
    })?;
    finish_tool_output(output)
}

fn finish_tool_output(output: ToolOutput) -> Result<Json, CallFailure> {
    let value = output.value.unwrap_or(Json::Null);
    if output.succeeded {
        // Several library tools report a refusal (blocked address, invalid
        // option, nothing citable) as an `error` object with a success exit
        // code; an error must never look like an ordinary data answer.
        if value.get("error").is_some_and(|error| !error.is_null()) {
            let message = tool_error_message(&value).unwrap_or_else(|| "the tool call failed".to_string());
            let mut failure = CallFailure::new("ToolFailed", message);
            failure.data = Some(value);
            return Err(failure);
        }
        return Ok(value);
    }
    let message = tool_error_message(&value).unwrap_or_else(|| "the tool call failed".to_string());
    let mut failure = CallFailure::new("ToolFailed", message);
    failure.data = Some(value);
    Err(failure)
}

/// Extract a readable message from a tool's error payload.
fn tool_error_message(value: &Json) -> Option<String> {
    let error = value.get("error")?;
    if error.is_null() {
        return None;
    }
    match error {
        Json::String(text) => Some(text.clone()),
        Json::Object(map) => map
            .get("message")
            .and_then(Json::as_str)
            .map(str::to_string)
            .or_else(|| map.get("code").and_then(Json::as_str).map(str::to_string)),
        _ => Some(error.to_string()),
    }
}

/// Run one catalogued source search with the shared context, cancellation and
/// size checks. Returns the typed records.
pub fn run_source_search(
    state: &PluginState,
    source: &'static ResearchSource,
    request: SourceRequest,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Json>, CallFailure> {
    let missing = state.missing_keys(source);
    if !missing.is_empty() {
        let message = if missing.len() > 1 {
            format!(
                "{} needs keys {}; set them in the environment or in Gossamer's key file (the plugin's keys.json or ~/.gossamer/keys.json).",
                source.name,
                missing.join(", ")
            )
        } else {
            format!(
                "{} needs the key {}; set it in the environment or in Gossamer's key file (the plugin's keys.json or ~/.gossamer/keys.json).",
                source.name, missing[0]
            )
        };
        return Err(CallFailure::new("MissingKey", message).with_data(serde_json::json!({
            "provider": source.id,
            "missing_keys": missing,
        })));
    }
    let ctx = state.sources.clone();
    let source_id = source.id.to_string();
    let max_chars = state.settings.max_output_chars;
    let records = run_limited(state, cancelled, move |token, limits| {
        search_controlled(&ctx, &source_id, &request, &token, &limits)
            .map_err(|error| source_failure(&source_id, error))
    })?;
    let size = serde_json::to_string(&records).map(|text| text.chars().count()).unwrap_or(0);
    if size > max_chars {
        return Err(CallFailure::limit(format!(
            "the answer has {size} characters; the limit is {max_chars}"
        )));
    }
    Ok(records)
}

/// Delete staged download files older than one day. Only the plugin's own
/// `downloads` folder is walked; directory links are never followed.
pub fn cleanup_stale_downloads(downloads: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(downloads) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let Ok(root) = std::fs::canonicalize(downloads) else {
        return;
    };
    cleanup_download_dir(downloads, &root, SystemTime::now());
}

fn cleanup_download_dir(directory: &Path, root: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            // Never follow a link out of the downloads folder.
            continue;
        }
        if file_type.is_dir() {
            let Ok(canonical) = std::fs::canonicalize(&path) else {
                continue;
            };
            if !canonical.starts_with(root) {
                continue;
            }
            let folder_modified = meta.modified().ok();
            cleanup_download_dir(&path, root, now);
            // Remove empty folders only once they are also older than a day;
            // a folder that just became empty keeps its fresh timestamp.
            let stale_folder = folder_modified
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > STALE_DOWNLOAD_AGE);
            if stale_folder {
                let empty =
                    std::fs::read_dir(&path).map(|mut entries| entries.next().is_none()).unwrap_or(false);
                if empty {
                    let _ = std::fs::remove_dir(&path);
                }
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let stale = meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STALE_DOWNLOAD_AGE);
        if !stale {
            continue;
        }
        let Ok(canonical) = std::fs::canonicalize(&path) else {
            continue;
        };
        if canonical.starts_with(root) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// A cancellation closure backed by an atomic flag.
pub fn atomic_cancel(flag: &AtomicBool) -> impl Fn() -> bool + '_ {
    move || flag.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_empty_folders_only_when_older_than_a_day() {
        let temp = tempfile::tempdir().expect("tempdir");
        let downloads = temp.path().join("downloads");
        let empty = downloads.join("empty");
        std::fs::create_dir_all(&empty).expect("empty folder");
        let root = std::fs::canonicalize(&downloads).expect("canonical downloads");
        let now = SystemTime::now();
        cleanup_download_dir(&downloads, &root, now);
        assert!(empty.is_dir(), "a fresh empty folder must be kept");
        let later = now + Duration::from_secs(2 * 24 * 60 * 60);
        cleanup_download_dir(&downloads, &root, later);
        assert!(!empty.exists(), "an old empty folder must be removed");
    }
}
