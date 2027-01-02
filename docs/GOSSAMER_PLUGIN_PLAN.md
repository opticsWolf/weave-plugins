# Gossamer as a Weave plugin: plan

**Status:** approved 2027-01-02; library 0.15.1 and plugin 0.1.0 released 2027-01-02
**Written:** 2027-01-02, from `gossamer-web` 0.14.0 (`ad7cdd0`), Silk 0.7.5 and Craie 0.3.1
**Builds on:** `rust/FINDINGS_REVIEW_RUST_GAPS_PLAN.md` in the gossamer repository (its items are called G1 to G5 here)

## Goal

A fifth plugin set, `opticswolf/gossamer`, next to Craie, Embroider, Bobine and Brocart:

- web nodes that work in any graph, without an agent;
- one `gossamer.*` RPC namespace that Silk and other plugins call;
- Silk without Gossamer inside. Its six web tools keep their names and call the plugin.

## What the Rust part can do today

Checked by reading the code and by one small live request per source with the 0.14.0 program. Keyed sources were only read, not called.

**The tools work.** Search, page reading, link checks, feed and sitemap discovery, crawling and finding open-access PDFs all answered. Private addresses were refused.

**Research sources** (22 without a key were tried once or twice):

| Result | Sources |
|---|---|
| Work (11) | OpenAlex, Crossref, arXiv, Zenodo, Hugging Face models, HUDOC, Open Legal Data, Federal Register, Frankfurter, CoinGecko, Open-Meteo |
| Fail in Rust, work in Python (6) | Yahoo, Eurostat, Bundesbank, eCFR, GovInfo, Google Patents |
| Fail in both (5) | Semantic Scholar (shared limit without a key), CourtListener (now answers 401), BIS (503), Hugging Face papers, Overpass |
| Need a key, read only (6) | EPO, PatentsView, Lens, KIPRIS, Alpha Vantage, Congress |

Silk's own note that most sources "ship in the Python toolbox" is out of date: the requests are in Rust now. But they are in the **program** (`src/frontend/units/`, about 6,500 lines), not in the **library** that Silk or a plugin can link.

### Findings that are not in the gaps plan

| ID | Finding | Where |
|---|---|---|
| N1 | The tool bodies are private to the programs. They take command-line arguments, print, and return an exit code. | `frontend/units/*` |
| N2 | `search` and `crawl` start their own program again (`current_exe`). Inside a plugin that would start the plugin. `gossamer-mcp` starts the `gossamer` program for most tools. | `search.rs`, `crawl.rs`, `gossamer-mcp.rs` |
| N3 | Lens sends no search text at all, and sends its key as the `User-Agent` instead of in `Authorization`. | `research.rs`, `lens` |
| N4 | PatentsView sends its key in the `User-Agent` instead of `X-Api-Key`. | `research.rs`, `patentsview` |
| N5 | EPO asks for key and secret but never logs in with them, so no search can succeed. | `research.rs`, `epo` |
| N6 | GovInfo and Google Patents always return an error, also with a key or a valid patent number. | `research.rs` |
| N7 | Eurostat runs into its 20-second limit on a normal dataset, Bundesbank answers 406, eCFR does not find title 40, and Yahoo answered 429 twice. Python succeeded on all four. Causes still to be found. | `research.rs` |
| N8 | `discovery::fetch_text` follows redirects without checking each new address. G4 names only the downloader. | `discovery.rs` |
| N9 | **Silk is affected by G4 today.** A `web_download` that resumes uses `download_range_bytes`, which follows redirects without checking them. A public address could lead it to a private one. A normal download is checked at every step. | Silk `web.rs`, `download` |

## Design

### Who does what

| Gossamer library | Gossamer plugin | Silk |
|---|---|---|
| all web work, as functions that return data | nodes, RPC, shared cache and rate limits, keys | asking the person, risk levels, files and folders |
| address checks on every request and redirect | its own setting for private addresses | the six tools as thin calls |

The plugin links the library. It does not start `gossamer-mcp`: each call would start two or more programs, could not be stopped, and would return text instead of data.

### Nodes, first version

| Node | In | Out |
|---|---|---|
| Web Search | query, engine, number of results | results, first address |
| one node per area, see below | query, provider (dropdown), number of results | records, which sources failed and why |
| Read Web Page | address, question (optional) | Markdown, links, title |
| Download File | address, folder | file path |
| Find Paper | DOI | open-access PDF addresses |
| Check Links | addresses | which work |

**Research: one node per area, the provider is a dropdown.** Every source of the list is in, none is left out:

| Node | Providers in the dropdown |
|---|---|
| Scholarly Research | OpenAlex, Crossref, arXiv, Semantic Scholar, Zenodo, Hugging Face models, Hugging Face papers |
| Legal Research | CourtListener, eCFR, Federal Register, Congress, GovInfo, Open Legal Data, HUDOC |
| Patent Research | EPO, KIPRIS, PatentsView, Lens, Google Patents |
| Finance and Economics | Yahoo, Frankfurter, Eurostat, Bundesbank, BIS, CoinGecko, Alpha Vantage |
| Weather and Places | Open-Meteo, Overpass |

The dropdown comes from the library's own table, so a new source needs no change in a node. A source that needs a key says so in the dropdown, and without the key the node names the key that is missing. Where a provider takes more than a text (a date range, a patent number, a dataset), the node shows that setting only for that provider.

Later: Crawl Site, Find Feeds, Citations.

There is no node for reading documents. Download File followed by Bobine's Document Converter already does that, with images. Silk's `extract_document` tool stays, as an RPC.

A web node sends something only when it is triggered, never because a graph was opened or a setting changed. Craie's Create Issue works the same way.

### RPC

`gossamer.search`, `research`, `inspect`, `extract`, `check`, `download`, `locate_pdf`, `discover`, `crawl`, `cite` and `status`, described in a contract file `gossamer-rpc-1.json` that Silk keeps a copy of, as with Craie. Standalone use is `gossamer-plugin serve` over stdio, so `silk-cli` keeps its web tools.

### Rules that must hold

1. Every address and every redirect is checked in the library. Private addresses can be allowed only in the plugin's own settings, never by an RPC argument or a graph.
2. Silk asks before a call, as today. A plugin call is not a way around a question.
3. Downloads for an agent go to a staging folder of the plugin. Silk then moves the file through its own sandbox checks. The plugin never receives a target folder from an agent.
4. Keys come from the environment or Gossamer's key file. They are never in a graph, an RPC answer, an error or a log.
5. A call can be cancelled, and has size and time limits.
6. Cache and rate limits are shared by all callers, in the plugin's own folder, never in a project.

## Steps

| Step | Repository | What | Needs |
|---|---|---|---|
| 0 | Silk | Close N9 now: resume only without redirects, otherwise download again from the start | nothing |
| 1 | gossamer | G4, N8: one checked transport for everything | nothing |
| 2 | gossamer | N1, N2: move the tool bodies into the library. The programs become thin. The existing 77 replay cases must stay the same | 1 |
| 3 | gossamer | P0 and G1 to G3, then N3 to N7: the sources. Release 0.15 | 2 |
| 4 | weave-plugins | The plugin: RPC, contract, `status`, the nodes, docs, CI, release 0.1.0 | 3 |
| 5 | Silk | The six tools call the plugin, `gossamer-web` is removed, `opticswolf/gossamer` becomes required | 4, and the work on coding agents and worker questions merged |
| 6 | weave-plugins | Crawl, feeds, citations | 4 |

Steps 1 to 3 are also useful without the plugin: the `gossamer` program gets the same fixes.

**G5 (own browser out, installed Edge or Chrome in) is not needed for this.** The first version reads pages without a browser, as Silk does today. G5 can follow at any time and then reaches the plugin with a normal update. It should not run at the same time as step 2, because both change the same files.

Step 3 is complete when every source in the table above is implemented. A source that is down or refuses callers at the moment stays in the list, and its node says what the source answered.

## Tests

- Library: local test servers only. A redirect to a private address is refused in every path. Keys are in the right header. The replay cases pass.
- Plugin: every RPC against a local server, cancel, limits, no key in any answer. One small live check by hand before a release, not in CI.
- Silk: the contract copy matches, refused questions send nothing, a staged file outside the sandbox is refused, a missing plugin gives a clear message.

## Risks

- **Step 2 is the largest.** The code was written to match the Python program to the character. Moving it must not change its output.
- **Silk without the plugin has no web tools.** Making it required, and a clear message, cover that.
- **Free sources change.** Two of the five that fail in both versions had started to require a key or limit callers. That is the reason for a plugin with its own releases.

## Decisions (2027-01-02)

1. **Sources:** all of them, one node per area with the provider as a dropdown.
2. **Programs:** `gossamer` and `gossamer-mcp` stay as they are for other programs.
3. **Step 0:** done in Silk 0.7.6.
