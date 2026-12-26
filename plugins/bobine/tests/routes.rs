//! Offline route tests: start the real process on port 0 and speak HTTP.
//!
//! These open no ONNX session — text conversion, refusals, health, admin
//! guards, ORT lookup and discovery — so they run on any machine. Tests that
//! need weights or the full PDF/Office converter are in `live.rs` and are
//! `#[ignore]`d.

mod harness;

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use harness::Host;

fn platform_library_name() -> &'static str {
    if cfg!(windows) {
        "onnxruntime.dll"
    } else if cfg!(target_os = "macos") {
        "libonnxruntime.dylib"
    } else {
        "libonnxruntime.so"
    }
}

fn raw_binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_bobine-plugin"));
    command.env_remove("BOBINE_PLUGIN_TOKEN").env_remove("SILK_ONNX_TOKEN");
    command
}

#[test]
fn announces_one_json_line_with_url_and_pid() {
    let host = Host::start(&["--listen", "127.0.0.1:0", "--device", "cpu"]);
    assert!(host.url.starts_with("http://127.0.0.1:"), "url: {}", host.url);
    assert!(host.url.ends_with(|c: char| c.is_ascii_digit()), "url: {}", host.url);
    assert_ne!(host.pid, 0);
    assert!(host.extra_stdout().is_empty(), "nothing else may land on stdout: {:?}", host.extra_stdout());
}

#[test]
fn a_non_loopback_host_is_refused_with_421() {
    let host = Host::start(&["--device", "cpu"]);
    // A page that rebinds its own name to 127.0.0.1 sends its name as Host.
    let answer = host.post_as("attacker.example:8080", "/v1/convert", r#"{"path": "x", "output_dir": "y"}"#);
    assert_eq!(answer.status, 421, "{}", answer.body);
    for name in ["localhost:1", "127.0.0.1", "[::1]:9", "LOCALHOST."] {
        let answer = host.post_as(name, "/v1/convert", "{}");
        assert_ne!(answer.status, 421, "{name} is loopback: {}", answer.body);
    }
    // A loopback literal with another host's name glued to the `]`: the same
    // rebinding shape, one bracket away from passing.
    let rebinding = host.post_as("[::1]evil.com", "/v1/convert", "{}");
    assert_eq!(rebinding.status, 421, "{}", rebinding.body);
}

#[test]
fn health_reports_bobine_versions_ort_and_no_warm_converters() {
    let host = Host::start(&["--device", "cpu"]);
    let answer = host.get("/health");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let health = answer.json();
    assert_eq!(health["ok"], true);
    assert_eq!(health["status"], "ok");
    assert_eq!(health["engine"], "bobine");
    assert_eq!(health["engine_version"], "0.13.2");
    assert_eq!(health["crate_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(health["bobine_version"], "0.13.2");
    assert_eq!(health["embroider_version"], "0.17.2");
    assert_eq!(health["ort_version"], "1.28.0");
    assert_eq!(health["ort_crate_version"], "2.0.0-rc.13");
    let dylib = health["ort_dylib"].as_str().expect("ort_dylib");
    assert!(PathBuf::from(dylib).is_file(), "ort_dylib exists: {dylib}");
    assert_eq!(health["ort_dylib_exists"], true);
    assert_eq!(health["ort_source"], "env");
    assert_eq!(health["providers"], serde_json::json!(["cpu"]));
    assert_eq!(health["device"], "cpu");
    assert_eq!(health["requested_device"], "cpu");
    assert_eq!(health["warm_converters"].as_array().map(Vec::len), Some(0));
    assert_eq!(health["exposed"], false, "a loopback bind is not exposed: {health}");
    assert!(health["warning"].is_null(), "no warning on a loopback bind: {health}");
    assert_eq!(health["auth"], "none");
}

#[test]
fn auto_device_is_reported_as_cpu_never_auto() {
    let host = Host::start(&["--device", "auto"]);
    let health = host.get("/health").json();
    assert_eq!(health["requested_device"], "auto");
    assert_eq!(health["device"], "cpu");
}

#[test]
fn unknown_route_is_404_and_bad_bodies_are_400() {
    let host = Host::start(&["--device", "cpu"]);
    let missing = host.get("/nope");
    assert_eq!(missing.status, 404, "{}", missing.body);
    assert!(missing.json()["error"].is_string());

    let not_object = host.post("/v1/convert", "[]");
    assert_eq!(not_object.status, 400, "{}", not_object.body);

    let bad_json = host.post("/v1/convert", "{not json");
    assert_eq!(bad_json.status, 400, "{}", bad_json.body);
}

#[test]
fn convert_requires_path_and_output_dir() {
    let host = Host::start(&["--device", "cpu"]);
    let missing = host.post("/v1/convert", r#"{"path": "in.pdf"}"#);
    assert_eq!(missing.status, 400, "{}", missing.body);
    assert!(missing.json()["error"].as_str().unwrap_or_default().contains("output_dir"));

    let missing_path = host.post("/v1/convert", r#"{"output_dir": "out"}"#);
    assert_eq!(missing_path.status, 400, "{}", missing_path.body);
    assert!(missing_path.json()["error"].as_str().unwrap_or_default().contains("path"));
}

#[test]
fn convert_streams_ndjson_and_warms_a_converter() {
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("notes.md");
    std::fs::write(&source, "# Notes\n\nA small fixture.\n").expect("write source");
    let output = dir.path().join("out");
    let host = Host::start(&["--device", "cpu"]);
    let request = format!(
        r#"{{"path": "{}", "output_dir": "{}", "settings": {{"routing_mode": "never"}}}}"#,
        source.display().to_string().replace('\\', "\\\\"),
        output.display().to_string().replace('\\', "\\\\")
    );
    let answer = host.post("/v1/convert", &request);
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(answer.header("content-type"), Some("application/x-ndjson"), "headers: {:?}", answer.headers);
    let lines: Vec<&str> = answer.body.lines().filter(|line| !line.trim().is_empty()).collect();
    assert!(!lines.is_empty(), "no NDJSON lines");
    for line in &lines {
        let value: serde_json::Value = serde_json::from_str(line).expect("each line is JSON");
        if let Some(page) = value.get("page") {
            assert!(page.is_u64());
            assert!(value.get("total").is_some_and(serde_json::Value::is_u64));
        }
    }
    let last: serde_json::Value =
        serde_json::from_str(lines.last().expect("last line")).expect("last line is JSON");
    assert!(last.get("error").is_none(), "conversion failed: {last}");
    assert_eq!(last["document"], true);
    let md_path = PathBuf::from(last["md_path"].as_str().expect("md_path"));
    assert_eq!(md_path, output.join("notes.md"));
    assert_eq!(std::fs::read_to_string(&md_path).unwrap(), "# Notes\n\nA small fixture.\n");
    assert!(last["image_dir"].as_str().unwrap_or_default().ends_with("_assets"));
    assert_eq!(last["page_count"], 0);
    assert_eq!(last["image_count"], 0);
    assert_eq!(last["data_files"], serde_json::json!([]));
    assert_eq!(last["describe"]["device_requested"], "cpu");
    assert!(last["describe"]["passes"].is_object());
    assert_eq!(last["report"]["status"], "success");
    assert_eq!(last["report"]["pages_total"], 0);
    assert_eq!(last["report"]["pages_done"], 0);
    assert_eq!(last["report"]["issues"], serde_json::json!([]));
    assert_eq!(last["warnings"], serde_json::json!([]));

    let health = host.get("/health").json();
    let warm = health["warm_converters"].as_array().expect("warm_converters");
    assert_eq!(warm.len(), 1, "{health}");
    assert_eq!(warm[0]["documents"], 1);
    assert_eq!(warm[0]["busy"], false);
    assert!(warm[0]["describe"].is_object());
    assert_eq!(warm[0]["settings"]["routing_mode"], "never");
}

#[test]
fn a_failed_conversion_is_an_error_line_not_a_non_200() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("does-not-exist.pdf");
    let output = dir.path().join("out");
    let host = Host::start(&["--device", "cpu"]);
    let request = format!(
        r#"{{"path": "{}", "output_dir": "{}"}}"#,
        missing.display().to_string().replace('\\', "\\\\"),
        output.display().to_string().replace('\\', "\\\\")
    );
    let answer = host.post("/v1/convert", &request);
    assert_eq!(answer.status, 200, "{}", answer.body);
    let last: serde_json::Value =
        serde_json::from_str(answer.body.lines().rfind(|l| !l.trim().is_empty()).unwrap())
            .expect("last line is JSON");
    assert!(last["error"].as_str().unwrap_or_default().contains("not found"), "{last}");
    assert_eq!(last["path"], missing.display().to_string());
    assert!(last.get("document").is_none());
}

#[test]
fn the_env_token_guards_the_admin_routes_and_leaves_health_open() {
    let mut host = Host::start_with(&["--device", "cpu"], &[("BOBINE_PLUGIN_TOKEN", "s3cret")]);
    let refused = host.post("/admin/shutdown", "{}");
    assert_eq!(refused.status, 401, "{}", refused.body);
    let error = refused.json();
    assert_eq!(error["error"]["type"], "auth_required", "{error}");
    assert_eq!(error["error"]["message"], "valid bearer token required", "{error}");

    let wrong = host.post_with_token("/admin/shutdown", "{}", "nope");
    assert_eq!(wrong.status, 401, "{}", wrong.body);

    // `/health` never wants the token and says only whether one guards admin.
    let health = host.get("/health");
    assert_eq!(health.status, 200);
    assert_eq!(health.json()["auth"], "bearer");

    let allowed = host.post_with_token("/admin/shutdown", "{}", "s3cret");
    assert_eq!(allowed.status, 200, "{}", allowed.body);
    assert_eq!(allowed.json(), serde_json::json!({"ok": true, "shutting_down": true}));
    let status = host.wait_exit(Duration::from_secs(30)).expect("/admin/shutdown must stop the host");
    assert_eq!(status.code(), Some(0), "a shutdown on request is a clean exit");
    assert!(!host.discovery_path().exists(), "the discovery record is removed on clean exit");
}

#[test]
fn the_silk_token_env_is_a_fallback() {
    let mut host = Host::start_with(&["--device", "cpu"], &[("SILK_ONNX_TOKEN", "from-silk")]);
    assert_eq!(host.get("/health").json()["auth"], "bearer");
    assert_eq!(host.post("/admin/shutdown", "{}").status, 401);
    let allowed = host.post_with_token("/admin/shutdown", "{}", "from-silk");
    assert_eq!(allowed.status, 200, "{}", allowed.body);
    assert_eq!(host.wait_exit(Duration::from_secs(30)).expect("exit").code(), Some(0));
}

#[test]
fn a_token_on_stdin_guards_the_admin_routes() {
    let mut host = Host::start_with_stdin(&["--device", "cpu", "--token-stdin"], "from-stdin");
    assert_eq!(host.post("/admin/shutdown", "{}").status, 401);
    let allowed = host.post_with_token("/admin/shutdown", "{}", "from-stdin");
    assert_eq!(allowed.status, 200, "{}", allowed.body);
    assert_eq!(host.wait_exit(Duration::from_secs(30)).expect("exit").code(), Some(0));
}

#[test]
fn closing_stdin_stops_the_token_stdin_host_cleanly() {
    let mut host = Host::start_with_stdin(&["--device", "cpu", "--token-stdin"], "from-stdin");
    assert!(host.discovery_path().is_file(), "the discovery record is published");
    host.close_stdin();
    let status = host.wait_exit(Duration::from_secs(30)).expect("EOF on stdin stops the host");
    assert_eq!(status.code(), Some(0), "EOF is a clean stop");
    assert!(!host.discovery_path().exists(), "the discovery record is removed on clean exit");
}

#[test]
fn an_empty_token_line_is_refused_before_serving() {
    let mut child = raw_binary()
        .arg("--token-stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("cannot run the binary");
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().expect("no stdin pipe");
        stdin.write_all(b"\n").expect("cannot write the empty line");
    }
    let output = child.wait_with_output().expect("the host did not exit");
    assert_eq!(output.status.code(), Some(2), "an empty token line is a bad argument");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--token-stdin"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).is_empty(), "nothing may be served: {output:?}");
}

#[test]
fn a_closed_stdin_is_a_bad_argument_not_a_host() {
    let output =
        raw_binary().arg("--token-stdin").stdin(Stdio::null()).output().expect("cannot run the binary");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--token-stdin"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).is_empty(), "nothing may be served");
}

#[test]
fn bad_arguments_exit_2() {
    for args in [
        vec!["--nope"],
        vec!["--device", "dml"],
        vec!["--listen", "not-an-addr"],
        vec!["--weave-node", "--listen", "127.0.0.1:0"],
        vec!["--weave-node", "--token-stdin"],
    ] {
        let output = raw_binary().args(&args).output().expect("cannot run the binary");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.trim().is_empty(), "{args:?}: no stderr");
        assert!(String::from_utf8_lossy(&output.stdout).is_empty(), "{args:?}: stdout must stay clean");
    }
}

#[test]
fn version_names_the_crate_bobine_and_the_embroider_it_was_built_against() {
    for flag in ["--version", "-V"] {
        let output = raw_binary().arg(flag).output().expect("cannot run the binary");
        assert_eq!(output.status.code(), Some(0), "{flag}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Silk's manager greps the `(embroider X)` token before it spawns.
        assert_eq!(
            stdout.trim(),
            format!(
                "bobine-plugin {} (bobine {}, embroider {})",
                env!("CARGO_PKG_VERSION"),
                "0.13.2",
                "0.17.2"
            ),
            "{flag}"
        );
    }
}

#[test]
fn missing_ort_fails_clearly_naming_embroider() {
    let home = tempfile::tempdir().expect("tempdir");
    let state = tempfile::tempdir().expect("tempdir");
    let output = raw_binary()
        .args(["--listen", "127.0.0.1:0"])
        .env_remove("ORT_DYLIB_PATH")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env("WEAVE_PLUGINS_STATE_DIR", state.path())
        .output()
        .expect("cannot run the binary");
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("opticswolf/embroider"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).is_empty(), "nothing may be served");
}

#[test]
fn ort_dylib_path_pointing_at_a_missing_file_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing-ort");
    let output = raw_binary()
        .args(["--listen", "127.0.0.1:0"])
        .env("ORT_DYLIB_PATH", &missing)
        .env("WEAVE_PLUGINS_STATE_DIR", dir.path().join("state"))
        .output()
        .expect("cannot run the binary");
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ORT_DYLIB_PATH"), "{stderr}");
    assert!(stderr.contains("missing-ort"), "{stderr}");
}

#[test]
fn an_onnx_runtime_that_is_too_old_is_refused_naming_both_versions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let old = plugin_common::test_support::stub_onnx_runtime(dir.path(), "1.17.1");
    let output = raw_binary()
        .args(["--listen", "127.0.0.1:0"])
        .env("ORT_DYLIB_PATH", &old)
        .env("WEAVE_PLUGINS_STATE_DIR", dir.path().join("state"))
        .output()
        .expect("cannot run the binary");
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("1.17.1") && stderr.contains("1.28 or newer"), "{stderr}");
}

#[test]
fn ort_resolves_from_the_embroider_plugin_directory() {
    let home = tempfile::tempdir().expect("tempdir");
    let library = home
        .path()
        .join(".weave")
        .join("plugins")
        .join("opticswolf")
        .join("embroider")
        .join("bin")
        .join(platform_library_name());
    plugin_common::test_support::stub_onnx_runtime(library.parent().unwrap(), "1.28.0");
    let home_text = home.path().to_string_lossy().into_owned();
    let host = Host::start_custom(
        &["--listen", "127.0.0.1:0", "--device", "cpu"],
        &[("HOME", &home_text), ("USERPROFILE", &home_text)],
        &["ORT_DYLIB_PATH"],
        None,
    );
    let health = host.get("/health").json();
    assert_eq!(health["ort_source"], "embroider", "{health}");
    assert_eq!(health["ort_dylib_exists"], true, "{health}");
    let resolved = PathBuf::from(health["ort_dylib"].as_str().expect("ort_dylib"));
    assert_eq!(std::fs::canonicalize(&resolved).unwrap(), std::fs::canonicalize(&library).unwrap());
}

#[test]
fn user_plugin_dir_env_overrides_home_for_ort() {
    let home = tempfile::tempdir().expect("home tempdir");
    let root = tempfile::tempdir().expect("plugin root tempdir");
    let library = root.path().join("opticswolf").join("embroider").join("bin").join(platform_library_name());
    plugin_common::test_support::stub_onnx_runtime(library.parent().unwrap(), "1.28.0");
    let home_text = home.path().to_string_lossy().into_owned();
    let root_text = root.path().to_string_lossy().into_owned();
    let host = Host::start_custom(
        &["--listen", "127.0.0.1:0", "--device", "cpu"],
        &[("WEAVE_USER_PLUGIN_DIR", &root_text), ("HOME", &home_text), ("USERPROFILE", &home_text)],
        &["ORT_DYLIB_PATH"],
        None,
    );
    let health = host.get("/health").json();
    assert_eq!(health["ort_source"], "embroider", "{health}");
    assert_eq!(health["ort_dylib_exists"], true, "{health}");
    let resolved = PathBuf::from(health["ort_dylib"].as_str().expect("ort_dylib"));
    assert_eq!(std::fs::canonicalize(&resolved).unwrap(), std::fs::canonicalize(&library).unwrap());
}

#[test]
fn non_loopback_bind_without_token_is_refused_before_serving() {
    let output = raw_binary()
        .args(["--listen", "0.0.0.0:0", "--device", "cpu"])
        .stdin(Stdio::null())
        .output()
        .expect("run bobine-plugin");
    assert_eq!(output.status.code(), Some(2), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--token-stdin"), "{stderr}");
    assert!(output.stdout.is_empty(), "nothing may be served: {:?}", output.stdout);
}

#[test]
fn discovery_is_published_after_bind_and_removed_on_shutdown() {
    let mut host = Host::start(&["--device", "cpu"]);
    let path = host.discovery_path();
    let record = host.discovery().expect("the discovery record is published after bind");
    assert_eq!(record["url"], host.url);
    assert_eq!(record["pid"], host.pid);
    assert_eq!(record["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(path, host.state_dir.join("bobine.json"));

    let answer = host.post("/admin/shutdown", "{}");
    assert_eq!(answer.status, 200, "{}", answer.body);
    let status = host.wait_exit(Duration::from_secs(30)).expect("exit");
    assert_eq!(status.code(), Some(0));
    assert!(!path.exists(), "the discovery record is removed on clean exit");
}
