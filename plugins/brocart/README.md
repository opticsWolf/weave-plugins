<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/brand/brocart/brocart-lockup-dark.svg">
  <img src="../../assets/brand/brocart/brocart-lockup-light.svg" alt="Brocart" height="110">
</picture>

# Brocart (`opticswolf/brocart`)

[![Release](https://img.shields.io/github/v/release/opticsWolf/weave-plugins?filter=brocart-v*&label=release&labelColor=1A1330&color=1292A8)](https://github.com/opticsWolf/weave-plugins/releases?q=brocart-v)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-A440EA?labelColor=1A1330)](../../LICENSE)
[![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-1FB59A?labelColor=1A1330&logo=rust&logoColor=white)](../../Cargo.toml)
[![Plugin for Weave 0.3](https://img.shields.io/badge/plugin%20for-Weave%200.3-EE3F7F?labelColor=1A1330)](https://github.com/opticsWolf/Weave)
[![Needs Embroider 0.2](https://img.shields.io/badge/needs-Embroider%200.2-D92E6B?labelColor=1A1330)](../embroider)
[![CI](https://img.shields.io/github/actions/workflow/status/opticsWolf/weave-plugins/ci.yml?branch=main&label=ci&labelColor=1A1330)](https://github.com/opticsWolf/weave-plugins/actions/workflows/ci.yml)
[![Website](https://img.shields.io/badge/website-Brocart-1292A8?labelColor=1A1330)](https://opticswolf.github.io/weave-plugins/brocart/)

Brocart is the OKFgraph knowledge-graph plugin (D12, §10.8): package
`brocart-plugin`, binary `brocart`, plugin set version `0.1.2`, RPC namespace
`brocart.*`.

It owns one `okf serve`-equivalent OKFgraph server per open graph (database
write lock, discovery record, bearer token, leases and `--idle-exit` exactly
as `okf serve` runs them), configures every graph's text embedding lane over
the shared `opticswolf/embroider` HTTP host, and serves the Brocart node kinds
and RPC methods. Brocart links no ONNX Runtime: its dependency tree contains no
`ort`.

## Modes

| Mode | Started by | Behaviour |
|---|---|---|
| `brocart --weave-node` | Weave's plugin host (`mode = "service"`) | Speaks weave-node 2.0 on stdin/stdout (`hello` declares `{"okf-ops": "1"}`), binds a loopback HTTP host, publishes the shared discovery record, serves all seven node kinds and `brocart.*` RPC frames. |
| `brocart --listen <addr>` | standalone clients | Serves the same HTTP host and RPC table. Port 0 picks a free port and prints one JSON line: `{"url":"http://127.0.0.1:<port>","pid":<pid>}`. |

Discovery uses `plugin-common`'s shared record (`<state_dir>/brocart.json`,
`WEAVE_PLUGINS_STATE_DIR` overrides the directory). A standalone start on
port 0, or with `--reuse`, finds a healthy running Brocart (standalone or
service mode), prints its `{url, pid}` line and exits 0, so a second start
finds the first.

Options:

- `--listen <ADDR>`, `--host <HOST>`, `--port <PORT>` (standalone)
- `--reuse` (reuse a healthy running Brocart even with an explicit port)
- `--idle-exit <SECS>` / `--idle <SECS>` (per-graph idle exit, default 600;
  0 disables it)
- `-h/--help`, `-V/--version`

### HTTP routes

- `GET /health` — engine, crate/okfgraph/embroider versions, open graphs,
  loopback exposure and warning.
- `GET /graphs` — graphs this process currently serves.
- `POST /graphs/ensure` — open or create one graph:
  `{ "db_path": "...", "bundle_root": "...", "model_id": "...", "embedding_dim": 512 }`.
- `POST /rpc` — JSON-RPC 2.0 `{ "method": "brocart.*", "params": {...} }`.
- `POST /admin/shutdown` — graceful stop (loopback open; non-loopback needs
  the bearer token; refused under `--weave-node`).

Loopback binds serve loopback admin routes unauthenticated and refuse a
non-loopback `Host` header with HTTP 421 (DNS rebinding), like `okf serve`. A
non-loopback `--listen` requires `--token-stdin` and guards every route with
that bearer token.

## Per-graph servers

Each open graph has its own loopback `okfgraph::server::serve_with` owner on
an ephemeral port with OKFgraph's `<db>.lock`, `<db>.serve.json`,
`<db>.serve.token`, leases and idle exit. If another process (`okf serve`,
another Brocart) already owns the database, Brocart attaches through
OKFgraph's discovery instead of opening a second owner. The registry forgets
an owner that idle-exited or shut down and starts a fresh one on the next
use.

## Embeddings through embroider

Brocart finds a running embroider through the shared discovery record
(`<state_dir>/embroider.json`) or starts one (`BROCART_EMBROIDER` or the
installed `opticswolf/embroider` binary). For a graph's text model and width,
its default paired image model at the same width, and the configured rerank
model, it calls `POST /admin/load` once per lane to get scoped
`/views/<handle>/v1` endpoints (cached per host, model and width, refcounted
across open graphs and unloaded with `POST /admin/unload` when the last graph
releases its pin). A refused `/admin/load` (HTTP 400/404) disables that
optional image or rerank lane (`"none"` in the graph settings); transport,
auth (401) and server (5xx) failures fail graph open instead of being
swallowed. Each graph's settings are selected with OKFgraph's typed
`okfgraph::embed::http::{HttpBackend, HttpEndpoint}` API with `http-embed` (no
`embed`, no `vision`, no `ort`). If the host has no image or rerank model,
graph open still succeeds: that lane is disabled and the first call using it
returns OKFgraph's `CONFIG_INVALID` error naming the lane and model.

OKFgraph's Router embeds search queries, reranks concepts/chunks and encodes
images over those HTTP lanes, so Brocart passes the normal op parameters and
never supplies a `query_vector`. The graph's embedding-space pin still checks
the model and width embroider reports; a mismatch is refused, never
re-embedded silently.

## Node kinds

Declarations are `weave-declaration-2` JSON files in `declarations/`,
embedded with `include_str!` and finalized by the weave-node SDK.

| Kind | Purpose | Inputs | Outputs | Effects |
|---|---|---|---|---|
| `brocart.knowledge_graph` | Open or serve one graph | `roots`, `db_path`, `bundle_root`, `embedding_dim`, `model_id` | `knowledge` (`okf_graph`), `url` | reads/writes fs, net, moderate |
| `brocart.okf_query` | Ask one graph (hybrid/vector/keyword/graph) | `knowledge_graph`, `query` | `results`, `context_text`, `count` | reads fs, net, moderate |
| `brocart.okf_ingest` | Import files / store text as concepts | `knowledge_graph`, `sources`, `exec_in` | `ingested_count`, `job_report`, `knowledge_graph` | reads/writes fs, net, non-deterministic, expensive; detaches |
| `brocart.search` | Raw search over chunks/concepts/images | `knowledge_graph`, `query` | `hits`, `count` | reads fs, net, moderate |
| `brocart.concepts` | Read one concept or list a directory | `knowledge_graph`, `concept_id`, `directory_id` | `concept`, `concepts`, `count` | reads fs, net, cheap |
| `brocart.chunks` | Read one concept's stored chunks | `knowledge_graph`, `concept_id` | `chunks`, `count` | reads fs, net, cheap |
| `brocart.reembed` | Re-embed a graph through embroider | `knowledge_graph`, `exec_in` | `report`, `concepts`, `chunks` | reads/writes fs, net, non-deterministic, expensive; detaches |

Every kind's declaration carries `meta`, `ports`, `controls` (choice controls
use token values), per-kind `effects` and state API 2. Only
`brocart.reembed` and `brocart.okf_ingest` detach when the host offers a live
channel.

In `brocart.okf_query`, `hybrid` searches whole concepts by meaning and words,
`vector` searches text chunks by meaning only, `keyword` searches whole
concepts by words only without sending an embedding request, and `graph`
returns the best chunk and the concepts linked with its document.
`brocart.search` accepts `retrieval` (`hybrid`, `vector`, `keyword`) for chunks
and concepts, and reranks them with `rank = cross`; images support neither
`retrieval = vector`/`keyword` nor `rank = cross`.

`brocart.okf_ingest` imports Markdown and UTF-8 text files. It refuses PDF and
Office files (convert them to Markdown or text first), counts a file it could
not read as refused with the reason and a hint, and reports skipped pictures
and warnings in `job_report` and the status line. The `brocart.import` RPC
method passes OKFgraph's answer through unchanged: `import_file` fails with
`BAD_VALUE` for a file it cannot read or parse, and `import_files` lists
unreadable files in `failed`.

## RPC methods

`brocart.graphs`, `brocart.ensure`, `brocart.status`, `brocart.close`,
`brocart.op`, `brocart.search`, `brocart.ingest`, `brocart.import`,
`brocart.read`, `brocart.traverse`, `brocart.reembed`, `brocart.pin_info`,
`brocart.ping`. Graph controls (`db_path`, `bundle_root`, `model_id`,
`embedding_dim`) are accepted at the top level of each call; remaining
parameters are the OKFgraph op's own. `brocart.traverse` passes through
OKFgraph's `traverse`, so omitting `relationship` follows `CONTAINS` only
(pass `relationship: "LINKS_TO"` for linked concepts).

## Building and testing

Ladybug (`lbug`, the graph engine) links OpenSSL 3. On Linux install
`libssl-dev`; on macOS `brew install openssl@3`; on Windows install it with
vcpkg and set `OPENSSL_DIR` to the triplet directory (for example
`C:\vcpkg\installed\x64-windows-static-md-release`). Release archives link it
statically on Windows and macOS and use the system `libssl.so.3` on Linux.
`build.rs` exports the engine's symbols for its runtime-loaded extensions, and
`.cargo/config.toml` pins the prebuilt engine (`LBUG_VERSION`) to the `lbug`
crate; change both together.

```sh
cargo build -p brocart-plugin
cargo test -p brocart-plugin
cargo tree -p brocart-plugin -e normal   # no ort
```

Tests cover the standalone routes and RPC table, graph lifecycle
(ingest/search/read/import/re-embed) against a stub embroider, the embedding
seam (view caching and unload pins, no unscoped fallback, mismatched
refusal), discovery
second-start reuse, the weave-node 2.0 service (handshake, declarations,
every kind, detached re-embed, RPC frames, clean shutdown), and a no-ORT
dependency check. The live test against a locally built `embroider` is gated:

```sh
BROCART_LIVE_EMBROIDER=1 cargo test -p brocart-plugin --test live -- --nocapture
```

## Silk changes when the kinds move

Silk keeps `silk.okf_tools` and calls Brocart over `brocart.*` RPC. The
Brocart side of the move is in this plugin; on Silk's side the exact changes
are:

1. Delete `crates/silk-nodes/src/kinds/knowledge_graph.rs`,
   `okf_ingest.rs` and `okf_query.rs`, their declarations JSON, and their
   registry entries (`ENTRY` / `KIND` mappings) in the silk-nodes registry;
   drop any shared helper used only by those three kinds.
2. Keep `okf_tools.rs`, its declaration and its registry entry in Silk;
   route its operations through the `brocart.*` RPC namespace instead of
   calling OKFgraph in-process.
3. Add `requires = ["opticswolf/brocart >=0.1, <0.2"]` to Silk's
   `weave-plugin.toml` (and `calls = ["brocart"]` where Silk's control
   channel calls the namespace).
4. Replace `SilkKnowledgeGraphNode` (and the ingest/query node classes in
   any legacy class mapping) with the Brocart node kinds
   (`brocart.knowledge_graph`, `brocart.okf_ingest`, `brocart.okf_query`, plus
   the new search/concepts/chunks/reembed kinds as needed).
5. Keep `crates/silk-okf` as the client half only (attach/op client), with
   no graph-store ownership in Silk.
