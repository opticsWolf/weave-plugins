# weave-plugins

Weave's own plugin sets, in one Cargo workspace (plan D10 / §10.1): **Craie**
(CodeRadar's code intelligence), **embroider** (the shared ONNX inference
host) and **bobine** (PDF and document conversion). Licensed
AGPL-3.0-only; see `LICENSE` and `LICENSES/AGPL-3.0-only.txt`.

Each plugin directory holds its `weave-plugin.toml` (format
`weave-plugin 1.2`) and a binary crate. The manifests declare one
`mode = "service"` process component bound to `weave-node 2.0`; Weave starts
the binary with `--weave-node`. The binaries are scaffolding stubs for now:
they parse their modes and exit with a `not implemented yet` error where the
handlers will live.

| Plugin | Directory | Package | Binary | Manifest id | Standalone mode | Extra dependencies |
|---|---|---|---|---|---|---|
| Craie | `plugins/craie/` | `craie` | `craie` | `opticswolf/craie` | `craie serve --root <repo>` | `coderadar` 0.19 (`default-features = false`, `watcher`) |
| Embroider | `plugins/embroider/` | `embroider-plugin` | `embroider` | `opticswolf/embroider` | `embroider --listen <addr>` | `embroider` =0.17.1 (`runtime`) |
| Bobine | `plugins/bobine/` | `bobine-plugin` | `bobine-plugin` | `opticswolf/bobine` | `bobine-plugin --listen <addr>` | `bobine` 0.13 |

The bobine binary is named `bobine-plugin` so it does not collide with the
`bobine` conversion crate; the embroider package is `embroider-plugin`
because the workspace also links the `embroider` crate. Craie's manifest
claims the `craie` RPC namespace; bobine requires
`opticswolf/embroider >=0.2, <0.3` (D11). Craie also uses embroider's HTTP
lane for semantic ranking when it is installed, but does not require it so
Craie loads without it (§10.5).

## Layout

```text
Cargo.toml                 workspace, shared dependencies
crates/plugin-common/      CLI mode parsing shared by the three binaries
plugins/craie/             craie crate + weave-plugin.toml
plugins/embroider/         embroider-plugin crate + weave-plugin.toml
plugins/bobine/            bobine-plugin crate + weave-plugin.toml
deny.toml                  licence, source and dependency-ban policy
.github/workflows/ci.yml   path-filtered CI
.github/workflows/release.yml  tag-triggered build stub
RELEASING.md               tag and archive scheme for plugins.json
```

## Building one plugin

```sh
cargo build -p craie          # target/debug/craie(.exe)
cargo build -p embroider-plugin   # target/debug/embroider(.exe)
cargo build -p bobine-plugin      # target/debug/bobine-plugin(.exe)
```

The manifests point at `bin/<binary>` relative to the plugin set directory;
release packaging stages the built binary there (see `RELEASING.md`).

`weave-node` is pinned to Weave's `d1-declaration-2` commit
(`13bc9a9`, which carries `weave-node 2.0` and `weave-declaration-2`) because
no Weave tag with weave-node 2.0 exists yet; the workspace `Cargo.toml`
carries a TODO to switch to a Weave tag when it lands. `ort` is allowed only
under `embroider` and `bobine`, which the
`embroider-plugin` and `bobine-plugin` crates wrap (deny.toml, D11).

## Checks

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

Releases are tagged and archived as described in `RELEASING.md`.
