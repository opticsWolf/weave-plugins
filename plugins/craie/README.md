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
dead code, clones, cycles, Git history, branch creation and commits, and pull
request and issue reports, as nodes on the canvas and as `craie.*` RPC methods.
The package and the binary are both named `craie`.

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
| `craie.pr_brief` | PR Brief | What a branch changes, as Markdown for a pull request |
| `craie.pr_check` | PR Check | Check a branch against the repository's `[pr.check]` rules |
| `craie.issue_draft` | Issue Draft | Draft an issue about named code, a stack trace or PR Check's findings |
| `craie.issue_create` | Create Issue | File that issue on GitHub, or preview it |
| `craie.pr_create` | Create Pull Request | Open a pull request on GitHub, or preview it |
| `craie.branch_create` | Create Branch | Create a local branch, optionally switch to it, or preview it |
| `craie.commit` | Commit | Commit chosen files or folders, or all changes, on the current branch |

Nodes and RPC methods share one method table, so both return the same results.
The declarations are in `declarations/`. Read-only and report nodes never
change your files. Create Branch and Commit change your local Git repository
only when you trigger them with Dry run off. Only Create Issue and Create Pull
Request can post anything.

## Pull requests and issues

PR Brief, PR Check and Issue Draft work offline from the Git history. They
write text and never post anything. Each compares `base` (`main` or `master`
when empty) with `head` (the current commit when empty), or with the files on
disk when **Include uncommitted** is on. Authors are listed by name; only the
RPC methods can add email addresses, with `"include_emails": true`.

PR Check follows the rules in the repository's own `.coderadar.toml`. These
are the defaults:

```toml
[pr.check]
mode = "warn"                     # or "fail"
max_new_unresolved = 0
allow_public_breaks = false
blast_radius_warn_threshold = 5.0 # 0 turns this rule off
forbid_new_cycles = true
```

The file is read on every check, so changes apply at once. If it can't be
read, the check fails with an error instead of passing.

## Posting to GitHub

Create Issue and Create Pull Request (`craie.issue_create` and
`craie.pr_create`) post through your own [GitHub CLI](https://cli.github.com)
(`gh`). Both start with a dry run, which shows what would be posted and posts
nothing. To post:

1. Install `gh` and sign in with `gh auth login`.
2. Allow it in the repository's `.coderadar.toml`:

   ```toml
   [github]
   allow_create = true
   # repo = "owner/name"   # only if the Git remote is not the right place
   # timeout_secs = 60     # stop a gh call after this long (0 means no limit)
   ```

3. For a pull request, push the branch yourself. Craie never pushes.
4. Turn **Dry run** off, or pass `"dry_run": false`, and run it.

The two nodes run only when you trigger them. Opening a graph or changing a
value upstream posts nothing.

Your own `body` goes above the generated draft or brief, which is always
added. Wiring Issue Draft's or PR Brief's Markdown into `body` therefore
repeats that text. @names in your own text notify those people.

Filing is refused when an open issue already has the same title, unless you
turn on **Allow duplicate**.

Each `gh` call is stopped if it runs past `[github] timeout_secs` (60 seconds
by default; `0` turns the limit off), or if the call is cancelled. The three
resulting errors tell you whether anything could have been posted:

- `Cancelled` (JSON-RPC `-32800`): stopped before creating, so nothing was
  posted.
- `GitHubTimeout` (`-32000`): `gh` ran past `timeout_secs` before creating, so
  nothing was posted.
- `FilingUnconfirmed` (`-32000`): `gh` was stopped (by a cancel or timeout)
  while creating the issue or pull request. GitHub may already have it, so
  check GitHub before trying again.

Cancelling a Create Issue or Create Pull Request node in Weave stops `gh`, but
Weave drops late status and error frames after a detached run is cancelled, so
the unconfirmed warning is only shown on timeout or over RPC.

## Branches and commits

Create Branch (`craie.branch_create`) and Commit (`craie.commit`) both start
with a dry run, which shows what would happen and changes nothing; pass
`"dry_run": false` or turn **Dry run** off to apply. They never push, amend or
force anything, and never discard local changes.

Both change the repository only where the project's `.coderadar.toml` allows
it:

```toml
[git]
allow_write = true
```

A Git worktree without its own `.coderadar.toml` uses the one of the main
checkout, so allowing it once covers the worktrees agents work in.

Without that setting, applying is refused with `GitWriteDisabled` before
anything changes or a hook runs; a dry run still works.

Create Branch uses CodeRadar. It takes `name` and optionally `start_point`
(empty uses the current commit) and `switch` (true by default). An existing
branch is an error and is never reset. A switch takes your local changes
along. When it would overwrite one of them, or a merge or rebase is unfinished,
it is refused and no branch is made.

Commit runs your own `git`, so your hooks run too. It takes `message` and
either `paths` (files or folders, including new and deleted files) or
`all: true`; giving neither, or both, is an error. Paths must
be inside the project root, and ignored files are not added. Only the selected
paths are committed: other changes already staged for other files stay staged.
A detached HEAD, a merge, rebase, cherry-pick or revert in progress, and
nothing to commit are clear errors. Git hooks run and a hook's refusal is
returned with its output; the staged state is left as it was. The commit uses
the author configured in Git, and says so when there is none. It returns the
new commit id, branch, message and files.

Every command Commit runs reads no input and is cancelled when the call or node
is cancelled. Commands stop after 60 seconds; Commit waits up to 10
minutes so hooks can build or test.

## RPC methods

| Group | Methods |
|---|---|
| Search | `craie.search`, `craie.search_similar`, `craie.search_hybrid`, `craie.explore`, `craie.resolve`, `craie.query` |
| Code graph | `craie.node`, `craie.module_children`, `craie.callers`, `craie.callees`, `craie.affected`, `craie.traverse`, `craie.diagnose` |
| Reports | `craie.smells`, `craie.dead_code`, `craie.clones`, `craie.scaffolding`, `craie.cycles`, `craie.coupling` |
| Notes | `craie.annotations`, `craie.comments`, `craie.annotation_history`, `craie.comment_history`, `craie.open_items` |
| History | `craie.history`, `craie.blame`, `craie.as_of`, `craie.changes_between` |
| Git | `craie.head`, `craie.is_clean`, `craie.diff`, `craie.branches`, `craie.branch_create`, `craie.commit` |
| Pull requests and issues | `craie.pr_brief`, `craie.pr_check`, `craie.issue_draft`, `craie.issue_from_diff`, `craie.issue_create`, `craie.pr_create` |
| Index | `craie.status`, `craie.reindex`, `craie.compute_embeddings`, `craie.update_file` |
| Code changes | `craie.replace_body`, `craie.update_signature`, `craie.rename`, `craie.create_entity` |
| Service | `craie.ping`, `craie.methods`, `craie.projects` |

The four code changes only return a plan unless you pass `"dry_run": false`.
The two filing methods and Create Branch and Commit are also dry runs unless
you pass `"dry_run": false`. The other pull request and issue methods return
Markdown with `"format": "markdown"`. Reads run at the same time; changes and
reindexes to one project take turns and don't block reads. Filing waits for
nothing and blocks nothing, even while it talks to GitHub. The full contract,
with every parameter, is
[`contract/craie-rpc-1.json`](contract/craie-rpc-1.json).

## Index and settings

In a Git repository Craie saves its index as `.coderadar/cache/graph.bin`. It
is safe to delete, as it is rebuilt from the code; add `.coderadar/` to your
`.gitignore`. For folders outside Git the index stays in memory. An optional
`.coderadar.toml` in the repository's root holds CodeRadar's settings. A Git
worktree without its own uses the one of the main checkout.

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
