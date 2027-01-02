<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/weave-plugins/weave-plugins-lockup-dark.svg">
  <img src="assets/brand/weave-plugins/weave-plugins-lockup-light.svg" alt="Weave plugins" height="120">
</picture>

# weave-plugins

[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-A440EA?labelColor=1A1330)](LICENSE)
[![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-FF7A45?labelColor=1A1330&logo=rust&logoColor=white)](Cargo.toml)
[![Plugins for Weave 0.3](https://img.shields.io/badge/plugins%20for-Weave%200.3-EE3F7F?labelColor=1A1330)](https://github.com/opticsWolf/Weave)
[![CI](https://img.shields.io/github/actions/workflow/status/opticsWolf/weave-plugins/ci.yml?branch=main&label=ci&labelColor=1A1330)](https://github.com/opticsWolf/weave-plugins/actions/workflows/ci.yml)
[![Website](https://img.shields.io/badge/website-Weave%20plugins-B23FE0?labelColor=1A1330)](https://opticswolf.github.io/weave-plugins/)

<p>
  <a href="plugins/craie"><img src="assets/brand/craie/craie-icon.svg" alt="Craie" title="Craie" width="72"></a>
  <a href="plugins/embroider"><img src="assets/brand/embroider/embroider-icon.svg" alt="Embroider" title="Embroider" width="72"></a>
  <a href="plugins/bobine"><img src="assets/brand/bobine/bobine-icon.svg" alt="Bobine" title="Bobine" width="72"></a>
  <a href="plugins/brocart"><img src="assets/brand/brocart/brocart-icon.svg" alt="Brocart" title="Brocart" width="72"></a>
  <a href="plugins/gossamer"><img src="assets/brand/gossamer/gossamer-icon.svg" alt="Gossamer" title="Gossamer" width="72"></a>
</p>

Weave's own plugin sets, in one Cargo workspace (plan D10 / §10.1): **Craie**
(CodeRadar's code intelligence), **embroider** (the shared ONNX inference
host), **bobine** (PDF and document conversion), **Brocart** (OKFgraph
knowledge graphs, D12 / §10.8) and **Gossamer** (web search, page reading,
downloads and research sources, plus the `gossamer.*` RPC namespace). Licensed
AGPL-3.0-only; see `LICENSE` and `LICENSES/AGPL-3.0-only.txt`.

Each plugin directory holds its `weave-plugin.toml` (format
`weave-plugin 1.2`; Brocart opts into `weave-plugin 1.3` for its
`[[port_type]]` `okf_graph` declaration) and a binary crate. The manifests declare one
`mode = "service"` process component bound to `weave-node 2.0`; Weave starts
the binary with `--weave-node`. Every plugin also has a standalone form for
clients outside Weave.

| Plugin | Directory | Package | Binary | Manifest id | Standalone mode | Extra dependencies |
|---|---|---|---|---|---|---|
| Craie | `plugins/craie/` | `craie` | `craie` | `opticswolf/craie` | `craie serve --root <repo>` | `coderadar` 0.20 (`default-features = false`, `watcher`) |
| Embroider | `plugins/embroider/` | `embroider-plugin` | `embroider` | `opticswolf/embroider` | `embroider --listen <addr>` | `embroider` =0.17.2 (`runtime`) |
| Bobine | `plugins/bobine/` | `bobine-plugin` | `bobine-plugin` | `opticswolf/bobine` | `bobine-plugin --listen <addr>` | `bobine` =0.13.2 |
| Brocart | `plugins/brocart/` | `brocart-plugin` | `brocart` | `opticswolf/brocart` | `brocart --listen <addr>` | `okfgraph` =0.21.5 (`server`, `http-embed`; no `ort`) |
| Gossamer | `plugins/gossamer/` | `gossamer-plugin` | `gossamer-plugin` | `opticswolf/gossamer` | `gossamer-plugin serve` | `gossamer-web` 0.15 |

The bobine binary is named `bobine-plugin` so it does not collide with the
`bobine` conversion crate; the embroider package is `embroider-plugin`
because the workspace also links the `embroider` crate. Craie's manifest
claims the `craie` RPC namespace, Brocart's claims `brocart`, and Gossamer's
claims `gossamer`. Bobine and
Brocart require `opticswolf/embroider >=0.2, <0.3` (D11) and reach embeddings
over embroider's HTTP wire; neither links `ort` through Brocart. Craie also
uses embroider's HTTP lane for semantic ranking when it is installed, but
does not require it so Craie loads without it (§10.5).

Brocart owns one `okf serve`-equivalent server per open graph (locks, leases
and `--idle-exit` as `okf serve` runs them), configures each graph's text,
image and rerank lanes through OKFgraph's typed `embed::http` API, and serves
the `brocart.*` node kinds and RPC methods. The Brocart node kinds moved out
of Silk under `brocart.*`; Silk keeps `okf_tools` and calls the plugin over
RPC. Brocart's `weave-plugin.toml` is version `0.1.3`.

## Releases

The current releases (2027-01-02) target Weave 0.3.0 and `weave-plugin 1.3`
with CodeRadar 0.20.6 and OKFgraph 0.21.5:

| Plugin | Version | Tag |
|---|---|---|
| Craie | 0.3.1 | `craie-v0.3.1` |
| Embroider | 0.2.2 | `embroider-v0.2.2` |
| Bobine | 0.2.2 | `bobine-v0.2.2` |
| Brocart | 0.1.3 | `brocart-v0.1.3` |
| Gossamer | 0.1.0 | `gossamer-v0.1.0` |

`brocart-v0.1.0` and `brocart-v0.1.1` have no release archives; both tags
remain at their original commits. See `CHANGELOG.md` for release notes and
`RELEASING.md` for the tag scheme, archives and catalog entries.

Do not use `craie-v0.1.0`: Weave refuses to load it.

## Layout

```text
Cargo.toml                 workspace, shared dependencies
.cargo/config.toml         NOMINMAX for lbug's C++ shim on Windows, prebuilt lbug core pin
crates/plugin-common/      admin/http guards, discovery, ORT lookup and service loop shared by the binaries
plugins/craie/             craie crate + weave-plugin.toml
plugins/embroider/         embroider-plugin crate + weave-plugin.toml
plugins/bobine/            bobine-plugin crate + weave-plugin.toml
plugins/brocart/           brocart-plugin crate, declarations + weave-plugin.toml
plugins/gossamer/          gossamer-plugin crate, declarations, contract + weave-plugin.toml
deny.toml                  licence, source and dependency-ban policy
.github/workflows/ci.yml   path-filtered CI
.github/workflows/release.yml  tag-triggered archives, hashes and smoke tests
RELEASING.md               tag and archive scheme for plugins.json
CHANGELOG.md               release notes per plugin version
```

## Building one plugin

```sh
cargo build -p craie             # target/debug/craie(.exe)
cargo build -p embroider-plugin  # target/debug/embroider(.exe)
cargo build -p bobine-plugin     # target/debug/bobine-plugin(.exe)
cargo build -p brocart-plugin    # target/debug/brocart(.exe)
cargo build -p gossamer-plugin   # target/debug/gossamer-plugin(.exe)
```

The manifests point at `bin/<binary>` relative to the plugin set directory;
release packaging stages the built binary there (see `RELEASING.md`).

`weave-node` is pinned to Weave `v0.3.0` (which carries `weave-node 2.0`,
`weave-declaration 2.0` stable and `weave-plugin 1.3` with `[[port_type]]` and
the `dirpath_list` built-in). `okfgraph` is pinned to 0.21.5 on
crates.io. CodeRadar, OKFgraph and embroider pin each other's exact versions,
so move all three together. `ort` is allowed only under
`embroider` and `bobine`, which the `embroider-plugin` and `bobine-plugin`
crates wrap (deny.toml, D11). `cargo tree -p brocart-plugin -e normal` shows
no `ort`.

## Checks

```sh
cargo check --workspace --all-targets
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo deny check
cargo test -p brocart-plugin -p gossamer-plugin -p plugin-common
cargo tree -p brocart-plugin -e normal | grep -E '^ort(-sys)? v' && exit 1 || true
```

Releases are tagged and archived as described in `RELEASING.md`.
