// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The committed `contract/gossamer-rpc-1.json` is generated from the method
//! table and parameter structs.
//! Regenerate with `GOSSAMER_BLESS=1 cargo test -p gossamer-plugin --test contract`.

use std::path::Path;

use serde_json::Value as Json;

#[test]
fn committed_contract_matches_the_method_table() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(gossamer_plugin::contract::CONTRACT_PATH);
    let rendered = gossamer_plugin::contract::render();
    if std::env::var_os("GOSSAMER_BLESS").is_some() {
        std::fs::write(&path, &rendered).expect("write contract");
        return;
    }
    let committed = std::fs::read_to_string(&path).expect("contract file exists").replace("\r\n", "\n");
    assert!(
        committed == rendered,
        "{} is stale; regenerate with GOSSAMER_BLESS=1 cargo test -p gossamer-plugin --test contract",
        path.display()
    );
}

fn sample_for(property: &Json) -> Json {
    if let Some(types) = property.get("type").and_then(Json::as_array) {
        let ty = types.iter().find(|ty| ty.as_str() != Some("null")).and_then(Json::as_str);
        match ty {
            Some("integer") => return Json::from(1),
            Some("number") => return Json::from(0.5),
            Some("boolean") => return Json::from(true),
            Some("array") => return Json::from(vec![Json::from("x")]),
            Some("object") => return serde_json::json!({}),
            _ => return Json::from("x"),
        }
    }
    match property.get("type").and_then(Json::as_str) {
        Some("integer") => Json::from(1),
        Some("number") => Json::from(0.5),
        Some("boolean") => Json::from(true),
        Some("array") => Json::from(vec![Json::from("x")]),
        Some("object") => serde_json::json!({}),
        _ => Json::from("x"),
    }
}

#[test]
fn every_method_accepts_its_documented_params() {
    let contract = gossamer_plugin::contract::generate();
    let methods = contract["methods"].as_array().expect("methods array");
    assert_eq!(methods.len(), gossamer_plugin::rpc::methods().len());
    let first_source = gossamer::sources::research_sources().first().expect("catalogue").id;
    for method in gossamer_plugin::rpc::methods() {
        let entry = methods.iter().find(|m| m["name"] == method.name).expect("method in contract");
        assert_eq!(entry["params"]["type"], "object", "{}: {}", method.name, entry["params"]);
        let properties = entry["params"]["properties"].as_object().expect("properties");
        let mut sample = (method.defaults)();
        let absolute_pdf =
            if cfg!(windows) { Json::from("C:/example/paper.pdf") } else { Json::from("/example/paper.pdf") };
        for (field, hint) in method.hints {
            if method.name == "gossamer.research" && *field == "providers" {
                continue;
            }
            if let Some(property) = properties.get(*field) {
                if property["type"].as_str() == Some("array") || property.get("anyOf").is_some() {
                    sample[*field] = match *field {
                        "results" => Json::from(vec![Json::from("10.1234/example")]),
                        "files" => Json::from(vec![absolute_pdf.clone()]),
                        "urls" | "try_mirrors" | "seed_urls" => {
                            Json::from(vec![Json::from("https://example.org/a")])
                        }
                        _ => gossamer_plugin::contract::hint_sample(hint),
                    };
                }
            }
        }
        for field in method.required {
            let property = properties.get(*field).expect("required property");
            let value = if *field == "provider" && method.name == "gossamer.research" {
                Json::from(first_source)
            } else if matches!(*field, "url" | "source" | "root_url") {
                Json::from("https://example.org/a")
            } else if *field == "urls" {
                Json::from(vec![Json::from("https://example.org/a")])
            } else {
                sample_for(property)
            };
            sample[*field] = value;
        }
        match method.name {
            "gossamer.extract" => sample["url"] = Json::from("https://example.org/document.pdf"),
            "gossamer.cite" => sample["results"] = Json::from(vec![Json::from("10.1234/example")]),
            "gossamer.research" => {
                sample["query"] = Json::from("rust");
                sample["provider"] = Json::from(first_source);
            }
            _ => {}
        }
        (method.check)(sample.clone())
            .unwrap_or_else(|err| panic!("{}: {sample} rejected: {err}", method.name));
    }
}

#[test]
fn contract_library_is_taken_from_the_library() {
    let contract = gossamer_plugin::contract::generate();
    assert_eq!(contract["library"], gossamer::USER_AGENT);
    assert_ne!(contract["library"], "gossamer-web 0.14");
}

#[test]
fn local_files_are_split_from_web_addresses_and_named_as_the_caller_s_responsibility() {
    let contract = gossamer_plugin::contract::generate();
    let methods = contract["methods"].as_array().expect("methods");
    let find = |name: &str| methods.iter().find(|m| m["name"] == name).expect(name);
    let extract = find("gossamer.extract");
    let extract_props = extract["params"]["properties"].as_object().expect("extract properties");
    assert!(extract_props.contains_key("url"));
    assert!(extract_props.contains_key("file"));
    assert!(!extract_props.contains_key("source"));
    assert!(!extract_props.contains_key("store_dir"));
    let extract_file = extract_props["file"]["description"].as_str().expect("file description");
    assert!(extract_file.contains("responsible for the right to read this file"), "{extract_file}");
    assert!(extract["params"]["anyOf"].as_array().is_some_and(|items| items.len() == 2));

    let cite = find("gossamer.cite");
    let cite_props = cite["params"]["properties"].as_object().expect("cite properties");
    assert!(cite_props.contains_key("results"));
    assert!(cite_props.contains_key("files"));
    assert!(!cite_props.contains_key("from_pdf"));
    let cite_files = cite_props["files"]["description"].as_str().expect("files description");
    assert!(cite_files.contains("responsible for the right to read these files"), "{cite_files}");

    for (name, field) in [
        ("gossamer.inspect", "url"),
        ("gossamer.discover", "url"),
        ("gossamer.download", "source"),
        ("gossamer.download", "try_mirrors"),
        ("gossamer.crawl", "root_url"),
        ("gossamer.crawl", "seed_urls"),
    ] {
        let description = find(name)["params"]["properties"][field]["description"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}.{field} description"));
        assert!(description.contains("http(s)"), "{name}.{field}: {description}");
    }
}

#[test]
fn params_cannot_choose_the_plugin_folders_or_private_addresses() {
    for method in gossamer_plugin::rpc::methods() {
        let schema = gossamer_plugin::contract::params_schema(method).expect("schema");
        let properties = schema["properties"].as_object().expect("properties");
        for forbidden in [
            "cache_dir",
            "key_file",
            "keystore",
            "config_file",
            "config",
            "allow_private",
            "allow_private_addresses",
        ] {
            assert!(
                !properties.contains_key(forbidden),
                "{} exposes forbidden parameter {forbidden}",
                method.name
            );
        }
    }
}
