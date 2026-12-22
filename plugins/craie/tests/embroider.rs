// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Optional embeddings: with an embroider host Craie's semantic lanes reach
//! it over HTTP; without one keyword search still works and the semantic
//! lanes answer with an error instead of failing the process.

mod common;

use std::sync::atomic::Ordering;

use common::{Fixture, ServeClient, StubEmbroider};
use serde_json::json;

#[test]
fn embroider_url_enables_http_embeddings() {
    let fixture = Fixture::new();
    let stub = StubEmbroider::start();
    let mut client =
        ServeClient::start(&fixture.root(), &fixture.state_dir(), &[], &[("CRAIE_EMBROIDER_URL", &stub.url)]);
    client.call("craie.status", json!({})).expect("status works");
    let projects = client.call("craie.projects", json!({})).unwrap();
    let endpoint = projects["projects"][0]["embedding_endpoint"].as_str().unwrap_or_default().to_string();
    assert_eq!(endpoint, format!("{}/v1", stub.url), "{projects}");

    // Storing vectors needs a live OKFgraph owner (CodeRadar's rule), so
    // compute_embeddings may answer with an error here; either way the
    // semantic lanes must embed through the stub.
    let _ = client.call("craie.compute_embeddings", json!({}));
    let semantic = client.call("craie.search", json!({"query": "add one to a number", "mode": "semantic"}));
    let hybrid = client.call("craie.search", json!({"query": "add one to a number", "mode": "hybrid"}));
    assert!(
        stub.embed_requests.load(Ordering::SeqCst) >= 1,
        "no request reached the stub (semantic: {semantic:?}, hybrid: {hybrid:?})"
    );
    assert!(stub.embedded_texts.load(Ordering::SeqCst) >= 1);
    assert_eq!(client.call("craie.ping", json!({})).unwrap()["pong"], true);
    // The project's own config file is left alone.
    assert!(!fixture.root().join(".coderadar.toml").exists());
    drop(client);
}

#[test]
fn discovery_record_enables_http_embeddings() {
    let fixture = Fixture::new();
    let state = fixture.state_dir();
    let stub = StubEmbroider::start();
    stub.publish_discovery(&state);
    // An empty CRAIE_EMBROIDER_URL defers to discovery.
    let mut client = ServeClient::start(&fixture.root(), &state, &[], &[("CRAIE_EMBROIDER_URL", "")]);
    let projects = {
        client.call("craie.status", json!({})).expect("status works");
        client.call("craie.projects", json!({})).unwrap()
    };
    assert_eq!(
        projects["projects"][0]["embedding_endpoint"],
        json!(format!("{}/v1", stub.url)),
        "{projects}"
    );
    drop(client);
}

#[test]
fn craie_works_without_embroider() {
    let fixture = Fixture::new();
    let mut client = ServeClient::start(&fixture.root(), &fixture.state_dir(), &[], &[]);
    let rows = client.call("craie.search", json!({"query": "helper"})).expect("keyword search");
    assert!(rows.as_array().is_some_and(|rows| !rows.is_empty()), "{rows}");
    let projects = client.call("craie.projects", json!({})).unwrap();
    assert!(projects["projects"][0]["embedding_endpoint"].is_null(), "{projects}");
    // Semantic search without an embedder: a reply (error or empty), never a crash.
    let _ = client.call("craie.search", json!({"query": "add one", "mode": "semantic"}));
    assert_eq!(
        client.call("craie.ping", json!({})).unwrap()["pong"],
        true,
        "craie died after a semantic call"
    );
    assert!(client.finish().success());
}
