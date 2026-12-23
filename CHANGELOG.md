# Changelog

Release notes for the weave-plugins set. Versions follow the per-plugin tags
described in `RELEASING.md`.

## Unreleased

### Craie

- Updated CodeRadar from 0.19.0 to 0.20.1. The nodes and `craie.*` methods are
  unchanged. If you turn on language servers, CodeRadar now also supports
  C and C++, and finds definitions on Windows when the project path
  uses short folder names.

## 2026-12-23 — Craie 0.1.1

### Craie 0.1.1 — `craie-v0.1.1`

- Loads in Weave. Weave refused Craie 0.1.0 (WL111) because the Craie Project
  node had a display and an output both named `status`. The display is now
  named `message`; the `status` output is unchanged.

## 2026-12-23 — Brocart 0.1.2

### Brocart 0.1.2 — `brocart-v0.1.2`

- Supersedes `brocart-v0.1.0` and `brocart-v0.1.1`, which have no release
  archives; both tags stay at their original commits.
- Exports the graph engine's symbols from the `brocart` binary, so Ladybug's
  `vector` and `fts` extensions load on Linux and macOS. Before this every
  graph open failed there with an undefined-symbol error.
- Pins the prebuilt Ladybug engine to the `lbug` crate version (0.23.1)
  instead of downloading the latest release. Earlier builds could link engine
  0.24.0, which upgrades a graph to storage version 55; the pinned engine
  cannot open such a graph.
- CI and release builds provide OpenSSL on Windows and macOS and link it
  statically there.
- Keeps one key per graph when its path runs through a symlink or a Windows
  short name. A graph created through such a path could not be closed or
  found again by the same path.
- Installs Ladybug's extensions one process at a time. On a new Windows
  machine, several Brocart processes starting together could fail with "not
  within the allowed list of files to be removed".
- Windows CI and release builds fetch the prebuilt Ladybug engine directly;
  its own downloader fails on the current runner image.

## 2026-12-22 — M8 release

Version pairing: Weave 0.3.0, OKFgraph 0.21.3, `weave-plugin 1.3`, with
`craie` 0.1.0, `embroider` 0.2.0, `bobine` 0.2.0 and `brocart` 0.1.0.
The workspace pins `weave-node` to Weave tag `v0.3.0` and `okfgraph` to
OKFgraph tag `v0.21.3`. Brocart 0.1.1 is a follow-up patch released the same
day.

### Craie 0.1.0 — `craie-v0.1.0`

- First release of Craie, CodeRadar's code intelligence as a `weave-node 2.0`
  service (`craie --weave-node`) and a standalone host (`craie serve --root
  <repo>`).
- Serves the `craie.*` node kinds and RPC namespace, including project,
  search, explore, callers, affected, smells, dead code, clones, cycles,
  coupling, annotations and history.
- Adds the code-database lease lifecycle and tracks reindex workers, serializes
  eviction teardown, writes overlays atomically and accepts `::1` loopback for
  embroider discovery.
- Polishes contract schemas, declarations, error prefix and tests.

### Embroider 0.2.0 — `embroider-v0.2.0`

- Shared ONNX inference host (`embroider --weave-node` or `embroider --listen
  <addr>`): model registry and HTTP embeddings, rerank and image embeddings.
- Supports base64 request payloads on the embeddings routes and hardens the
  Windows service stdio, shutdown joins and DNS resolution.

### Bobine 0.2.0 — `bobine-v0.2.0`

- PDF and document conversion plugin (`bobine-plugin`) with the converter HTTP
  host, route and service loop; requires `opticswolf/embroider >=0.2, <0.3` for
  the ONNX Runtime and embeddings lanes.
- Completes the D4 declaration docs, effects, aliases and example, and reuses
  shared discovery with bobine's own engine version.
- Polishes contract schemas, declarations, error prefix and tests.

### Brocart 0.1.1 — `brocart-v0.1.1`

- Updates the Brocart route tests to expect HTTP 500 for upstream embroider
  and graph-start failures from `/graphs/ensure` (invalid request parameters
  remain HTTP 400), matching the L22 error mapping.
- Serializes every unit test that touches the shared process-global embedding
  host/view cache and resets that cache per test, fixing the parallel
  unit-test flake.
- Supersedes `brocart-v0.1.0`; the `brocart-v0.1.0` tag stays at its original
  commit.

### Brocart 0.1.0 — `brocart-v0.1.0`

- First release of Brocart, the OKFgraph knowledge-graph plugin
  (`brocart-plugin`, binary `brocart`) built on OKFgraph 0.21.3.
- Owns one `okf serve`-equivalent server per open graph (locks, leases,
  discovery and `--idle-exit`) and serves the `brocart.*` node kinds and RPC
  methods.
- Configures each graph's text, image and rerank lanes through OKFgraph's
  `http-embed` API over embroider's HTTP wire, and links no ONNX Runtime.
