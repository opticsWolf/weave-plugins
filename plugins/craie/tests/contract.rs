// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! The committed `contract/craie-rpc-1.json` is generated from the types.
//! Regenerate with `CRAIE_BLESS=1 cargo test -p craie --test contract`.

use std::path::Path;

#[test]
fn committed_contract_matches_the_types() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(craie::contract::CONTRACT_PATH);
    let rendered = craie::contract::render();
    if std::env::var_os("CRAIE_BLESS").is_some() {
        std::fs::write(&path, &rendered).expect("write contract");
        return;
    }
    let committed = std::fs::read_to_string(&path).expect("contract file exists").replace("\r\n", "\n");
    assert!(
        committed == rendered,
        "{} is stale; regenerate with CRAIE_BLESS=1 cargo test -p craie --test contract",
        path.display()
    );
}

#[test]
fn every_method_accepts_its_documented_params() {
    let contract = craie::contract::generate();
    let methods = contract["methods"].as_array().expect("methods array");
    assert_eq!(methods.len(), craie::rpc::methods().len());
    for method in craie::rpc::methods() {
        let entry = methods.iter().find(|m| m["name"] == method.name).expect("method in contract");
        assert!(entry["params"]["type"] == "object", "{}: {}", method.name, entry["params"]);
        // Defaults, with every hinted field set to a sample of its hint.
        let mut sample = (method.defaults)();
        for (field, hint) in method.hints {
            sample[*field] = craie::contract::hint_sample(hint);
        }
        (method.check)(sample.clone())
            .unwrap_or_else(|err| panic!("{}: {sample} rejected: {err}", method.name));
        (method.check)((method.defaults)())
            .unwrap_or_else(|err| panic!("{}: defaults rejected: {err}", method.name));
    }
}
