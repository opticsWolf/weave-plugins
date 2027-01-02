// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The committed declaration files match the declarations built in Rust, and
//! the research declarations stay in step with the library source catalogue.
//! Regenerate with `GOSSAMER_BLESS=1 cargo test -p gossamer-plugin --test declarations`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use gossamer::sources::research_sources;
use serde_json::{json, Value as Json};

#[test]
fn committed_declarations_match_the_builder() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("declarations");
    std::fs::create_dir_all(&dir).expect("declarations folder");
    let files = gossamer_plugin::declarations::rendered_files();
    assert_eq!(files.len(), gossamer_plugin::declarations::AREAS.len() + 7);
    if std::env::var_os("GOSSAMER_BLESS").is_some() {
        for (name, text) in &files {
            std::fs::write(dir.join(name), text).expect("write declaration");
        }
        return;
    }
    let mut expected_names = BTreeSet::new();
    for (name, text) in &files {
        expected_names.insert(name.clone());
        let path = dir.join(name);
        let committed = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
            .replace("\r\n", "\n");
        assert!(
            committed == *text,
            "{} is stale; regenerate with GOSSAMER_BLESS=1 cargo test -p gossamer-plugin --test declarations",
            path.display()
        );
    }
    let actual_names: BTreeSet<String> = std::fs::read_dir(&dir)
        .expect("declarations folder")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("json"))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(actual_names, expected_names, "declaration folder has stale or missing files");
}

#[test]
fn every_declaration_is_manual_and_has_plain_descriptions() {
    let all = gossamer_plugin::declarations::all_raw();
    assert_eq!(all.len(), 12);
    for declaration in all {
        let kind = declaration["kind"].as_str().unwrap_or("?");
        assert_eq!(declaration["execution"], "threaded_manual", "{kind}");
        let offline = matches!(kind, "gossamer.paper_list" | "gossamer.export_bibtex");
        assert_eq!(declaration["effects"]["net"] == true, !offline, "{kind}");
        let capabilities: Vec<&str> = declaration["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .filter_map(Json::as_str)
            .collect();
        assert_eq!(capabilities.contains(&"net"), !offline, "{kind}: {capabilities:?}");
        assert_eq!(declaration["state"]["api"], 1, "{kind}");
        let inputs = declaration["ports"]["inputs"].as_array().expect("inputs");
        assert!(
            inputs.iter().any(|port| port["name"] == "exec_in" && port["type"] == "exec"),
            "{kind}: exec_in"
        );
        for side in ["inputs", "outputs"] {
            for port in declaration["ports"][side].as_array().expect("ports") {
                let text = port["description"].as_str().unwrap_or("").trim();
                assert!(!text.is_empty(), "{kind}: empty {side} description on {port}");
            }
        }
        let meta_description = declaration["meta"]["description"].as_str().unwrap_or("").trim();
        assert!(!meta_description.is_empty(), "{kind}: empty meta description");
        for control in declaration["controls"].as_array().expect("controls") {
            if control["kind"] == "separator" {
                continue;
            }
            let text = control["description"].as_str().unwrap_or("").trim();
            assert!(!text.is_empty(), "{kind}: empty control description on {control}");
        }
    }
}

fn providers_in_area(area: &str) -> Vec<&'static gossamer::sources::ResearchSource> {
    research_sources().iter().filter(|source| source.area == area).collect()
}

#[test]
fn research_provider_dropdowns_cover_the_whole_catalogue() {
    let mut covered: Vec<&str> = Vec::new();
    for area in &gossamer_plugin::declarations::AREAS {
        let declaration = gossamer_plugin::declarations::raw(area.kind).expect("research declaration");
        assert_eq!(declaration["meta"]["name"], area.name, "{}", area.kind);
        assert_eq!(declaration["meta"]["title"], area.name, "{}", area.kind);
        let description = declaration["meta"]["description"].as_str().expect("description");
        let controls = declaration["controls"].as_array().expect("controls");
        let provider_control =
            controls.iter().find(|control| control["name"] == "provider").expect("provider control");
        assert_eq!(provider_control["kind"], "choice", "{}", area.kind);
        assert_eq!(provider_control["role"], "BIDIRECTIONAL", "{}", area.kind);
        let options = provider_control["options"].as_array().expect("provider options");
        let sources = providers_in_area(area.area);
        assert!(!sources.is_empty(), "{} has no sources", area.area);
        assert_eq!(options.len(), sources.len(), "{} dropdown length", area.name);
        for (option, source) in options.iter().zip(sources.iter()) {
            assert_eq!(option["value"], source.id, "{}", area.kind);
            let label = option["label"].as_str().expect("option label");
            let expected_label = if source.requires_key {
                format!("{} (key needed)", source.name)
            } else {
                source.name.to_string()
            };
            assert_eq!(label, expected_label, "{}: dropdown label", area.kind);
            let doc = option["doc"].as_str().expect("option doc");
            assert!(doc.contains(source.description.trim_end_matches('.')), "{}: {doc}", area.kind);
            for key in source.key_names.iter().chain(source.optional_keys.iter()) {
                assert!(doc.contains(key), "{}: dropdown doc {doc} omits {key}", area.kind);
            }
            assert!(
                description.contains(source.name),
                "{}: node description omits {}",
                area.kind,
                source.name
            );
            if source.requires_key {
                for key in source.key_names {
                    assert!(description.contains(key), "{}: node description omits key {key}", area.kind);
                }
            }
            covered.push(source.id);
        }
        let expected_default = sources
            .iter()
            .find(|source| !source.requires_key)
            .or_else(|| sources.first())
            .map(|source| source.id)
            .unwrap_or("");
        assert_eq!(provider_control["default"], expected_default, "{}", area.kind);
        let defaults: Vec<&str> =
            sources.iter().filter(|source| source.id == expected_default).map(|source| source.id).collect();
        assert!(defaults.len() <= 1);

        let inputs: Vec<&str> = declaration["ports"]["inputs"]
            .as_array()
            .expect("inputs")
            .iter()
            .filter_map(|port| port["name"].as_str())
            .collect();
        assert!(inputs.contains(&"exec_in"), "{}", area.kind);
        assert!(inputs.contains(&"query"), "{}", area.kind);
        assert!(inputs.contains(&"provider"), "{}", area.kind);
        assert!(inputs.contains(&"max_results"), "{}", area.kind);
        let outputs: Vec<&str> = declaration["ports"]["outputs"]
            .as_array()
            .expect("outputs")
            .iter()
            .filter_map(|port| port["name"].as_str())
            .collect();
        assert_eq!(outputs, ["records", "failures"], "{}", area.kind);
    }
    let catalogue_ids: Vec<&str> = research_sources().iter().map(|source| source.id).collect();
    assert_eq!(covered, catalogue_ids, "every catalogue source appears in exactly one dropdown");
    assert_eq!(covered.len(), 28, "the plan's 28 sources are all present");
    let areas: BTreeSet<&str> = research_sources().iter().map(|source| source.area).collect();
    assert_eq!(
        areas,
        gossamer_plugin::declarations::AREAS.iter().map(|area| area.area).collect(),
        "every catalogue area has a research node"
    );
}

#[test]
fn provider_dropdown_labels_are_short_and_keys_stay_in_help() {
    for source in research_sources() {
        let label = gossamer_plugin::declarations::provider_label(source);
        if source.requires_key {
            assert_eq!(label, format!("{} (key needed)", source.name), "{}", source.id);
            for key in source.key_names {
                assert!(!label.contains(key), "{}: label {label} still carries {key}", source.id);
            }
        } else {
            assert_eq!(label, source.name, "{}", source.id);
        }
        let doc = gossamer_plugin::declarations::provider_doc(source);
        for key in source.key_names.iter().chain(source.optional_keys.iter()) {
            assert!(doc.contains(key), "{}: help {doc} omits {key}", source.id);
        }
    }
}

#[test]
fn research_option_settings_follow_the_catalogue_and_show_only_for_their_provider() {
    for area in &gossamer_plugin::declarations::AREAS {
        let declaration = gossamer_plugin::declarations::raw(area.kind).expect("research declaration");
        let controls = declaration["controls"].as_array().expect("controls");
        let sources = providers_in_area(area.area);
        let mut expected: BTreeMap<&str, (Vec<&str>, Vec<String>)> = BTreeMap::new();
        for source in &sources {
            for option in source.options {
                let entry = expected.entry(option.name).or_default();
                if !entry.0.contains(&source.id) {
                    entry.0.push(source.id);
                }
                if !entry.1.iter().any(|help| help == option.help) {
                    entry.1.push(option.help.to_string());
                }
            }
        }
        let mut seen_options: BTreeSet<&str> = BTreeSet::new();
        for control in controls {
            let Some(show_when) = control.get("show_when") else {
                continue;
            };
            let name = control["name"].as_str().expect("control name");
            assert!(expected.contains_key(name), "{}: unexpected option control {name}", area.kind);
            assert!(seen_options.insert(name), "{}: duplicate option control {name}", area.kind);
            assert_eq!(show_when["control"], "provider", "{}: {name}", area.kind);
            let values: Vec<&str> = show_when["values"]
                .as_array()
                .expect("show_when values")
                .iter()
                .filter_map(Json::as_str)
                .collect();
            let (expected_ids, helps) = &expected[name];
            assert_eq!(&values, expected_ids, "{}: show_when values for {name}", area.kind);
            assert_eq!(control["label"], gossamer_plugin::declarations::humanize_option(name));
            let description = control["description"].as_str().expect("description");
            for help in helps {
                assert!(description.contains(help.as_str()), "{}: {name} help {description}", area.kind);
            }
        }
        let expected_names: BTreeSet<&str> = expected.keys().copied().collect();
        let actual_names: BTreeSet<&str> = seen_options.into_iter().collect();
        assert_eq!(actual_names, expected_names, "{}: option controls", area.kind);
    }
    assert_eq!(gossamer_plugin::declarations::humanize_option("startPeriod"), "Start Period");
    assert_eq!(gossamer_plugin::declarations::humanize_option("bill_type"), "Bill type");
}

#[test]
fn the_node_table_exports_all_kinds_in_manifest_order() {
    let declared: Vec<&str> = gossamer_plugin::WEAVE_NODES.kinds.iter().map(|kind| kind.kind).collect();
    let expected = [
        "gossamer.web_search",
        "gossamer.read_web_page",
        "gossamer.download_file",
        "gossamer.find_paper",
        "gossamer.check_links",
        "gossamer.paper_list",
        "gossamer.export_bibtex",
        "gossamer.research_scholarly",
        "gossamer.research_legal",
        "gossamer.research_patent",
        "gossamer.research_finance",
        "gossamer.research_weather",
    ];
    assert_eq!(declared, expected);
    for area in &gossamer_plugin::declarations::AREAS {
        let by_node = gossamer_plugin::declarations::declaration(area.kind);
        assert_eq!(by_node["kind"], json!(area.kind));
        assert!(by_node["state"]["signature"].as_str().unwrap_or_default().starts_with("sha256:"));
    }
}

#[test]
fn no_control_shares_a_name_with_an_output() {
    for declaration in gossamer_plugin::declarations::all_raw() {
        let kind = declaration["kind"].as_str().unwrap_or("?");
        let outputs: BTreeSet<&str> = declaration["ports"]["outputs"]
            .as_array()
            .expect("outputs")
            .iter()
            .filter_map(|port| port["name"].as_str())
            .collect();
        for control in declaration["controls"].as_array().expect("controls") {
            if control["kind"] == "separator" {
                continue;
            }
            let name = control["name"].as_str().expect("named control");
            assert!(!outputs.contains(name), "{kind}: control {name:?} shares its name with an output");
        }
    }
}
