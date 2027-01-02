<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../../assets/brand/gossamer/gossamer-lockup-dark.svg">
  <img src="../../assets/brand/gossamer/gossamer-lockup-light.svg" alt="Gossamer" height="110">
</picture>

# Gossamer (`opticswolf/gossamer`)

[![Release](https://img.shields.io/github/v/release/opticsWolf/weave-plugins?filter=gossamer-v*&label=release&labelColor=1A1330&color=4B2FE0)](https://github.com/opticsWolf/weave-plugins/releases?q=gossamer-v)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-A440EA?labelColor=1A1330)](../../LICENSE)
[![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-7A5CFF?labelColor=1A1330&logo=rust&logoColor=white)](../../Cargo.toml)
[![Plugin for Weave 0.3](https://img.shields.io/badge/plugin%20for-Weave%200.3-EE3F7F?labelColor=1A1330)](https://github.com/opticsWolf/Weave)
[![CI](https://img.shields.io/github/actions/workflow/status/opticsWolf/weave-plugins/ci.yml?branch=main&label=ci&labelColor=1A1330)](https://github.com/opticsWolf/weave-plugins/actions/workflows/ci.yml)

Gossamer is Weave's web and research plugin set: package `gossamer-plugin`,
binary `gossamer-plugin`, plugin set version `0.1.0`, manifest id
`opticswolf/gossamer`, RPC namespace `gossamer.*`. It links the Gossamer
library (`gossamer-web`) and exposes web search, page reading, downloads, link
checks, paper lookup, a paper list, BibTeX export and all 28 research sources as
nodes and RPC methods.

## Modes

| Mode | Started by | Behaviour |
|---|---|---|
| `gossamer-plugin --weave-node` | Weave's plugin host (`mode = "service"`) | Speaks weave-node 2.0 on stdin/stdout, advertises contract `{"gossamer-rpc": "1"}`, serves the twelve node kinds and `gossamer.*` RPC frames. |
| `gossamer-plugin serve` | standalone Silk, scripts | Serves the same `gossamer.*` methods as JSON-RPC 2.0 over stdio, one JSON object per line. |
| `gossamer-plugin contract` | scripts, tests | Prints `contract/gossamer-rpc-1.json`, the method list and JSON Schema for every method. |
| `-h, --help` / `-V, --version` | — | Usage / version line with the linked Gossamer library. |

`serve` answers each call on one line, supports `$/cancelRequest` with
`{"id": k}` and `shutdown`, and writes logs to stderr. Calls execute in
parallel; replies can arrive in any order.

## Data folder, settings and keys

Everything the plugin owns lives in its own data folder: the installed set's
`data/` folder, or `GOSSAMER_PLUGIN_DATA` for standalone runs and tests.
Callers (RPC arguments, node settings and graphs) cannot choose these paths.

| Path | Purpose |
|---|---|
| `settings.json` | The plugin's own settings; unknown fields are refused. |
| `keys.json` | Optional Gossamer key file for this plugin. |
| `gossamer.json` | Optional Gossamer config file for this plugin. |
| `cache/` | Shared HTTP cache for every caller. |
| `downloads/` | Staging folder for downloads requested over RPC. |
| `extracts/` | Fresh staging folders for stored `gossamer.inspect` and `gossamer.extract` answers. |

`settings.json` defaults:

- `allow_private_addresses`: `false`. Private, loopback and link-local
  addresses are refused unless this plugin-owned setting allows them. No RPC
  argument or graph value can widen the policy.
- `timeout_seconds`: `60`
- `max_output_chars`: `1000000`
- `max_download_bytes`: `33554432` (32 MiB)

The manifest declares every key name the catalogue uses under
`[capabilities] secrets`. When the plugin's own `keys.json` exists it is used
explicitly; when it does not, keys come from Gossamer's normal discovery (the
process environment, `GOSSAMER_KEYSTORE`, the config's `keystore`, and
`~/.gossamer/keys.json`). The plugin never creates or writes key or config
files. Key values never appear in a graph, an answer, an error, a log or a
test. `gossamer.status` reports the five research areas (`areas`), each
source's catalogue `options` (`name`, `type`, `description`), and each source's
key names and `has_key` (yes/no), never a key value. It also reports
`search_providers` with which engine is the default (`duckduckgo`) and each
engine's key status (`requires_key`, `key_names`, `missing_keys`, `has_key`,
`key_missing`, `available`), including that the browser provider needs a
browser this plugin never starts. A missing key is reported by name, for
example `GOSSAMER_COURTLISTENER_KEY`.

Every read is static: there is no browser mode, `use_smart` is not accepted,
and every tool call uses static fetching.

Every call has a wall-clock limit, a size limit and cancellation. The RPC
error codes are `-32601` unknown method, `-32602` invalid params, `-32603`
internal error, `-32000` call failed (with `data.kind` such as `MissingKey`,
`SourceNotFound`, `Blocked` or `ToolFailed`), `-32001` time/size limit and
`-32800` cancelled.

## Node kinds

All twelve nodes use `threaded_manual` execution and an `exec_in` trigger input:
they send nothing until triggered. Declarations are `weave-declaration-2`
JSON files in `declarations/`, built in Rust and drift-checked against the
committed files.

| Kind | Node | Inputs | Settings | Outputs |
|---|---|---|---|---|
| `gossamer.web_search` | Web Search | `exec_in`, `query`, `engine`, `max_results` | Query, Engine, Number of results (0–100) | `results`, `first_url` |
| `gossamer.read_web_page` | Read Web Page | `exec_in`, `address`, `question` (optional) | Address, Question | `markdown`, `links`, `title` |
| `gossamer.download_file` | Download File | `exec_in`, `address`, `folder`, `list_file` (optional), `max_files` | Address, Folder, Paper list file, Maximum files (1–1000) | `file`, `files`, `records`, `failures` |
| `gossamer.find_paper` | Find Paper | `exec_in`, `doi` | DOI | `pdf_urls` |
| `gossamer.check_links` | Check Links | `exec_in`, `addresses` | Addresses (one per line or a list, at most 20) | `results`, `working` |
| `gossamer.paper_list` | Paper List | `exec_in`, `records` (optional), `paper_list_file`, `tag`, `note` | Paper list file, Tag, Note | `papers`, `added`, `list_file`, `number` |
| `gossamer.export_bibtex` | Export BibTeX | `exec_in`, `records`, `save_file` (optional), `allow_overwrite` | Save file, Overwrite existing file | `text`, `file` |
| `gossamer.research_scholarly` | Scholarly Research | `exec_in`, `query`, `provider`, `max_results` | Query, Provider (dropdown), Number of records (0–100), provider-specific settings | `records`, `failures` |
| `gossamer.research_legal` | Legal Research | same | same | `records`, `failures` |
| `gossamer.research_patent` | Patent Research | same | same | `records`, `failures` |
| `gossamer.research_finance` | Finance and Economics | same | same | `records`, `failures` |
| `gossamer.research_weather` | Weather and Places | same | same | `records`, `failures` |

Download File accepts one plain address (exactly as before), a list of
addresses, or records from Scholarly Research / Paper List. A record uses its
PDF address when present; otherwise the DOI is looked up the way Find Paper
does and its candidates are tried in order. When the lookup finds nothing or
fails, or all the record's candidates fail, a known arXiv number is tried last
at `https://arxiv.org/pdf/<number>`, and a record's DOI is looked up at most
once, all inside that file's time limit. Every candidate is checked for a real
`%PDF-` signature, so HTML is never saved as `.pdf`. Paper files are named
`year - first author - title.pdf`, shortened and sanitised for Windows, Linux
and macOS (reserved names, trailing dots and spaces, forbidden characters,
long paths, non-Latin letters kept; trailing initials such as `Vaswani A` use
`Vaswani` as the family name); the same paper keeps its name even when
another paper with the same base name joins, and different papers get
distinct names. Papers already present (by the record's `file` or the stable
target name) are skipped without a request and do not count toward `max_files`.
`max_files` (default 50) counts only papers or addresses for which a download
or lookup is attempted; the whole list is still inspected so papers already
there later in the list are reported, and the status says how many were not
attempted. Each file has its own time limit, cancellation stops at once,
finished files are kept and staged temporary files are removed. One failure
never stops the rest; `failures` holds `title`, `doi`, `reason` (such as
`no free PDF`, `refused`, `too large`, `no identifier`, `not a PDF`, `timed
out`, `list update failed`) and `message`. A saved paper whose list update
fails is still counted as saved, not failed, appears in `failures`, and is
mentioned in the status. `records` echoes the input records with `file`
added, `files` lists every saved or already-present path, and `file` keeps
the first path. The status reports progress as `N of M` plus totals and says
when the `max_files` limit cut the run short.

### Paper lists, BibTeX and an example graph

Paper List reads or creates a readable JSON file:

```json
{
  "format": "gossamer.paper-list",
  "version": 1,
  "papers": [
    {
      "title": "Example paper",
      "authors": "Jörg Müller, Zoë O'Neil",
      "year": "2024",
      "doi": "10.1234/example",
      "address": "https://example.org/paper",
      "source": "openalex",
      "date_added": "2027-01-02T12:00:00Z",
      "tags": ["reading"],
      "note": "",
      "file": "papers/2024 - Müller - Example paper.pdf",
      "venue": "Journal of Examples",
      "kind": "journal-article",
      "publisher": "Example Press"
    }
  ]
}
```

Adding records never duplicates a paper: the same DOI in any spelling, the
same arXiv number in any version, or the same normalised title, year and
first author match. Existing entries only gain empty fields; user fields and
unknown fields (top-level and per paper) stay untouched. Optional `arxiv_id`,
`pdf_url`, `venue`, `kind` and `publisher` fields are stored when known and
filled in when empty, but never overwritten. `venue`, `kind` and `publisher`
come from the library's `gossamer::cite::citation_record_from_json` parser,
so each source's journal, work type and publisher are kept using the
library's own source knowledge; a record the parser cannot read is still
stored, just without those three fields. `arxiv_id` and `pdf_url` also keep
the first known PDF address so later downloads do not have to look the DOI up
again. Writes go
to a temporary sibling file and replace the list, guarded by an in-process
lock and a lock file under the plugin's data folder, so concurrent runs do
not lose additions. A non-list, damaged or newer-version file is refused with
a clear error and left as it was; a UTF-8 byte order mark at the start (as
Notepad writes) is accepted. A stored PDF that no longer exists is marked
`missing: true` in the output only; its `file` field is never removed. Paper
List's `papers` output also includes an absolute, output-only `resolved_file`
for a stored relative PDF path (never written back to the list), so Export
BibTeX receives an absolute `file` path. When Download File is given the list
file, each saved paper's `file` is written back through the same guarded
update, relative to the list file when it is beside or below it.

Export BibTeX sends records or Paper List `papers` to the library's `cite`
tool offline (`enrich: false`), returning its BibTeX in `text`. Each record's
`file` is passed as an absolute path when Paper List resolved it against the
list file's folder. Saving to a file starts it with `% Generated by Gossamer
Export BibTeX. Safe to overwrite.`; only a file with that first line may be
replaced by default, and `allow_overwrite` permits replacing another existing
file. The plugin passes library BibTeX through unchanged rather than
rewriting it.

The example graph (no ready-made example graph file is shipped, because the
other plugin sets do not ship one either):

```text
Scholarly Research.records ──list────────▶ Paper List.records
Paper List.papers          ──list────────▶ Export BibTeX.records
Paper List.papers          ──list────────▶ Download File.address  (list→string pass-through)
Paper List.list_file       ──filepath────▶ Download File.list_file
```

Trigger Scholarly Research first, then Paper List, then Export BibTeX and
Download File. The outputs and inputs above all use the declared port types:
the two list-to-list wires match, `papers` (list) connects to Download File's
`address` (string) through Weave's built-in list→string pass-through, and
`list_file` is `filepath` on both ends. Paper List can also be triggered
without records to read the existing list; pointing Download File at the same
folder again skips every paper that is already there without a request.

Downloads requested over RPC always stage under the plugin's own
`downloads/` folder and return the saved file's path; RPC callers cannot pass
a destination folder. Each call gets a fresh staging folder except `resume`,
which reuses the folder for its source. Stored inspect and extract answers
always get a fresh folder under `extracts/`. No answer returns a path outside
that call's staging folder. Staged files older than 24 hours are removed when
the service starts from both `downloads/` and `extracts/`, along with empty
folders older than a day; links are never followed out of either folder. A
broken resumable download keeps its staging folder and partial file for the
next `resume`.

Check Links splits addresses on whitespace and line breaks only, so commas and
semicolons stay part of the address. It accepts a list of addresses or
`{url, ...}` objects (such as Web Search results) through Weave's list input.

### Research nodes

Each research node's Provider dropdown and provider-specific settings are
generated from `gossamer::sources::research_sources()` at build time, so the
declarations never hold a second hand-written source list. Dropdown labels
are short (`Name (key needed)` for keyed providers), while help and node
descriptions name the exact keys; a provider that takes extra options shows
only its own setting controls (`show_when` on `provider`), with labels and
help from the catalogue.

| Node | Providers (28 total) |
|---|---|
| Scholarly Research | OpenAlex, Crossref, arXiv, Zenodo, Semantic Scholar, Hugging Face models, Hugging Face papers |
| Legal Research | CourtListener, eCFR, Federal Register, Open Legal Data, HUDOC, GovInfo, Congress.gov |
| Patent Research | EPO OPS, KIPRIS Plus, PatentsView, The Lens, Google Patents |
| Finance and Economics | Yahoo Finance, Frankfurter, Eurostat, Bundesbank, BIS, CoinGecko, Alpha Vantage |
| Weather and Places | Open-Meteo, Overpass |

Examples of keyed providers: CourtListener (`GOSSAMER_COURTLISTENER_KEY`),
Congress.gov (`GOSSAMER_CONGRESS_KEY`), EPO OPS (`GOSSAMER_EPO_KEY`,
`GOSSAMER_EPO_SECRET`), KIPRIS Plus (`GOSSAMER_KIPRIS_KEY`), PatentsView
(`GOSSAMER_PATENTSVIEW_API_KEY`), The Lens (`GOSSAMER_LENS_API_KEY`), Alpha
Vantage (`GOSSAMER_ALPHA_VANTAGE_KEY`). Optional settings such as
`GOSSAMER_CROSSREF_EMAIL` or `GOSSAMER_OPENALEX_EMAIL` appear in the same
dropdown descriptions.

A missing key, a provider error, a blocked address and every other failed
search are returned in `failures` (`provider`, `name`, `kind`, `message` and
any `missing_keys`), with `records: []`; a failure never looks like an empty
success, and the status display names the missing key or failure. A
successful search returns `records` and an empty `failures` list. Provider
options in the node include OpenAlex's `filter`, `select`, `title` and
`author`; HUDOC's `language`; Frankfurter's `date`, `start` and `end`;
Bundesbank/BIS `startPeriod` and `endPeriod`; and Congress.gov's `congress`,
`bill_type`, `introduced_from`, `introduced_to`, `introduced_date`,
`updated_from`, `updated_to`, `policy_area` and `sort`.

## RPC methods

The contract is `contract/gossamer-rpc-1.json`. Every method takes only its
documented parameters (`additionalProperties: false`); forbidden arguments
such as `cache_dir`, `key_file`, `config_file`, `allow_private_addresses` or
`output_path` return `-32602`.

| Method | Purpose |
|---|---|
| `gossamer.status` | Liveness, plugin folders and limits, the five areas, search provider key status and every source with its options, key names and `has_key` (never the value). |
| `gossamer.route` | Classify a `query` into `{area, provider}` with the library's classifier and the area's default source; `area` and `provider` are null for a general question. No network. |
| `gossamer.search` | Web search: `query`, `provider`, `max_results`, `search_only`, `depth`, `max_tokens`. `search_only=true` returns the hit array (or the guard/fallback envelope); `search_only=false` returns the research plan `{topic, depth, provider, sources, count, dropped_dupes}`. Browser engines are refused clearly; no browser mode exists. |
| `gossamer.research` | Search one catalogued source (`provider`) or one to four same-area sources (`providers`) merged and deduplicated with the library's `research_merge::merge_scholarly_records`: `{providers, results, errors}`. One failing provider still succeeds with its error listed; all failing fails. `query` may be blank when a provider option is set. Unknown option names are refused by name. |
| `gossamer.inspect` | Read a web page as Markdown (`max_tokens`, 0 = no token limit, 0 by default), or structured metadata/tables/links enriched with `url`, `final_url`, `http_status`, `content_type` and `follow_up_links`. Answers stay paged by the library's default character limit; when `max_tokens` is set, the character budget is raised so `max_tokens` decides the cut. `store: true` writes the full Markdown and page resources into a fresh `extracts/` staging folder even when `query` or `offset` shortens the answer, and returns `stored` and `staging_folder`. |
| `gossamer.extract` | Extract text and tables from an http(s) `url` or an absolute local `file`. Both plain and structured answers carry `bytes`, `format`, `resolved`, `final_url` and `content_type`, built from the extraction and store answers without a second download: URL `bytes` is the stored original's size or the structured payload's `file_size_bytes` (else null); `format` comes from the stored original's first bytes or from content type and file name; `final_url` and `content_type` come from the library answer or its store call. For a cached answer, `bytes`, `final_url` and `content_type` can be null. Local files keep their size from the file system. The library's text limit is derived from the plugin's `max_output_chars`, including JSON escaping, so long documents come back shortened with a marker instead of failing the output limit. Always-present `truncated` is true exactly when the library shortened the text or shrank a structured answer; `total_chars` is included when known without extra work. `pages` with `structured` behaves as in Silk `web.rs` (pages wins: plain page text with `structured: null`). Each `store: true` call gets a fresh `extracts/` staging folder and returns `staging_folder` plus `stored`. |
| `gossamer.check` | Check links (`status` or `content` mode). |
| `gossamer.download` | Download a file into a fresh folder in `downloads/` (`resume` reuses its folder) and return its path and report, always including `resumed` and `attempts` (`[{url, error: string|null}]`); failed downloads put the same fields in their error data. A broken resume keeps its staging folder and partial file for the next `resume`. Default limit 32 MiB (`max_download_bytes`). |
| `gossamer.locate_pdf` | Find open-access PDF addresses for a DOI. |
| `gossamer.discover` | Discover feeds and sitemaps for a site. |
| `gossamer.crawl` | Crawl a small focused part of a site. |
| `gossamer.cite` | Format citations from `results` (DOIs, http(s) addresses or JSON records) and local PDFs listed in `files`. |

Web address fields accept http(s) only and refuse local paths and other
schemes; local files require absolute paths in dedicated file fields. The
contract's `library` value is the linked library's `USER_AGENT`.

## Building and testing

```sh
cargo build -p gossamer-plugin
cargo test -p gossamer-plugin
cargo clippy -p gossamer-plugin --all-targets -- -D warnings
cargo fmt --all --check
cargo deny check
```

Regenerate the committed contract and declarations after changing either
builder:

```sh
GOSSAMER_BLESS=1 cargo test -p gossamer-plugin --test contract
GOSSAMER_BLESS=1 cargo test -p gossamer-plugin --test declarations
```

Tests use only temporary folders and local test servers: no live calls, keys
or redirects run in CI. Test folders delete themselves when each test ends;
the shared test home is removed at process exit. They cover the contract and
drift checks, all 28 catalogue sources in the five research dropdowns and
their `show_when` options, status areas/source options/search-provider key
status, offline routing, multi-provider research merging and partial
failures, both search result shapes and browser-engine refusal, inspect and
extract storing with fresh folders and max_tokens, long-text extraction and
page reading without silent cuts, download attempts/resumed
and broken-resume retention, startup cleanup of both staging roots, a
local-server answer from every RPC method checked against its contract result
schema, cancellation, time and size limits, private address refusal from
plugin settings, standalone `serve` transport, node computes for the general
and research nodes, paper-list deduplication and refusal, batch downloads with
PDF validation and per-file timers, and BibTeX export/overwrite rules. A live
source check is done by hand before a release, never in CI.

## Release notes

Version `0.1.0` is prepared for tag `gossamer-v0.1.0`; the release workflow
builds `gossamer-plugin` on Windows, Linux and macOS with manifest version
checking, staged archives (`weave-plugin.toml`, `bin/gossamer-plugin`, license
files), archive integrity smoke tests and the matching
`packaging/plugins.json` entry (`contracts`: `weave-node` 2.0 and
`gossamer-rpc` 1.0, no `requires`).
