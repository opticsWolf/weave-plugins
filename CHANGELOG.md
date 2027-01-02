# Changelog

Release notes for the weave-plugins set. Versions follow the per-plugin tags
described in `RELEASING.md`.

## Unreleased

### Bobine and Brocart

- Nodes with more than three settings are grouped with separator lines, in the
  node and in its panels: Document Converter in Bobine, and Knowledge Graph
  and Knowledge Search in Brocart. Saved graphs open as before.

## 2027-01-02 — Gossamer 0.1.0

### Gossamer 0.1.0 — `gossamer-v0.1.0`

First release of the web and research plugin, `opticswolf/gossamer`. It links
the Gossamer library `gossamer-web` 0.15.1 from crates.io and replaces the copy
of Gossamer that was built into Silk.

- Twelve nodes, all run only when triggered: Web Search, Read Web Page,
  Download File, Find Paper, Check Links, Paper List, Export BibTeX, and five
  research nodes (Scholarly Research, Legal Research, Patent Research, Finance
  and Economics, Weather and Places).
- All 28 research sources of the library, each in its area's Provider
  dropdown. Sources that need a key say so, and settings that belong to one
  source appear only for it. A failure is reported with its reason and the
  missing key names, never as an empty result.
- Paper List keeps papers in a readable `.json` file: duplicates are found by
  DOI, arXiv number or title, year and first author, empty fields are filled
  in, and your own tags, notes and other fields are never changed.
- Download File takes one address, a list, or paper records. It names papers
  `year - first author - title.pdf`, skips those already in the folder, stops
  at a limit you set, and can note the saved file in the paper list.
- Export BibTeX writes a `.bib` file from a paper list or research results,
  with entry type, journal, year, DOI and arXiv number. It overwrites only
  files it wrote itself unless you allow more.
- Twelve `gossamer.*` methods for Silk and scripts (`status`, `route`,
  `search`, `research`, `inspect`, `extract`, `check`, `download`,
  `locate_pdf`, `discover`, `crawl`, `cite`), described with their result
  fields in the `gossamer-rpc-1` contract, and `gossamer-plugin serve` for use
  without Weave.
- Files fetched over RPC go to the plugin's own staging folders, a new one for
  each call, and are removed after a day. Interrupted downloads can be resumed.
- Private network addresses are refused unless the plugin's own
  `settings.json` allows them; no graph or agent can change that. Pages are
  read without a browser. Keys come from the environment or Gossamer's key
  files and are never shown, only whether they are set.
- Every call can be cancelled and has time and size limits.

## 2027-01-02 — Craie 0.3.1

### Craie 0.3.1 — `craie-v0.3.1`

There is no 0.3.0 download: `craie-v0.3.0` was tagged before its checks were
done.

- New Create Branch and Commit nodes and `craie.branch_create` and `craie.commit`
  RPC methods. Both start with a dry run and change nothing until told to
  apply. Create Branch uses CodeRadar, and both it and Commit write only where
  the project's `.coderadar.toml` allows it with `allow_write = true` under
  `[git]`; without that, applying is refused and a dry run still works. Create
  Branch refuses an existing branch, and never discards changes when
  switching. Commit takes explicit files or folders, or `all: true`, commits
  only those paths, keeps other staged changes staged, runs Git hooks, and uses
  the configured Git author. Commit waits up to 10 minutes for hooks and
  refuses during a merge, rebase, cherry-pick or revert. Nothing is pushed.
- A Git worktree without its own `.coderadar.toml` uses the one of the main
  checkout.
- CodeRadar 0.20.6: switching to a new branch no longer writes unchanged files
  again, so nothing is rebuilt.
- Nodes with more than three settings are grouped with separator lines, in the
  node and in its panels: 11 nodes. Saved graphs open as before.

## 2026-12-29 — Craie 0.2.1, Embroider 0.2.2, Bobine 0.2.2 and Brocart 0.1.3

### Craie 0.2.1 — `craie-v0.2.1`

- Create Issue and Create Pull Request no longer wait forever when `gh` hangs.
  Each `gh` call stops after 60 seconds; set `timeout_secs` under `[github]` in
  `.coderadar.toml` to change that, or `0` for no limit.
- Cancelling either node now stops `gh`. Errors say whether anything was
  posted: `Cancelled` and `GitHubTimeout` mean nothing was, and
  `FilingUnconfirmed` means GitHub may already have it, so check there before
  you try again. If you cancel the node in Weave, Weave does not show that
  last warning.
- Updated CodeRadar from 0.20.2 to 0.20.5. With language servers on, looking
  up definitions in an unchanged file no longer makes the server read it again.

### Embroider 0.2.2 — `embroider-v0.2.2`

- `/health` says what is wrong with ONNX Runtime in `ort_problem`.
- Updated the embroider engine from 0.17.1 to 0.17.2. Models and vectors are
  unchanged, so existing graphs need no re-embedding.

### Bobine 0.2.2 — `bobine-v0.2.2`

- Conversions report problems that did not stop them: the node shows the
  warnings in its status, and `/v1/convert` returns `report` and `warnings`.
- Two more settings: `min_figure_area_pts` leaves out small pictures, and
  `append_unreferenced_images` set to `false` drops the picture gallery at the
  end of the document.
- Updated the bobine engine from 0.13.0 to 0.13.2.

### Brocart 0.1.3 — `brocart-v0.1.3`

- Knowledge Query's "Vector only" and "Keyword only" modes now do what they
  say. Vector only searches text chunks by meaning; Keyword only searches whole
  concepts by words. Before, both matched by meaning and words together, so a
  saved graph that uses either can return different results.
- Knowledge Search has a new Retrieval setting with the same choice for chunks
  and concepts. Saved graphs keep the combined search.
- Knowledge Ingest says why a file was refused, and reports skipped pictures
  and warnings.
- Updated OKFgraph from 0.21.3 to 0.21.5.
- Clearer help text on every node's settings, inputs and outputs. Several
  texts were wrong, such as what each Knowledge Query mode searches.
- Knowledge Re-embed names an icon that exists.
- Knowledge Query's graph mode now returns the best hit, then the concepts it
  links to or is linked from. Before, it left out the hit and incoming links,
  and its results carried embedding vectors.
- Knowledge Search can now rerank chunks with Cross-encoder. With Images it
  says what to change instead of failing inside the search.
- Knowledge Ingest no longer counts a file as stored when it was not, such as
  text that is not UTF-8 or has bad front matter.
- Knowledge Ingest refuses PDF and Office files and says to convert them first.
  Before, a PDF could be stored as its raw source.
- Knowledge Ingest accepts file paths that start with `~`.

## 2026-12-25 — Embroider 0.2.1 and Bobine 0.2.1

### Embroider 0.2.1 — `embroider-v0.2.1`, Bobine 0.2.1 — `bobine-v0.2.1`

- Embroider finds its ONNX Runtime when Weave starts it. Weave runs a copy of
  the program from another folder; there Embroider did not find the library it
  ships, loaded Windows' own older one, and every embedding failed. It now also
  looks where the plugin is installed, and never uses the system's library.
- Both check the version of ONNX Runtime before they start. If it is missing or
  too old they say which file, which version and what to do, and Weave shows
  that text. `/health` and the discovery file report the version.
- An Embroider built from source no longer picks up an ONNX Runtime from `PATH`
  or a pip install by itself: name it in `ORT_DYLIB_PATH`.
- The release test runs Embroider as Weave does, and computes with it.
- The Bobine node has an icon, and clearer help text on its settings, inputs
  and outputs.

## 2026-12-24 — Craie 0.2.0

### Craie 0.2.0 — `craie-v0.2.0`

- Five new nodes. Three work offline and never post anything: **PR Brief**
  summarises what a branch changes, **PR Check** tests it against the
  repository's `[pr.check]` rules, and **Issue Draft** writes an issue about
  named code, a stack trace or PR Check's findings.
- The other two can post to GitHub: **Create Issue** and **Create Pull
  Request**. They run only when you trigger them, and start as a dry run.
  Posting needs `allow_create = true` under `[github]` in the repository's
  `.coderadar.toml`, and `gh` installed and signed in. Branches are never
  pushed.
- New methods behind them: `craie.pr_brief`, `craie.pr_check`,
  `craie.issue_draft` and `craie.issue_from_diff`, as JSON or Markdown, and
  `craie.issue_create` and `craie.pr_create`, which are dry runs unless you
  pass `"dry_run": false`.
- New read-only Git methods: `craie.head`, `craie.is_clean`, `craie.diff` and
  `craie.branches`.
- The plugin's network permission now includes `github.com` and
  `api.github.com`, for filing.
- Clearer help text on every node's settings, inputs and outputs.
- Updated CodeRadar from 0.19.0 to 0.20.2. The existing nodes and `craie.*`
  methods behave as before. If you turn on language servers, CodeRadar now
  also supports C and C++, and finds definitions on Windows when the project
  path uses short folder names.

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
