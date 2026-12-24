// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Parity: every `craie.*` method answers exactly what `coderadar::api` does,
//! in both `craie serve --root` and `craie --weave-node` mode.

mod common;

use std::time::Duration;

use common::{assert_parity, cases, direct, open_direct, Fixture, NodeClient, ServeClient};
use serde_json::{json, Value as Json};

/// Compute the oracle answers, then drop the project so the subprocess is
/// the only owner of the root's engine.
fn oracle(fixture: &Fixture) -> Vec<(&'static str, Json, Result<Json, String>)> {
    let project = open_direct(&fixture.root());
    let answers = cases(&project, fixture.git)
        .into_iter()
        .map(|(method, params)| {
            let answer = direct(&project, method, &params);
            (method, params, answer)
        })
        .collect();
    drop(project);
    answers
}

#[test]
fn serve_mode_matches_coderadar_api() {
    let fixture = Fixture::new();
    let answers = oracle(&fixture);
    let mut client = ServeClient::start(&fixture.root(), &fixture.state_dir(), &[], &[]);
    for (method, params, expected) in &answers {
        let actual = client.call(method, params.clone());
        assert_parity("serve", method, params, expected, &actual);
    }
    // Meta methods and errors specific to the transport.
    assert_eq!(client.call("craie.ping", json!({})).unwrap()["pong"], true);
    let contract = client.call("craie.methods", json!({})).unwrap();
    assert_eq!(contract, craie::contract::generate());
    let unknown = client.call("craie.nope", json!({})).unwrap_err();
    assert_eq!(unknown["code"], craie::rpc::METHOD_NOT_FOUND);
    let bad = client.call("craie.search", json!({"query": 5})).unwrap_err();
    assert_eq!(bad["code"], craie::rpc::INVALID_PARAMS, "{bad}");
    let projects = client.call("craie.projects", json!({})).unwrap();
    assert_eq!(projects["projects"].as_array().map(Vec::len), Some(1), "{projects}");
    // Reindex reports progress as notifications in serve mode.
    client.progress.clear();
    client.call("craie.reindex", json!({})).unwrap();
    assert!(!client.progress.is_empty(), "craie.reindex sent no craie.progress notifications");
    let id = client.request("shutdown", json!(null));
    client.wait(id, Duration::from_secs(30)).unwrap();
    assert!(client.finish().success());
}

#[test]
fn service_mode_matches_coderadar_api() {
    let fixture = Fixture::new();
    let answers = oracle(&fixture);
    let root = fixture.root_text();
    let mut client = NodeClient::start(&fixture.state_dir(), &[]);
    assert_eq!(client.hello["contracts"]["craie-rpc"], "1", "{}", client.hello);
    for (method, params, expected) in &answers {
        let mut rooted = params.clone();
        rooted["root"] = json!(root);
        let actual = client.rpc(method, rooted);
        assert_parity("weave-node", method, params, expected, &actual);
    }
    let missing = client.rpc("craie.status", json!({})).unwrap_err();
    assert_eq!(missing["code"], craie::rpc::INVALID_PARAMS, "{missing}");
    assert!(client.finish().success());
}

#[test]
fn service_mode_computes_node_kinds() {
    let fixture = Fixture::new();
    let root = fixture.root_text();
    let project = open_direct(&fixture.root());
    let expected = direct(&project, "craie.search", &json!({"query": "helper"})).unwrap();
    drop(project);

    let mut client = NodeClient::start(&fixture.state_dir(), &[]);
    let declarations = client.describe();
    let kinds: Vec<&str> = declarations.iter().filter_map(|d| d["kind"].as_str()).collect();
    assert_eq!(kinds.len(), craie::kinds::KINDS.len(), "{kinds:?}");
    for kind in craie::kinds::KINDS {
        assert!(kinds.contains(&kind), "{kind} not described");
    }

    let mut progress = Vec::new();
    let outputs = client
        .compute("craie.search", 1, json!({"root": root, "query": "helper"}), &mut progress)
        .expect("craie.search computes");
    assert_eq!(common::normalize(&outputs["rows"]), common::normalize(&expected), "{outputs:?}");
    assert_eq!(outputs["count"], json!(expected.as_array().map(Vec::len).unwrap_or(0)));

    // Without a root the node reports an empty result instead of failing.
    let outputs =
        client.compute("craie.dead_code", 2, json!({}), &mut progress).expect("no root is not an error");
    assert_eq!(outputs["count"], json!(0), "{outputs:?}");
    assert!(client.finish().success());
}
