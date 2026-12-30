// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The `bobine.convert` node kind: one document in, Markdown and staged assets
//! out, sharing the same warm converter pool as `/v1/convert`.
//!
//! Long conversions run detached when the host asks (`can_detach: true`), with
//! progress and a Markdown preview reported through the live frames.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bobine::ProgressHooks;
use weave_node::prelude::*;
use weave_node::{json, Inputs, Json, Outputs};

use crate::convert::ConverterPool;
use plugin_common::service::{DetachedContext, DetachedJob};

/// The shared warm converter pool used by the node kind (the HTTP host owns
/// the same instance through [`install_pool`]).
static POOL: OnceLock<Arc<ConverterPool>> = OnceLock::new();

/// Install the host's pool for the node kind. Ignored if one was already
/// installed (tests and direct library use fall back to [`shared_pool`]).
pub fn install_pool(pool: Arc<ConverterPool>) {
    let _ = POOL.set(pool);
}

/// The process-wide converter pool, opening the default one lazily.
pub fn shared_pool() -> Arc<ConverterPool> {
    POOL.get_or_init(|| {
        Arc::new(ConverterPool::new(None, Duration::from_secs(600), bobine::config::Device::Auto))
    })
    .clone()
}

/// Convert a PDF, Office document, JATS/HTML or text file to Markdown with
/// bobine, writing the Markdown and staged assets into an output folder.
#[derive(Default)]
pub struct ConvertNode {
    path: String,
    output_dir: String,
    settings: String,
    markdown: String,
    md_path: String,
    assets_dir: String,
    assets: Json,
    data_files: Json,
    page_count: i64,
    image_count: i64,
}

impl Node for ConvertNode {
    const KIND: &'static str = "bobine.convert";
    const STATE_API: u32 = 2;

    fn declaration() -> Json {
        let mut decl: Json = serde_json::from_str(include_str!("../declarations/bobine.convert.json"))
            .expect("bobine.convert declaration is valid JSON");
        decl["module"] = json!(env!("CARGO_PKG_NAME"));
        weave_node::finalize_declaration(decl)
    }

    fn read(inputs: &Inputs) -> Result<Self, String> {
        Ok(ConvertNode {
            path: inputs.bidirectional("path", json!(""))?,
            output_dir: inputs.bidirectional("output_dir", json!(""))?,
            settings: inputs.bidirectional("settings", json!("{}"))?,
            ..Default::default()
        })
    }

    fn write(self, outputs: &mut Outputs) {
        outputs.set("markdown", self.markdown);
        outputs.set("md_path", self.md_path);
        outputs.set("assets_dir", self.assets_dir);
        outputs.set("assets", self.assets);
        outputs.set("data_files", self.data_files);
        outputs.set("page_count", self.page_count);
        outputs.set("image_count", self.image_count);
    }

    fn migrate(from_api: u32, state: &str) -> Result<String, String> {
        weave_node::no_migration(Self::KIND, Self::STATE_API, from_api, state)
    }
}

impl Compute for ConvertNode {
    fn compute(&mut self, ctx: &mut Ctx) -> Result<(), String> {
        let path_text = self.path.trim().to_string();
        if path_text.is_empty() {
            return Err("bobine.convert: input 'path' is empty".to_string());
        }
        let path = PathBuf::from(&path_text);
        let settings = parse_settings(&self.settings)?;
        let output_dir = if self.output_dir.trim().is_empty() {
            default_output_dir(&path)
        } else {
            PathBuf::from(self.output_dir.trim())
        };
        let pool = shared_pool();
        let entry = pool.acquire(&settings)?;
        ctx.progress_labeled(0.0, "starting");
        // `ProgressHooks` takes shared callbacks while `Ctx` needs `&mut self`
        // for progress/display: the `RefCell` hands out the one borrow the
        // callbacks need, and is released before the final output write.
        let ctx_cell = RefCell::new(&mut *ctx);
        let hooks = ProgressHooks::new()
            .with_should_continue(|| !ctx_cell.borrow().cancelled())
            .with_on_page(|page, total| {
                let mut ctx = ctx_cell.borrow_mut();
                let done = if total > 0 { (page as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
                let message = if total > 0 { format!("page {page}/{total}") } else { format!("page {page}") };
                ctx.progress_labeled(done, message);
            });
        let result = crate::convert::convert_document(&entry, &path, &output_dir, &hooks);
        drop(hooks);
        let ctx = ctx_cell.into_inner();
        let converted = match result {
            Ok(converted) => converted,
            Err(message) => {
                if ctx.cancelled() {
                    return Err("cancelled".to_string());
                }
                return Err(message);
            }
        };
        let document = converted.document;
        let assets = collect_assets(&document.image_dir, &document.data_files);
        let data_files: Vec<String> =
            document.data_files.iter().map(|path| path.to_string_lossy().into_owned()).collect();
        self.markdown = document.md_text.clone();
        self.md_path = document.md_path.to_string_lossy().into_owned();
        self.assets_dir = document.image_dir.to_string_lossy().into_owned();
        self.assets = json!(assets);
        self.data_files = json!(data_files);
        self.page_count = document.page_count as i64;
        self.image_count = document.image_count as i64;
        let status = crate::convert::status_line(&converted.report);
        ctx.progress_labeled(1.0, &status);
        if converted.report.status != bobine::RunStatus::Success || !converted.report.issues.is_empty() {
            ctx.status(&status);
        }
        ctx.display("preview", self.markdown.clone());
        Ok(())
    }
}

/// Parse the `settings` JSON text into a JSON object.
fn parse_settings(raw: &str) -> Result<Json, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(json!({}));
    }
    let value: Json = serde_json::from_str(raw)
        .map_err(|err| format!("bobine.convert: settings must be a JSON object: {err}"))?;
    match value {
        Json::Null => Ok(json!({})),
        Json::Object(_) => Ok(value),
        _ => Err("bobine.convert: settings must be a JSON object".to_string()),
    }
}

/// Where an empty `output_dir` lands: `<parent>/<stem>_converted`.
fn default_output_dir(path: &Path) -> PathBuf {
    let stem = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("document");
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    parent.join(format!("{stem}_converted"))
}

/// Every file under *image_dir* plus *data_files*, sorted and deduplicated.
fn collect_assets(image_dir: &Path, data_files: &[PathBuf]) -> Vec<String> {
    let mut paths = BTreeSet::new();
    collect_files(image_dir, &mut paths);
    for path in data_files {
        paths.insert(path.clone());
    }
    paths.into_iter().map(|path| path.to_string_lossy().into_owned()).collect()
}

fn collect_files(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_files(&path, out);
        } else if kind.is_file() {
            out.insert(path);
        }
    }
}

/// The detached handler for the service loop: `bobine.convert` can always run
/// detached so the host keeps its UI live while a long document converts.
pub fn detach(kind: &str, inputs: &Inputs, state: Option<&str>) -> Option<DetachedJob> {
    if kind != ConvertNode::KIND {
        return None;
    }
    let inputs = inputs.clone();
    let state = state.map(str::to_string);
    Some(Box::new(move |mut ctx: DetachedContext| {
        let instance = ctx.instance();
        WEAVE_NODES.compute_instance(instance, ConvertNode::KIND, &inputs, &mut ctx, state)
    }))
}

weave_node::export!(ConvertNode);

#[cfg(test)]
mod tests {
    use super::*;
    use weave_node::{Ctx, Host, Value};

    #[derive(Default)]
    struct RecordingHost {
        progress: Vec<(f32, Option<String>)>,
        displays: Vec<(String, Value)>,
    }

    impl Host for RecordingHost {
        fn progress(&mut self, done: f32) {
            self.progress.push((done, None));
        }
        fn progress_labeled(&mut self, done: f32, message: Option<&str>) {
            self.progress.push((done, message.map(str::to_string)));
        }
        fn display(&mut self, name: &str, value: &Value) {
            self.displays.push((name.to_string(), value.clone()));
        }
    }

    fn inputs_for(path: &Path, output_dir: &str) -> Inputs {
        Inputs::new(
            vec![
                ("path".to_string(), Value::Text(path.to_string_lossy().into_owned())),
                ("output_dir".to_string(), Value::Text(output_dir.to_string())),
            ],
            Default::default(),
        )
    }

    #[test]
    fn declaration_exposes_the_kind_ports_and_controls() {
        let decl = ConvertNode::declaration();
        assert_eq!(decl["format"], "weave-declaration-2");
        assert_eq!(decl["kind"], "bobine.convert");
        assert_eq!(decl["module"], "bobine-plugin");
        assert_eq!(decl["provider"], "process");
        assert_eq!(decl["execution"], "threaded");
        assert_eq!(decl["capabilities"], json!(["fs", "threads", "gpu"]));
        assert_eq!(decl["state"]["api"], 2);
        assert!(
            decl["state"]["signature"].as_str().unwrap_or_default().starts_with("sha256:"),
            "state signature: {}",
            decl["state"]
        );
        assert!(
            decl["meta"]["summary"].as_str().is_some_and(|s| !s.is_empty()),
            "meta.summary: {}",
            decl["meta"]
        );
        assert!(
            decl["meta"]["description"].as_str().is_some_and(|s| !s.is_empty()),
            "meta.description: {}",
            decl["meta"]
        );
        assert!(
            decl["meta"]["aliases"].as_array().is_some_and(|aliases| !aliases.is_empty()),
            "meta.aliases: {}",
            decl["meta"]
        );
        assert_eq!(decl["effects"]["reads"], json!(["fs"]));
        assert_eq!(decl["effects"]["writes"], json!(["fs"]));
        assert_eq!(decl["effects"]["gpu"], true);
        assert_eq!(decl["effects"]["cost"], "expensive");
        // Default-valued fields are left to the reader.
        assert!(decl.get("resident").is_none(), "resident: {decl}");
        assert!(decl.get("structure").is_none(), "structure: {decl}");
        for (key, default) in
            [("destructive", json!(false)), ("net", json!(false)), ("deterministic", json!(true))]
        {
            assert_ne!(
                decl["effects"].get(key),
                Some(&default),
                "effects.{key} equals its default: {}",
                decl["effects"]
            );
        }
        assert!(
            decl["examples"].as_array().is_some_and(|examples| !examples.is_empty()),
            "examples: {}",
            decl["examples"]
        );

        let inputs = decl["ports"]["inputs"].as_array().unwrap();
        let input_names: Vec<&str> = inputs.iter().filter_map(|p| p["name"].as_str()).collect();
        assert_eq!(input_names, ["path", "output_dir", "settings"]);
        assert_eq!(inputs[0]["type"], "filepath");
        assert_eq!(inputs[0]["required"], false);
        assert_eq!(inputs[0]["fallback"], "control:path");
        assert_eq!(inputs[1]["type"], "dirpath");
        assert_eq!(inputs[1]["required"], false);
        assert_eq!(inputs[1]["fallback"], "control:output_dir");
        assert_eq!(inputs[2]["type"], "string");
        assert_eq!(inputs[2]["required"], false);
        assert_eq!(inputs[2]["fallback"], "control:settings");
        for port in inputs {
            assert!(!port["description"].as_str().unwrap_or_default().is_empty(), "{port}");
        }

        let outputs = decl["ports"]["outputs"].as_array().unwrap();
        let output_names: Vec<&str> = outputs.iter().filter_map(|p| p["name"].as_str()).collect();
        assert_eq!(
            output_names,
            ["markdown", "md_path", "assets_dir", "assets", "data_files", "page_count", "image_count"]
        );
        assert_eq!(outputs[1]["type"], "filepath");
        assert_eq!(outputs[2]["type"], "dirpath");
        for port in outputs {
            assert!(!port["description"].as_str().unwrap_or_default().is_empty(), "{port}");
            assert_ne!(port.get("streams"), Some(&json!(false)), "{port}");
        }

        let controls = decl["controls"].as_array().unwrap();
        let by_name = |name: &str| {
            controls.iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("no control {name}"))
        };
        assert_eq!(by_name("path")["kind"], "path");
        assert_eq!(by_name("path")["role"], "BIDIRECTIONAL");
        assert_eq!(by_name("output_dir")["mode"], "folder");
        assert_eq!(by_name("settings")["multiline"], true);
        assert_eq!(by_name("preview")["kind"], "display");
        assert_eq!(by_name("preview")["format"], "markdown");
        assert_eq!(by_name("progress")["kind"], "progress");
        for control in controls {
            if matches!(control["kind"].as_str(), Some("separator" | "heading")) {
                continue;
            }
            assert!(!control["description"].as_str().unwrap_or_default().is_empty(), "{control}");
            assert_ne!(control.get("persisted"), Some(&json!(true)), "{control}");
        }
    }

    #[test]
    fn converts_a_text_document_and_reports_progress_and_preview() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("notes.md");
        std::fs::write(&source, "# Notes\n\nA small fixture.\n").unwrap();
        let output = dir.path().join("out");
        let inputs = inputs_for(&source, &output.to_string_lossy());

        let mut host = RecordingHost::default();
        let mut ctx = Ctx::new(&mut host, None);
        let outputs = WEAVE_NODES.compute(ConvertNode::KIND, &inputs, &mut ctx).expect("compute");
        assert_eq!(outputs.get("markdown"), Some(&Value::Text("# Notes\n\nA small fixture.\n".to_string())));
        let md_path = match outputs.get("md_path") {
            Some(Value::Text(path)) => PathBuf::from(path),
            other => panic!("md_path: {other:?}"),
        };
        assert_eq!(md_path, output.join("notes.md"));
        assert!(md_path.is_file(), "the markdown file is written");
        assert_eq!(outputs.get("page_count"), Some(&Value::Int(0)));
        assert_eq!(outputs.get("image_count"), Some(&Value::Int(0)));
        assert_eq!(outputs.get("assets"), Some(&Value::Json(json!([]))));
        assert_eq!(outputs.get("data_files"), Some(&Value::Json(json!([]))));
        assert_eq!(
            host.progress.last().map(|(done, message)| (*done, message.as_deref())),
            Some((1.0, Some("converted")))
        );
        assert_eq!(host.displays.first().map(|(name, _)| name.as_str()), Some("preview"));
    }

    #[test]
    fn an_empty_output_dir_lands_beside_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("report.txt");
        std::fs::write(&source, "plain text").unwrap();
        let inputs = inputs_for(&source, "");
        let mut host = RecordingHost::default();
        let mut ctx = Ctx::new(&mut host, None);
        let outputs = WEAVE_NODES.compute(ConvertNode::KIND, &inputs, &mut ctx).expect("compute");
        let md_path = match outputs.get("md_path") {
            Some(Value::Text(path)) => PathBuf::from(path),
            other => panic!("md_path: {other:?}"),
        };
        assert_eq!(md_path, dir.path().join("report_converted").join("report.md"));
        assert!(md_path.is_file());
    }

    #[test]
    fn every_declaration_has_an_icon_and_tooltip_text() {
        const ICONS: [&str; 1] = ["markdown"];
        let text = |value: &Json| value.as_str().is_some_and(|s| !s.trim().is_empty());
        for decl in WEAVE_NODES.declarations() {
            let kind = decl["kind"].as_str().unwrap();
            for key in ["summary", "description", "icon"] {
                assert!(text(&decl["meta"][key]), "{kind}: meta.{key} is empty");
            }
            let icon = decl["meta"]["icon"].as_str().unwrap();
            assert!(ICONS.contains(&icon), "{kind}: icon {icon:?} is not in the list");
            for side in ["inputs", "outputs"] {
                for port in decl["ports"][side].as_array().into_iter().flatten() {
                    assert!(text(&port["description"]), "{kind}: {side} port {port}");
                }
            }
            for control in decl["controls"].as_array().into_iter().flatten() {
                if matches!(control["kind"].as_str(), Some("separator" | "heading")) {
                    continue;
                }
                assert!(text(&control["description"]), "{kind}: control {control}");
                for option in control["options"].as_array().into_iter().flatten() {
                    assert!(text(&option["doc"]), "{kind}: option {option}");
                }
            }
        }
    }

    #[test]
    fn only_bobine_convert_detaches() {
        let inputs = Inputs::default();
        assert!(detach("something.else", &inputs, None).is_none());
        assert!(detach(ConvertNode::KIND, &inputs, None).is_some());
    }
}
