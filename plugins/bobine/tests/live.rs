//! Live converter tests: real Office/PDF fixtures through the real binary.
//!
//! `#[ignore]`d because they run bobine's full document pipeline (and the
//! default-settings case opens ONNX sessions, so the models must be in the
//! Hugging Face cache or downloadable). Run them locally with:
//!
//! ```sh
//! export ORT_DYLIB_PATH='<venv>/Lib/site-packages/onnxruntime/capi/onnxruntime.dll'
//! HF_HUB_OFFLINE=1 cargo test -p bobine-plugin --test live -- --ignored --nocapture
//! ```

mod harness;

use std::path::Path;

use harness::Host;

fn convert(host: &Host, name: &str, settings: &str) -> serde_json::Value {
    let path = harness::fixture(name);
    assert!(path.is_file(), "missing fixture {}", path.display());
    let output = tempfile::tempdir().expect("tempdir");
    let request = format!(
        r#"{{"path": "{}", "output_dir": "{}", "settings": {}}}"#,
        path.display().to_string().replace('\\', "\\\\"),
        output.path().display().to_string().replace('\\', "\\\\"),
        settings
    );
    let answer = host.post("/v1/convert", &request);
    assert_eq!(answer.status, 200, "{name}: {}", answer.body);
    let lines: Vec<&str> = answer.body.lines().filter(|line| !line.trim().is_empty()).collect();
    assert!(!lines.is_empty(), "{name}: no NDJSON lines");
    let last: serde_json::Value =
        serde_json::from_str(lines.last().expect("last line")).expect("last line is JSON");
    assert!(last.get("error").is_none(), "{name}: {last}");
    assert_eq!(last["document"], true, "{name}: {last}");
    let md = last["md_path"].as_str().expect("md_path");
    assert!(Path::new(md).is_file(), "{name}: no {md}");
    last
}

#[test]
#[ignore = "runs bobine's Office/PDF converter paths"]
fn converts_office_and_pdf_to_markdown() {
    let host = Host::start(&["--device", "cpu"]);
    // The fast PDF path: text layer only, no ONNX models.
    convert(&host, "sample.docx", r#"{"routing_mode": "never"}"#);
    convert(&host, "tiny.pdf", r#"{"routing_mode": "never"}"#);
}

#[test]
#[ignore = "opens ONNX sessions; needs bobine's model weights in the Hugging Face cache or downloadable"]
fn converts_a_pdf_with_the_default_models() {
    let host = Host::start(&["--device", "cpu"]);
    let last = convert(&host, "tiny.pdf", "{}");
    assert!(last["describe"]["device_requested"].is_string(), "{last}");
}
