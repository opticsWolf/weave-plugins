//! Standalone HTTP host and `brocart.*` RPC tests: routes, loopback guard,
//! discovery, graph lifecycle, ingest/search/read/import/re-embed through the
//! stub embroider host, and the embedding seam.

mod harness;

use harness::{db_path, Host, StubEmbroider};
use serde_json::{json, Value as Json};

#[test]
fn standalone_health_discovery_loopback_guard_and_clean_shutdown() {
    let mut host = Host::start(&["--listen", "127.0.0.1:0", "--idle-exit", "0"]);

    let health = host.get("/health").json();
    assert_eq!(health["ok"], true, "{health}");
    assert_eq!(health["engine"], "brocart", "{health}");
    assert_eq!(health["crate_version"], env!("CARGO_PKG_VERSION"), "{health}");
    assert_eq!(health["okfgraph_version"], "0.21.5", "{health}");
    assert_eq!(health["exposed"], false, "{health}");
    assert_eq!(health["graphs"], json!([]), "{health}");

    let record = host.discovery().expect("brocart discovery record");
    assert_eq!(record["pid"], host.pid, "{record}");
    assert_eq!(record["url"], host.url, "{record}");
    assert_eq!(record["version"], env!("CARGO_PKG_VERSION"), "{record}");
    assert_eq!(record["engine_version"], "0.21.5", "{record}");

    let graphs = host.get("/graphs").json();
    assert_eq!(graphs["graphs"], json!([]), "{graphs}");

    // DNS rebinding: a non-loopback Host is refused.
    let answer = harness::http_request(&host.address(), "attacker.example", "GET", "/health", None)
        .expect("GET as attacker");
    assert_eq!(answer.status, 421, "{}", answer.body);
    assert_eq!(answer.json()["error"]["type"], "host_refused");

    let rpc = host.rpc("brocart.ping", json!({}));
    assert_eq!(rpc["pong"], true, "{rpc}");

    let unknown = host.rpc_answer("brocart.nope", json!({}));
    assert_eq!(unknown["error"]["code"], -32601, "{unknown}");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
    assert!(!host.discovery_path().exists(), "discovery is removed on a clean exit");
}

#[test]
fn graph_lifecycle_ingest_search_views_and_reembed_use_stub_embroider() {
    let stub = StubEmbroider::start();
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);

    let handle = host.post(
        "/graphs/ensure",
        &json!({
            "db_path": db,
            "model_id": "google/embeddinggemma-2",
            "embedding_dim": 512,
        })
        .to_string(),
    );
    assert_eq!(handle.status, 200, "{}", handle.body);
    let handle = handle.json();
    assert_eq!(handle["db_path"], Json::String(db.clone()), "{handle}");
    assert!(handle["url"].as_str().unwrap().starts_with("http://127.0.0.1:"), "{handle}");
    assert_eq!(handle["model_id"], "google/embeddinggemma-2", "{handle}");
    assert_eq!(handle["embedding_dim"], 512, "{handle}");
    assert_eq!(handle["lane"], "B", "{handle}");
    assert_eq!(stub.admin_loads(), 3, "one /admin/load per lane: text, image, rerank");
    assert_eq!(stub.loaded(), Some(("google/embeddinggemma-2".to_string(), 512)));

    let graphs = host.rpc("brocart.graphs", json!({}));
    assert_eq!(graphs.as_array().map(Vec::len), Some(1), "{graphs}");

    let health = host.get("/health").json();
    assert_eq!(health["graphs"].as_array().map(Vec::len), Some(1), "{health}");

    // Ingest raw text as a thought concept.
    let ingest = host.rpc(
        "brocart.ingest",
        json!({
            "db_path": db,
            "kind": "thoughts",
            "thoughts": "The blue whale is the largest animal on Earth and lives in the ocean.",
            "title": "Blue Whale",
            "topic": "animals",
            "tags": "sea,whale",
        }),
    );
    let concept_id = ingest["concept_id"].as_str().expect("concept_id").to_string();
    assert!(concept_id.starts_with("thoughts/animals/"), "{ingest}");
    assert!(ingest["chunk_count"].as_i64().unwrap_or(0) >= 1, "{ingest}");
    assert!(stub.embed_requests() >= 1, "ingest embedded through embroider");

    // Second graph at the same model and width shares the cached view.
    let dir2 = tempfile::tempdir().expect("tempdir2");
    let db2 = db_path(&dir2);
    let handle2 = host.post("/graphs/ensure", &json!({"db_path": db2}).to_string()).json();
    assert_eq!(handle2["db_path"], Json::String(db2.clone()), "{handle2}");
    assert_eq!(stub.admin_loads(), 3, "the scoped view endpoints are cached");

    // Search chunks by vector through the graph owner.
    let search = host.rpc(
        "brocart.search",
        json!({
            "db_path": db,
            "query": "blue whale largest animal ocean",
            "target": "chunks",
            "rank": "none",
            "limit": 5,
        }),
    );
    let hits = search.as_array().expect("search hits");
    assert!(!hits.is_empty(), "search returned hits: {search}");
    let hit_text = hits.iter().map(|hit| hit.to_string()).collect::<Vec<_>>().join(" ");
    assert!(hit_text.to_lowercase().contains("blue whale"), "{search}");

    // Concept and chunk views.
    let concept =
        host.rpc("brocart.read", json!({"db_path": db, "concept_id": concept_id, "include": "body"}));
    assert_eq!(concept["title"], "Blue Whale", "{concept}");

    let chunks =
        host.rpc("brocart.read", json!({"db_path": db, "concept_id": concept_id, "include": "chunks"}));
    let chunk_rows = chunks.as_array().expect("chunk rows");
    assert!(!chunk_rows.is_empty(), "{chunks}");
    assert!(chunk_rows[0]["chunk_text"].as_str().is_some(), "{chunks}");

    let listed = host.rpc("brocart.op", json!({"db_path": db, "op": "list_directory", "params": {}}));
    assert!(listed.as_array().is_some(), "{listed}");

    let pin = host.rpc("brocart.pin_info", json!({"db_path": db}));
    assert!(pin.is_object(), "{pin}");

    // Re-embed dry run reports what would be rewritten.
    let reembed = host.rpc("brocart.reembed", json!({"db_path": db, "dry_run": true, "images": "strict"}));
    assert_eq!(reembed["dry_run"], true, "{reembed}");
    assert!(reembed["concepts"].as_i64().unwrap_or(0) >= 1, "{reembed}");
    assert!(reembed["chunks"].as_i64().unwrap_or(0) >= 1, "{reembed}");

    let status = host.rpc("brocart.status", json!({"db_path": db}));
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["graph"]["db_path"], Json::String(db.clone()), "{status}");
    assert!(status["health"]["contract"].as_str().unwrap_or("").starts_with("okf-ops/"), "{status}");

    let closed = host.rpc("brocart.close", json!({"db_path": db}));
    assert_eq!(closed["closed"], Json::String(db.clone()), "{closed}");
    let graphs = host.rpc("brocart.graphs", json!({}));
    assert_eq!(graphs.as_array().map(Vec::len), Some(1), "the second graph is still open: {graphs}");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn file_import_and_traverse_work_through_rpc() {
    let stub = StubEmbroider::start();
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);
    host.post("/graphs/ensure", &json!({"db_path": db}).to_string());

    let source = dir.path().join("note.md");
    std::fs::write(
        &source,
        "---\ntitle: Tidal Pools\ndescription: Small pools left by the tide\n---\n\n# Tidal Pools\n\nTidal pools hold starfish and sea anemones.\n",
    )
    .expect("write markdown");

    let imported = host.rpc("brocart.import", json!({"db_path": db, "file_path": source.to_string_lossy()}));
    let concept_id = imported["concept_id"].as_str().expect("imported concept_id").to_string();
    assert!(!concept_id.is_empty(), "{imported}");

    let concept = host.rpc("brocart.read", json!({"db_path": db, "concept_id": concept_id}));
    assert_eq!(concept["title"], "Tidal Pools", "{concept}");

    let traversed = host.rpc("brocart.traverse", json!({"db_path": db, "start_id": concept_id, "depth": 1}));
    assert!(traversed.is_array(), "{traversed}");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn a_refused_admin_load_fails_graph_open_without_an_unscoped_fallback() {
    let stub = StubEmbroider::start_with("google/embeddinggemma-2", 512, true);
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);

    let handle = host.post("/graphs/ensure", &json!({"db_path": db}).to_string());
    assert_eq!(handle.status, 500, "{}", handle.body);
    let error = handle.json()["error"].as_str().unwrap_or_default().to_string();
    assert!(error.contains("embroider"), "{error}");
    assert!(error.contains("admin/load"), "{error}");
    assert_eq!(stub.admin_loads(), 1, "admin/load was attempted once");
    assert_eq!(stub.models_requests(), 0, "no unscoped /v1/models fallback is probed");
    assert!(host.rpc("brocart.graphs", json!({})).as_array().is_some_and(Vec::is_empty));

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn mismatched_embroider_view_is_refused_with_a_clear_message() {
    let stub = StubEmbroider::start_with("other/model", 512, true);
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);

    let answer = host.post(
        "/graphs/ensure",
        &json!({"db_path": db, "model_id": "google/embeddinggemma-2", "embedding_dim": 512}).to_string(),
    );
    assert_eq!(answer.status, 500, "{}", answer.body);
    let error = answer.json()["error"].as_str().expect("error text").to_string();
    assert!(error.contains("embroider"), "{error}");
    assert!(error.contains("google/embeddinggemma-2"), "{error}");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

fn tiny_png_bytes() -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.extend_from_slice(&[1, 2, 3, 4]);
    bytes
}

#[test]
fn search_without_query_vector_and_rerank_use_http_lanes() {
    let stub = StubEmbroider::start();
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);
    let handle = host.post("/graphs/ensure", &json!({"db_path": db}).to_string());
    assert_eq!(handle.status, 200, "{}", handle.body);

    let alpha = host.rpc(
        "brocart.ingest",
        json!({
            "db_path": db, "kind": "thoughts",
            "thoughts": "alpha alpha alpha retrieval notes about alpha",
            "title": "Alpha", "topic": "rerank",
        }),
    );
    let beta = host.rpc(
        "brocart.ingest",
        json!({
            "db_path": db, "kind": "thoughts",
            "thoughts": "beta beta beta retrieval notes about beta",
            "title": "Beta", "topic": "rerank",
        }),
    );
    assert!(alpha["concept_id"].as_str().is_some(), "{alpha}");
    assert!(beta["concept_id"].as_str().is_some(), "{beta}");

    let before_embed = stub.embed_requests();
    let search = host.rpc(
        "brocart.search",
        json!({
            "db_path": db, "query": "alpha retrieval notes", "target": "concepts",
            "rank": "none", "limit": 5,
        }),
    );
    assert!(search.as_array().is_some_and(|rows| !rows.is_empty()), "{search}");
    assert!(
        stub.embed_requests() > before_embed,
        "search embedded its query over HTTP without a query_vector"
    );

    let rerank_before = stub.rerank_requests();
    let reranked = host.rpc(
        "brocart.search",
        json!({
            "db_path": db, "query": "alpha retrieval notes", "target": "concepts",
            "rank": "cross", "limit": 5,
        }),
    );
    let rows = reranked.as_array().expect("concept rows");
    assert!(!rows.is_empty(), "{reranked}");
    assert_eq!(rows[0]["title"], "Beta", "the HTTP reranker reorders the rows: {reranked}");
    assert_eq!(rows[0]["cross_score"], 0.9, "{reranked}");
    assert_eq!(stub.rerank_requests(), rerank_before + 1, "one HTTP rerank request");
    let bodies = stub.rerank_bodies();
    assert_eq!(bodies.last().unwrap()["model"], "cross-encoder/mmarco-mMiniLMv2-L12-H384-v1", "{bodies:?}");

    let chunk_before = stub.rerank_requests();
    let chunks = host.rpc(
        "brocart.search",
        json!({
            "db_path": db, "query": "alpha retrieval notes", "target": "chunks",
            "rerank": true, "limit": 5,
        }),
    );
    let chunk_rows = chunks.as_array().expect("chunk rows");
    assert!(!chunk_rows.is_empty(), "{chunks}");
    assert!(chunk_rows.iter().all(|row| row.get("cross_score").is_some()), "{chunks}");
    assert!(stub.rerank_requests() > chunk_before, "chunk rerank used the HTTP reranker");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn image_ingest_embeds_through_the_embroider_vision_lane() {
    let stub = StubEmbroider::start();
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);
    let bundle = dir.path().join("bundle");
    std::fs::create_dir_all(&bundle).expect("bundle");
    let handle = host
        .post("/graphs/ensure", &json!({"db_path": db, "bundle_root": bundle.to_string_lossy()}).to_string());
    assert_eq!(handle.status, 200, "{}", handle.body);

    let image = dir.path().join("chart.png");
    std::fs::write(&image, tiny_png_bytes()).expect("write image");
    let before = stub.image_requests();
    let ingested = host.rpc(
        "brocart.op",
        json!({
            "db_path": db, "bundle_root": bundle.to_string_lossy(), "op": "ingest",
            "params": {
                "kind": "image", "image_path": image.to_string_lossy(),
                "mode": "omni", "caption": "a sales chart", "concept_id": "images/chart",
            },
        }),
    );
    assert!(ingested.get("id").is_some() || ingested.get("concept_id").is_some(), "{ingested}");
    assert_eq!(stub.image_requests(), before + 1, "the image lane posted once over HTTP");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn missing_image_and_rerank_models_fail_per_call_not_at_graph_open() {
    let stub = StubEmbroider::start_text_only();
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);
    let bundle = dir.path().join("bundle");
    std::fs::create_dir_all(&bundle).expect("bundle");
    let handle = host
        .post("/graphs/ensure", &json!({"db_path": db, "bundle_root": bundle.to_string_lossy()}).to_string());
    assert_eq!(handle.status, 200, "graph open succeeds with only the text model: {}", handle.body);
    assert_eq!(stub.loaded(), Some(("google/embeddinggemma-2".to_string(), 512)));

    let alpha = host.rpc(
        "brocart.ingest",
        json!({
            "db_path": db, "bundle_root": bundle.to_string_lossy(), "kind": "thoughts",
            "thoughts": "alpha retrieval notes", "title": "Alpha", "topic": "missing",
        }),
    );
    assert!(alpha["concept_id"].as_str().is_some(), "{alpha}");

    let rerank = host.rpc_answer(
        "brocart.search",
        json!({
            "db_path": db, "bundle_root": bundle.to_string_lossy(), "query": "alpha",
            "target": "concepts", "rank": "cross", "limit": 5,
        }),
    );
    let error = rerank["error"]["message"].as_str().unwrap_or_default();
    assert!(error.contains("CONFIG_INVALID"), "{rerank}");
    assert!(error.contains("rerank"), "{rerank}");
    assert!(error.contains("cross-encoder/mmarco-mMiniLMv2-L12-H384-v1"), "{rerank}");

    let image = dir.path().join("chart.png");
    std::fs::write(&image, tiny_png_bytes()).expect("write image");
    let image_error = host.rpc_answer(
        "brocart.op",
        json!({
            "db_path": db, "bundle_root": bundle.to_string_lossy(), "op": "ingest",
            "params": {
                "kind": "image", "image_path": image.to_string_lossy(),
                "mode": "omni", "caption": "a sales chart", "concept_id": "images/chart",
            },
        }),
    );
    let error = image_error["error"]["message"].as_str().unwrap_or_default();
    assert!(error.contains("CONFIG_INVALID"), "{image_error}");
    assert!(error.contains("image"), "{image_error}");
    assert!(error.contains("google/embeddinggemma-2-vision"), "{image_error}");
    assert_eq!(stub.admin_loads(), 3, "text and both refused optional lanes were attempted");
    assert_eq!(stub.models_requests(), 0, "no unscoped /v1/models fallback is probed");
    assert_eq!(stub.image_requests(), 0, "missing image model never reached the image POST");
    assert_eq!(stub.rerank_requests(), 0, "missing rerank model never reached the rerank POST");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn malformed_requests_and_bad_params_are_refused() {
    let stub = StubEmbroider::start();
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);

    let answer = host.post("/graphs/ensure", &json!({}).to_string());
    assert_eq!(answer.status, 400, "{}", answer.body);

    let answer = host.post("/rpc", "not json");
    assert_eq!(answer.status, 400, "{}", answer.body);

    let answer = host.post("/rpc", &json!({"id": 1, "params": {}}).to_string());
    let body = answer.json();
    assert_eq!(body["error"]["code"], -32600, "{body}");

    let answer = host.rpc_answer("brocart.ensure", json!({}));
    assert_eq!(answer["error"]["code"], -32602, "{answer}");

    let answer = host.rpc_answer("brocart.search", json!({"db_path": db, "query": "x", "target": "bogus"}));
    assert!(answer.get("error").is_some(), "{answer}");

    // Graph controls are validated strictly against the ladder.
    let bad_ensure = host.post("/graphs/ensure", &json!({"db_path": db, "embedding_dim": 17}).to_string());
    assert_eq!(bad_ensure.status, 400, "{}", bad_ensure.body);
    assert!(bad_ensure.json()["error"].as_str().unwrap_or_default().contains("embedding_dim"));
    let bad_rpc = host.rpc_answer("brocart.ensure", json!({"db_path": db, "embedding_dim": 17}));
    assert_eq!(bad_rpc["error"]["code"], -32602, "{bad_rpc}");
    let bad_op = host.rpc_answer(
        "brocart.op",
        json!({"db_path": db, "embedding_dim": 17, "op": "list_directory", "params": {}}),
    );
    assert_eq!(bad_op["error"]["code"], -32602, "{bad_op}");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn optional_lane_server_errors_fail_graph_open_instead_of_being_disabled() {
    let stub = StubEmbroider::start_text_only_with_status(500);
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);

    let answer = host.post("/graphs/ensure", &json!({"db_path": db}).to_string());
    assert_eq!(answer.status, 500, "{}", answer.body);
    let error = answer.json()["error"].as_str().unwrap_or_default().to_string();
    assert!(error.contains("image lane"), "{error}");
    assert!(error.contains("500"), "{error}");
    assert_eq!(stub.models_requests(), 0, "no unscoped fallback");
    assert!(host.rpc("brocart.graphs", json!({})).as_array().is_some_and(Vec::is_empty));
    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));

    // Transport/auth failures on the text view fail open as well.
    let refused = StubEmbroider::start_failing_admin(503);
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &refused);
    let dir = tempfile::tempdir().expect("tempdir");
    let db = db_path(&dir);
    let answer = host.post("/graphs/ensure", &json!({"db_path": db}).to_string());
    assert_eq!(answer.status, 500, "{}", answer.body);
    assert!(answer.json()["error"].as_str().unwrap_or_default().contains("503"), "{}", answer.body);

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn closing_every_graph_unloads_shared_embroider_views_once() {
    let stub = StubEmbroider::start();
    let mut host = Host::start_with_embroider(&["--listen", "127.0.0.1:0", "--idle-exit", "0"], &stub);
    let dir1 = tempfile::tempdir().expect("tempdir1");
    let dir2 = tempfile::tempdir().expect("tempdir2");
    let db1 = db_path(&dir1);
    let db2 = db_path(&dir2);

    let first = host.post("/graphs/ensure", &json!({"db_path": db1}).to_string());
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(stub.admin_loads(), 3, "text, image and rerank lanes load once");
    assert_eq!(stub.admin_unloads(), 0);

    let second = host.post("/graphs/ensure", &json!({"db_path": db2}).to_string());
    assert_eq!(second.status, 200, "{}", second.body);
    assert_eq!(stub.admin_loads(), 3, "the second graph refcounts the cached views");
    assert_eq!(stub.admin_unloads(), 0);

    // Close by the raw temp path: it may be an alias of the canonical one.
    let raw1 = dir1.path().join("graph.db").to_string_lossy().into_owned();
    let closed = host.rpc("brocart.close", json!({"db_path": raw1}));
    assert_eq!(closed["ok"], true, "{closed}");
    assert_eq!(stub.admin_unloads(), 0, "the second graph still holds the views");

    let closed = host.rpc("brocart.close", json!({"db_path": db2}));
    assert_eq!(closed["ok"], true, "{closed}");
    assert_eq!(stub.admin_unloads(), 3, "the last release unloads each view");

    // Reopening after unload loads fresh views.
    let third = host.post("/graphs/ensure", &json!({"db_path": db1}).to_string());
    assert_eq!(third.status, 200, "{}", third.body);
    assert_eq!(stub.admin_loads(), 6, "reopen loaded fresh views");

    let status = host.shutdown().expect("clean shutdown");
    assert_eq!(status.code(), Some(0));
    assert_eq!(stub.admin_unloads(), 6, "shutdown_all releases the last graph's pins");
}
