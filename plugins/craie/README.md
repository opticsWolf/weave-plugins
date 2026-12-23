<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/brand/craie/craie-lockup-dark.svg">
  <img src="../../assets/brand/craie/craie-lockup-light.svg" alt="Craie" height="110">
</picture>

# Craie (`opticswolf/craie`)

[![Release](https://img.shields.io/github/v/release/opticsWolf/weave-plugins?filter=craie-v*&label=release&labelColor=1A1330&color=2F6FE8)](https://github.com/opticsWolf/weave-plugins/releases?q=craie-v)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-A440EA?labelColor=1A1330)](../../LICENSE)
[![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-2FA8E0?labelColor=1A1330&logo=rust&logoColor=white)](../../Cargo.toml)
[![Plugin for Weave 0.3](https://img.shields.io/badge/plugin%20for-Weave%200.3-EE3F7F?labelColor=1A1330)](https://github.com/opticsWolf/Weave)
[![CI](https://img.shields.io/github/actions/workflow/status/opticsWolf/weave-plugins/ci.yml?branch=main&label=ci&labelColor=1A1330)](https://github.com/opticsWolf/weave-plugins/actions/workflows/ci.yml)
[![Website](https://img.shields.io/badge/website-Craie-2F6FE8?labelColor=1A1330)](https://opticswolf.github.io/weave-plugins/craie/)

Craie brings [CodeRadar](https://github.com/opticsWolf/CodeRadar)'s code
intelligence to Weave: symbol search, call graphs, blast radius, code smells,
dead code, clones, cycles and Git history, as nodes on the canvas and as
`craie.*` RPC methods. The package and the binary are both named `craie`.

Craie links no ONNX Runtime. Keyword search, the reports and the code changes
work on their own; only semantic search needs a running
[Embroider](../embroider).

## Modes

| Mode | Started by | What it does |
|---|---|---|
| `craie --weave-node` | Weave's plugin host (`mode = "service"`) | Speaks weave-node 2.0 on stdin/stdout and serves the node kinds and the `craie.*` RPC methods. |
| `craie serve --root <repo>` | Standalone Silk, scripts | Serves the same `craie.*` methods as JSON-RPC 2.0 over stdio, without Weave. |
| `craie contract` | You | Prints every method with its parameter schema as JSON. |

Options:

- `--idle <SECS>`: drop a project unused for this long (default 600; 0 drops
  it as soon as it is idle)
- `--watch`: refresh each loaded project's index when its files change
- `-h/--help`, `-V/--version`

## Standalone use

`craie serve` reads one JSON object per line and answers the same way. A call
that names no `root` uses `--root`.

```sh
craie serve --root path/to/repo
```

```json
{"jsonrpc":"2.0","id":1,"method":"craie.reindex"}
{"jsonrpc":"2.0","id":2,"method":"craie.search","params":{"query":"greet"}}
{"jsonrpc":"2.0","id":3,"method":"shutdown"}
```

- Calls run at the same time, so replies can arrive in any order. Wait for the
  `craie.reindex` reply before searching a repository for the first time.
- Long calls send `craie.progress` notifications.
- `{"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":1}}` cancels a
  call.
- `shutdown` or the end of input stops the server. Logs go to stderr.

## Node kinds

Start with a **Craie Project** node and connect its `project` output to the
other nodes, or name the repository in each node's `root` control.

| Kind | Node | Purpose |
|---|---|---|
| `craie.project` | Craie Project | Load one repository, and refresh or rebuild its index |
| `craie.search` | Code Search | Find symbols by keyword, meaning or both |
| `craie.explore` | Code Explore | Gather the files and entities related to a question or to named symbols |
| `craie.callers` | Callers | Who calls an entity, or what it calls |
| `craie.affected` | Blast Radius | What a change to an entity may break |
| `craie.smells` | Code Smells | Run CodeRadar's smell rules at a chosen strictness |
| `craie.dead_code` | Dead Code | Functions, methods and classes with no live callers |
| `craie.clones` | Code Clones | Groups of near-identical code blocks |
| `craie.cycles` | Dependency Cycles | Cycles in the call graph |
| `craie.coupling` | Coupling | Hub functions and types coupled to many others |
| `craie.annotations` | Code Annotations | Annotations, comments and unchecked task items |
| `craie.history` | Code History | One file's Git history or per-line blame |

Nodes and RPC methods share one method table, so both return the same results.
The declarations are in `declarations/`. The node kinds never change your
source files.

## RPC methods

| Group | Methods |
|---|---|
| Search | `craie.search`, `craie.search_similar`, `craie.search_hybrid`, `craie.explore`, `craie.resolve`, `craie.query` |
| Code graph | `craie.node`, `craie.module_children`, `craie.callers`, `craie.callees`, `craie.affected`, `craie.traverse`, `craie.diagnose` |
| Reports | `craie.smells`, `craie.dead_code`, `craie.clones`, `craie.scaffolding`, `craie.cycles`, `craie.coupling` |
| Notes | `craie.annotations`, `craie.comments`, `craie.annotation_history`, `craie.comment_history`, `craie.open_items` |
| History | `craie.history`, `craie.blame`, `craie.as_of`, `craie.changes_between` |
| Index | `craie.status`, `craie.reindex`, `craie.compute_embeddings`, `craie.update_file` |
| Code changes | `craie.replace_body`, `craie.update_signature`, `craie.rename`, `craie.create_entity` |
| Service | `craie.ping`, `craie.methods`, `craie.projects` |

The four code changes only return a plan unless you pass `"dry_run": false`.
Reads run at the same time; changes and reindexes to one project take turns
and don't block reads. The full contract, with every parameter, is
[`contract/craie-rpc-1.json`](contract/craie-rpc-1.json).

## Index and settings

In a Git repository Craie saves its index as `.coderadar/cache/graph.bin`. It
is safe to delete, as it is rebuilt from the code; add `.coderadar/` to your
`.gitignore`. For folders outside Git the index stays in memory. An optional
`.coderadar.toml` in the repository's root holds CodeRadar's settings.

If that file enables `[okfgraph]` and an `okf serve` is running for the code
database, Craie holds a lease on it while the project is loaded.

## Semantic search through Embroider

Craie finds a running Embroider through the shared discovery record and uses
it for the `semantic` and `hybrid` search modes. It never starts Embroider
itself. Without one, those two modes report that no embedding lane is
configured, and everything else keeps working.

| Variable | Effect |
|---|---|
| `CRAIE_EMBROIDER_URL` | Embroider's base URL, or `off`; unset uses discovery |
| `WEAVE_PLUGINS_STATE_DIR` | Overrides the shared discovery directory |

An `endpoint_url` in the repository's own `.coderadar.toml` always wins.

## Building and testing

```sh
cargo build -p craie
cargo test -p craie
```

After changing a method or its parameters, write the contract file again:

```sh
CRAIE_BLESS=1 cargo test -p craie --test contract
```
