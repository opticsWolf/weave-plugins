// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The manifest's declared secrets stay in step with the library catalogue.

use std::collections::BTreeSet;

use gossamer::sources::research_sources;

#[test]
fn manifest_secrets_list_exactly_the_catalogue_keys() {
    let text = include_str!("../weave-plugin.toml");
    let manifest: toml::Value = toml::from_str(text).expect("valid manifest toml");
    let secrets = manifest
        .get("capabilities")
        .and_then(|value| value.get("secrets"))
        .and_then(toml::Value::as_array)
        .expect("capabilities.secrets list");
    let listed: Vec<&str> =
        secrets.iter().map(|value| value.as_str().expect("secret name is a string")).collect();

    let mut expected: Vec<&str> = Vec::new();
    for source in research_sources() {
        for key in source.key_names.iter().chain(source.optional_keys.iter()) {
            if !expected.contains(key) {
                expected.push(key);
            }
        }
    }

    let listed_set: BTreeSet<&str> = listed.iter().copied().collect();
    let expected_set: BTreeSet<&str> = expected.iter().copied().collect();
    assert_eq!(listed.len(), listed_set.len(), "manifest secrets has duplicates: {listed:?}");
    assert_eq!(listed_set, expected_set, "manifest secrets differ from the catalogue keys");
    assert!(!listed_set.contains("*"), "secrets must name exact keys, not a wildcard");
    assert_eq!(listed.len(), 15, "the catalogue's unique required and optional keys");
}
