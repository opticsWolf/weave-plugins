// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Node declarations on `weave-declaration-2`.
//!
//! Every declaration is built here in Rust, so the research nodes come from
//! the library's catalogue (`gossamer::sources::research_sources`) rather than
//! a second hand-written list. The committed files under `declarations/` are
//! generated from this module; `tests/declarations.rs` fails when they differ.

use gossamer::sources::{research_sources, ResearchSource, SourceOption};
use serde_json::{json, Value as Json};

/// The crate name written into every declaration's `module` field.
pub const MODULE: &str = env!("CARGO_PKG_NAME");

/// One research area's node identity (the provider list itself comes from the
/// library catalogue at build/run time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AreaDef {
    /// Catalogue area id.
    pub area: &'static str,
    /// Node kind.
    pub kind: &'static str,
    /// Node display name, exactly as planned.
    pub name: &'static str,
    /// Meta subclass.
    pub subclass: &'static str,
    /// Icon name.
    pub icon: &'static str,
    /// Node summary.
    pub summary: &'static str,
    /// Node description before the catalogue provider list.
    pub description: &'static str,
}

/// The five research areas, in node/manifest order.
pub const AREAS: [AreaDef; 5] = [
    AreaDef {
        area: "scholarly",
        kind: "gossamer.research_scholarly",
        name: "Scholarly Research",
        subclass: "Scholarly",
        icon: "list-search",
        summary: "Search scholarly works, papers and datasets through a chosen source.",
        description: "Searches one scholarly source and returns its records.",
    },
    AreaDef {
        area: "legal",
        kind: "gossamer.research_legal",
        name: "Legal Research",
        subclass: "Legal",
        icon: "list-check",
        summary: "Search case law, regulations and government publications through a chosen source.",
        description: "Searches one legal source and returns its records.",
    },
    AreaDef {
        area: "patent",
        kind: "gossamer.research_patent",
        name: "Patent Research",
        subclass: "Patent",
        icon: "file-text",
        summary: "Search patents and patent publications through a chosen source.",
        description: "Searches one patent source and returns its records.",
    },
    AreaDef {
        area: "financial",
        kind: "gossamer.research_finance",
        name: "Finance and Economics",
        subclass: "Finance",
        icon: "database",
        summary: "Search rates, market data and economic statistics through a chosen source.",
        description: "Searches one finance or economics source and returns its records.",
    },
    AreaDef {
        area: "geo",
        kind: "gossamer.research_weather",
        name: "Weather and Places",
        subclass: "Places",
        icon: "compass",
        summary: "Search places, weather and map features through a chosen source.",
        description: "Searches one weather or places source and returns its records.",
    },
];

/// The research node definition for a kind, if the kind is planned.
pub fn area_by_kind(kind: &str) -> Option<&'static AreaDef> {
    AREAS.iter().find(|entry| entry.kind == kind)
}

const CAPABILITIES: [&str; 3] = ["fs", "net", "threads"];

/// A parsed declaration with its module set and its state signature computed.
pub fn finalize(mut decl: Json) -> Json {
    decl["module"] = Json::String(MODULE.to_string());
    weave_node::finalize_declaration(decl)
}

/// The general node kinds.
pub const GENERAL_KINDS: [&str; 7] = [
    "gossamer.web_search",
    "gossamer.read_web_page",
    "gossamer.download_file",
    "gossamer.find_paper",
    "gossamer.check_links",
    "gossamer.paper_list",
    "gossamer.export_bibtex",
];

fn exec_input() -> Json {
    json!({
        "name": "exec_in",
        "type": "exec",
        "required": false,
        "shape_hint": "a trigger",
        "description": "Wire a trigger here to run the node."
    })
}

fn input(name: &str, kind: &str, fallback: Option<&str>, shape: &str, description: &str) -> Json {
    let mut port = json!({
        "name": name,
        "type": kind,
        "shape_hint": shape,
        "description": description,
    });
    if let Some(fallback) = fallback {
        port["fallback"] = Json::String(format!("control:{fallback}"));
    }
    port
}

fn output(name: &str, kind: &str, description: &str) -> Json {
    json!({"name": name, "type": kind, "description": description})
}

fn text_control(name: &str, label: &str, description: &str) -> Json {
    json!({
        "kind": "text",
        "name": name,
        "label": label,
        "description": description,
        "role": "BIDIRECTIONAL",
        "datatype": "string",
        "default": "",
        "debounce_ms": 300
    })
}

fn multiline_text_control(name: &str, label: &str, description: &str) -> Json {
    let mut control = text_control(name, label, description);
    control["multiline"] = Json::Bool(true);
    control
}

fn int_control(name: &str, label: &str, description: &str, default: i64, min: i64, max: i64) -> Json {
    json!({
        "kind": "int",
        "name": name,
        "label": label,
        "description": description,
        "role": "BIDIRECTIONAL",
        "datatype": "int",
        "default": default,
        "minimum": min,
        "maximum": max,
        "step": 1,
        "debounce_ms": 0
    })
}

fn bool_control(name: &str, label: &str, description: &str, default: bool) -> Json {
    json!({
        "kind": "bool",
        "name": name,
        "label": label,
        "description": description,
        "role": "BIDIRECTIONAL",
        "datatype": "bool",
        "default": default,
        "text": label,
        "debounce_ms": 0
    })
}

fn path_control(
    name: &str,
    label: &str,
    description: &str,
    datatype: &str,
    mode: &str,
    filters: &[&str],
) -> Json {
    let mut control = json!({
        "kind": "path",
        "name": name,
        "label": label,
        "description": description,
        "role": "BIDIRECTIONAL",
        "datatype": datatype,
        "default": "",
        "mode": mode,
        "debounce_ms": 300
    });
    if !filters.is_empty() {
        control["filters"] = json!(filters);
    }
    control
}

fn separator() -> Json {
    json!({"kind": "separator"})
}

fn status_display(description: &str) -> Json {
    json!({
        "kind": "display",
        "name": "status",
        "label": "Status",
        "description": description,
        "role": "DISPLAY",
        "datatype": "string",
        "persisted": false,
        "default": "—"
    })
}

// One positional argument per declaration field keeps each node declaration
// readable as a table; the fields themselves are fixed by weave-declaration-2.
#[allow(clippy::too_many_arguments)]
fn base(
    kind: &str,
    name: &str,
    subclass: &str,
    summary: &str,
    description: &str,
    tags: &[&str],
    aliases: &[&str],
    icon: &str,
    net: bool,
    writes_fs: bool,
    inputs: Vec<Json>,
    outputs: Vec<Json>,
    controls: Vec<Json>,
) -> Json {
    let effects = if writes_fs {
        json!({
            "reads": ["fs"],
            "writes": ["fs"],
            "net": net,
            "deterministic": false,
            "cost": if net { "expensive" } else { "moderate" }
        })
    } else {
        json!({
            "reads": ["fs"],
            "writes": [],
            "net": net,
            "deterministic": false,
            "cost": "moderate"
        })
    };
    json!({
        "format": "weave-declaration-2",
        "kind": kind,
        "module": MODULE,
        "language": "rust",
        "provider": "process",
        "meta": {
            "name": name,
            "class": "Gossamer",
            "subclass": subclass,
            "summary": summary,
            "description": description,
            "tags": tags,
            "aliases": aliases,
            "icon": icon,
            "title": name,
            "version": 1
        },
        "execution": "threaded_manual",
        "effects": effects,
        "capabilities": if net { json!(CAPABILITIES) } else { json!(["fs", "threads"]) },
        "ports": {"inputs": inputs, "outputs": outputs},
        "controls": controls,
        "examples": [],
        "state": {"api": 1}
    })
}

fn web_search_declaration() -> Json {
    base(
        "gossamer.web_search",
        "Web Search",
        "Web",
        "Search the web and return the matching pages and the first address.",
        "Searches the web and returns the matching pages (address, title and snippet) and the first address. Runs only when you trigger it.",
        &["gossamer", "web", "search"],
        &["web_search", "search_web", "gossamer_web_search"],
        "search",
        true,
        false,
        vec![
            exec_input(),
            input("query", "string", Some("query"), "the search words", "What to search for. Required."),
            input(
                "engine",
                "string",
                Some("engine"),
                "a search engine name",
                "Search engine to use. Empty uses DuckDuckGo; other engines need their own keys in the plugin's gossamer.json.",
            ),
            input(
                "max_results",
                "int",
                Some("max_results"),
                "a whole number from 0 to 100",
                "Most results to return.",
            ),
        ],
        vec![
            output("results", "list", "The matching pages, best first, each with address, title and snippet."),
            output("first_url", "string", "The first result's address, or empty when there were no results."),
        ],
        vec![
            text_control("query", "Query", "What to search for."),
            text_control(
                "engine",
                "Engine",
                "Search engine to use. Empty uses DuckDuckGo; other engines need their own keys in the plugin's gossamer.json.",
            ),
            int_control("max_results", "Number of results", "Most results to return.", 5, 0, 100),
            separator(),
            status_display("How many results came back, or why the search failed."),
        ],
    )
}

fn read_web_page_declaration() -> Json {
    base(
        "gossamer.read_web_page",
        "Read Web Page",
        "Web",
        "Read a web page as Markdown with its links and title.",
        "Fetches one web page and returns its text as Markdown, its links and its title. A question keeps only the sections that answer it. Runs only when you trigger it.",
        &["gossamer", "web", "page", "markdown"],
        &["read_web_page", "read_page", "inspect_page", "gossamer_read_page"],
        "file-text",
        true,
        false,
        vec![
            exec_input(),
            input(
                "address",
                "string",
                Some("address"),
                "the page's absolute http(s) address",
                "The web page to read. Required.",
            ),
            input(
                "question",
                "string",
                Some("question"),
                "an optional question",
                "Optional: what you want to know from the page. Only the sections that answer it are kept.",
            ),
        ],
        vec![
            output("markdown", "string", "The page's text as Markdown."),
            output("links", "list", "Links on the page as a JSON list of {url, title}."),
            output("title", "string", "The page's title, or empty when it has none."),
        ],
        vec![
            text_control("address", "Address", "The web page to read."),
            text_control(
                "question",
                "Question",
                "Optional: what you want to know from the page. Only the sections that answer it are kept.",
            ),
            separator(),
            status_display("How much text was read and from which page, or why it failed."),
        ],
    )
}

fn download_file_declaration() -> Json {
    let address_description = "One web address, several addresses (one per line or a list), or paper records from Scholarly Research or Paper List. A record uses its PDF address when present, otherwise looks up its DOI, and saves as 'year - first author - title.pdf'. One plain address downloads exactly as before.";
    base(
        "gossamer.download_file",
        "Download File",
        "Web",
        "Download files or papers into a folder, without duplicates.",
        "Downloads one address, a list of addresses, or paper records into the folder you choose. Paper records use their PDF address or a DOI lookup, are saved as readable PDF file names, and already present papers are skipped without a request. One failure does not stop the rest; each paper gets its own time limit. Runs only when you trigger it.",
        &["gossamer", "web", "download", "file", "paper", "pdf"],
        &["download_file", "download", "gossamer_download"],
        "file-text",
        true,
        true,
        vec![
            exec_input(),
            input(
                "address",
                "string",
                Some("address"),
                "an http(s) address, a list of addresses, or paper records",
                address_description,
            ),
            input(
                "folder",
                "dirpath",
                Some("folder"),
                "a folder on this computer",
                "Where to save the files. Required.",
            ),
            input(
                "list_file",
                "filepath",
                Some("list_file"),
                "the paper list .json file to update",
                "Optional: a paper list file (normally wired from Paper List). Each saved paper's file is written back there through the same guarded update.",
            ),
            input(
                "max_files",
                "int",
                Some("max_files"),
                "a whole number from 1 to 1000",
                "Most files to try in one run (default 50). The status says when the limit stopped the run.",
            ),
        ],
        vec![
            output("file", "filepath", "The first saved or already present file's path, or empty when none."),
            output("files", "list", "Every saved or already present file's path, in order."),
            output("records", "list", "The input paper records with their saved file path added."),
            output(
                "failures",
                "list",
                "One entry per failed paper or address with title, doi, reason and message; one failure never stops the rest.",
            ),
        ],
        vec![
            multiline_text_control("address", "Address", address_description),
            path_control(
                "folder",
                "Folder",
                "Where to save the files. Required.",
                "dirpath",
                "folder",
                &[],
            ),
            path_control(
                "list_file",
                "Paper list file",
                "Optional: update this paper list file after each saved paper (normally wired from Paper List).",
                "filepath",
                "save_file",
                &["Paper list (*.json)", "All Files (*)"],
            ),
            int_control(
                "max_files",
                "Maximum files",
                "Most files to try in one run. The status says when the run stopped at the limit.",
                50,
                1,
                1000,
            ),
            separator(),
            status_display("Progress such as '7 of 20', totals, skipped papers, failures, and whether the per-run limit stopped the run."),
        ],
    )
}

fn find_paper_declaration() -> Json {
    base(
        "gossamer.find_paper",
        "Find Paper",
        "Web",
        "Find open-access PDF addresses for a DOI.",
        "Looks up a DOI and returns the addresses of open-access PDF copies it finds. Runs only when you trigger it.",
        &["gossamer", "web", "paper", "doi", "pdf"],
        &["find_paper", "locate_pdf", "open_access_pdf", "gossamer_find_paper"],
        "file-text",
        true,
        false,
        vec![
            exec_input(),
            input(
                "doi",
                "string",
                Some("doi"),
                "a DOI such as 10.1234/example",
                "The DOI to look up. Required.",
            ),
        ],
        vec![output("pdf_urls", "list", "Open-access PDF addresses found for the DOI, as a JSON list of strings.")],
        vec![
            text_control("doi", "DOI", "The DOI to look up, such as 10.1234/example."),
            separator(),
            status_display("How many PDF addresses were found, or that none were found, or why the lookup failed."),
        ],
    )
}

fn check_links_declaration() -> Json {
    base(
        "gossamer.check_links",
        "Check Links",
        "Web",
        "Check which web addresses work.",
        "Probes each web address and reports whether it answers. Returns the full result for every address and the list of addresses that work. Runs only when you trigger it.",
        &["gossamer", "web", "links", "check"],
        &["check_links", "check_sources", "link_checker", "gossamer_check_links"],
        "list-check",
        true,
        false,
        vec![
            exec_input(),
            input(
                "addresses",
                "string",
                Some("addresses"),
                "web addresses, one per line, or a list of addresses",
                "The addresses to check: one per line, or a list from another node (at most 20). A list may hold strings or objects with a url field, so Web Search results or Read Web Page links wire in directly. Required.",
            ),
        ],
        vec![
            output("results", "list", "One result per address: its URL, status, whether it is alive, HTTP status and any error."),
            output("working", "list", "The addresses that answered, as a JSON list of strings."),
        ],
        vec![
            multiline_text_control(
                "addresses",
                "Addresses",
                "Web addresses to check, one per line (or wire in a list of addresses or {url} objects). At most 20.",
            ),
            separator(),
            status_display("How many addresses work out of how many were checked."),
        ],
    )
}

fn paper_list_declaration() -> Json {
    base(
        "gossamer.paper_list",
        "Paper List",
        "Papers",
        "Keep a readable JSON list of papers without duplicates.",
        "Reads a readable .json paper list, or adds paper records from Scholarly Research or another node. Papers are deduplicated by DOI in any spelling, by arXiv number in any version, or by normalised title, year and first author. Existing entries only gain empty fields; user fields and unknown fields stay. Writes safely beside the file and guards against concurrent runs. Runs only when you trigger it.",
        &["gossamer", "paper", "list", "library", "json"],
        &["paper_list", "library", "reading_list", "gossamer_paper_list"],
        "list",
        false,
        true,
        vec![
            exec_input(),
            input(
                "records",
                "list",
                None,
                "a paper record or a list of paper records",
                "Optional: a record or list from Scholarly Research or another node to add. Without records the list file is only read.",
            ),
            input(
                "paper_list_file",
                "filepath",
                Some("paper_list_file"),
                "a .json paper list file",
                "The paper list file to read or create. Required.",
            ),
            input(
                "tag",
                "string",
                Some("tag"),
                "an optional tag",
                "Optional tag added to newly added papers only; existing papers keep their tags.",
            ),
            input(
                "note",
                "string",
                Some("note"),
                "an optional note",
                "Optional note added to newly added papers that have no note yet.",
            ),
        ],
        vec![
            output("papers", "list", "All papers in the list as JSON records; a stored PDF that is missing is marked missing without being removed."),
            output("added", "list", "The papers newly added by this run."),
            output("list_file", "filepath", "The paper list file's path."),
            output("number", "int", "How many papers the list contains."),
        ],
        vec![
            path_control(
                "paper_list_file",
                "Paper list file",
                "The .json paper list to read or create. Required.",
                "filepath",
                "save_file",
                &["Paper list (*.json)", "All Files (*)"],
            ),
            text_control("tag", "Tag", "Optional tag added to newly added papers only."),
            multiline_text_control("note", "Note", "Optional note added to newly added papers that have no note yet."),
            separator(),
            status_display("How many papers the list holds, how many were added, or why the file was refused."),
        ],
    )
}

fn export_bibtex_declaration() -> Json {
    base(
        "gossamer.export_bibtex",
        "Export BibTeX",
        "Papers",
        "Export records or a paper list as BibTeX, offline.",
        "Formats paper records or Paper List papers as BibTeX with the Gossamer library's citation tool, offline. The text is returned and is optionally saved to a file; an existing file is only overwritten when it was written by Export BibTeX or overwriting is turned on. Runs only when you trigger it.",
        &["gossamer", "paper", "bibtex", "citation", "export"],
        &["export_bibtex", "bibtex", "export_bibliography", "gossamer_export_bibtex"],
        "file-text",
        false,
        true,
        vec![
            exec_input(),
            input(
                "records",
                "list",
                None,
                "paper records or Paper List papers",
                "The records or Paper List papers to export as BibTeX. Required.",
            ),
            input(
                "save_file",
                "filepath",
                Some("save_file"),
                "an optional .bib file to save",
                "Optional: where to save the BibTeX. Leave empty to return the text only.",
            ),
            input(
                "allow_overwrite",
                "bool",
                Some("allow_overwrite"),
                "true or false",
                "Allow replacing an existing file that was not written by Export BibTeX. Off by default.",
            ),
        ],
        vec![
            output("text", "string", "The BibTeX text from the library's citation tool."),
            output("file", "filepath", "Where the BibTeX was saved, or empty when no file was saved."),
        ],
        vec![
            path_control(
                "save_file",
                "Save file",
                "Optional: where to save the BibTeX. Leave empty to return the text only.",
                "filepath",
                "save_file",
                &["BibTeX (*.bib)", "All Files (*)"],
            ),
            bool_control(
                "allow_overwrite",
                "Overwrite existing file",
                "Allow replacing an existing file that was not written by Export BibTeX. Off by default.",
                false,
            ),
            separator(),
            status_display("How many records were exported and where the BibTeX was saved, or why it was refused."),
        ],
    )
}

/// Turn a catalogue option name into a plain label (`startPeriod` ->
/// `Start period`, `bill_type` -> `Bill type`).
pub fn humanize_option(name: &str) -> String {
    let mut out = String::new();
    let mut previous_lower = false;
    for ch in name.chars() {
        if ch == '_' || ch == '-' {
            if !out.ends_with(' ') {
                out.push(' ');
            }
            previous_lower = false;
        } else {
            if ch.is_ascii_uppercase() && previous_lower && !out.ends_with(' ') {
                out.push(' ');
            }
            out.push(ch);
            previous_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        }
    }
    let trimmed = out.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => name.to_string(),
    }
}

/// The dropdown label for one catalogue source: short, so it fits in a node.
/// The exact key names stay in [`provider_doc`] and in missing-key messages.
pub fn provider_label(source: &ResearchSource) -> String {
    if source.requires_key {
        format!("{} (key needed)", source.name)
    } else {
        source.name.to_string()
    }
}

/// One source in prose for node descriptions, keeping the required key names.
fn provider_help_hint(source: &ResearchSource) -> String {
    if source.requires_key {
        if source.key_names.is_empty() {
            format!("{} (needs a key)", source.name)
        } else {
            format!("{} (needs {})", source.name, source.key_names.join(", "))
        }
    } else {
        source.name.to_string()
    }
}

/// The dropdown documentation for one catalogue source: its description, key
/// hints and optional settings, all from the catalogue.
pub fn provider_doc(source: &ResearchSource) -> String {
    let mut parts = Vec::new();
    let description = source.description.trim();
    if !description.is_empty() {
        parts.push(format!("{}.", description.trim_end_matches('.')));
    }
    if source.requires_key {
        if source.key_names.is_empty() {
            parts.push("Requires a key.".to_string());
        } else {
            let plural = if source.key_names.len() > 1 { "s" } else { "" };
            parts.push(format!("Requires key{plural}: {}.", source.key_names.join(", ")));
        }
    } else {
        parts.push("No key needed.".to_string());
    }
    if !source.optional_keys.is_empty() {
        parts.push(format!("Optional settings: {}.", source.optional_keys.join(", ")));
    }
    parts.join(" ")
}

struct OptionAggregate {
    option: SourceOption,
    providers: Vec<&'static str>,
    helps: Vec<String>,
}

fn option_control(aggregate: OptionAggregate) -> Json {
    let option = aggregate.option;
    let mut help: Vec<String> = aggregate.helps.into_iter().filter(|text| !text.trim().is_empty()).collect();
    if help.is_empty() {
        help.push(format!("Provider-specific setting for {}.", aggregate.providers.join(", ")));
    }
    let description = help.join("; ");
    let label = humanize_option(option.name);
    let mut control = match option.kind {
        "integer" | "int" => {
            let default =
                option.default.and_then(|value| value.parse::<i64>().ok()).map_or(Json::Null, Json::from);
            json!({
                "kind": "int",
                "name": option.name,
                "label": label,
                "description": description,
                "role": "INTERNAL",
                "datatype": "int",
                "default": default,
                "minimum": -2_147_483_647,
                "maximum": 2_147_483_647,
                "step": 1,
                "debounce_ms": 0
            })
        }
        "number" | "float" => {
            let default =
                option.default.and_then(|value| value.parse::<f64>().ok()).map_or(Json::Null, Json::from);
            json!({
                "kind": "float",
                "name": option.name,
                "label": label,
                "description": description,
                "role": "INTERNAL",
                "datatype": "float",
                "default": default,
                "minimum": -1e9,
                "maximum": 1e9,
                "step": 1.0,
                "decimals": 3,
                "debounce_ms": 0
            })
        }
        "boolean" | "bool" => {
            let default = option
                .default
                .map(|value| matches!(value, "true" | "True" | "1"))
                .map_or(Json::Null, Json::Bool);
            json!({
                "kind": "bool",
                "name": option.name,
                "label": label,
                "description": description,
                "role": "INTERNAL",
                "datatype": "bool",
                "default": default,
                "text": label,
                "debounce_ms": 0
            })
        }
        _ => json!({
            "kind": "text",
            "name": option.name,
            "label": label,
            "description": description,
            "role": "INTERNAL",
            "datatype": "string",
            "default": option.default.unwrap_or(""),
            "debounce_ms": 300
        }),
    };
    control["show_when"] = json!({
        "control": "provider",
        "values": aggregate.providers
    });
    control
}

fn research_declaration(area: &AreaDef) -> Json {
    let providers: Vec<&ResearchSource> =
        research_sources().iter().filter(|source| source.area == area.area).collect();
    let choices: Vec<Json> = providers
        .iter()
        .map(|source| {
            json!({
                "value": source.id,
                "label": provider_label(source),
                "doc": provider_doc(source)
            })
        })
        .collect();
    let default_provider = providers
        .iter()
        .find(|source| !source.requires_key)
        .or_else(|| providers.first())
        .map(|source| source.id)
        .unwrap_or("");
    let provider_hints: Vec<String> = providers.iter().map(|source| provider_help_hint(source)).collect();
    let description = format!(
        "{} Choose the provider from the dropdown. The choices come from the library's source catalogue: {}.",
        area.description,
        provider_hints.join("; ")
    );
    let query_description =
        "What to search for: text, or the provider's own form such as a citation, dataset, symbol or patent number. May be blank when at least one provider option is set.";
    let provider_description = format!(
        "The source to search. Defaults to {}. Each choice's help names the key it needs.",
        providers
            .iter()
            .find(|source| source.id == default_provider)
            .map(|source| source.name)
            .unwrap_or("the first source")
    );
    let provider_control = json!({
        "kind": "choice",
        "name": "provider",
        "label": "Provider",
        "description": provider_description,
        "role": "BIDIRECTIONAL",
        "datatype": "string",
        "default": default_provider,
        "options": choices,
        "debounce_ms": 0
    });

    let mut aggregates: Vec<OptionAggregate> = Vec::new();
    for source in &providers {
        for option in source.options {
            if let Some(existing) = aggregates.iter_mut().find(|entry| entry.option.name == option.name) {
                if !existing.providers.contains(&source.id) {
                    existing.providers.push(source.id);
                }
                if !existing.helps.iter().any(|text| text == option.help) {
                    existing.helps.push(option.help.to_string());
                }
            } else {
                aggregates.push(OptionAggregate {
                    option: *option,
                    providers: vec![source.id],
                    helps: vec![option.help.to_string()],
                });
            }
        }
    }

    let tags = ["gossamer", "research", area.area];
    let aliases = [area.area, "research"];
    let mut controls = vec![
        text_control("query", "Query", query_description),
        provider_control,
        int_control("max_results", "Number of records", "Most records to return.", 5, 0, 100),
        separator(),
    ];
    controls.extend(aggregates.into_iter().map(option_control));
    controls.push(status_display(
        "How many records came back, or which source failed and why (including a missing key name).",
    ));

    base(
        area.kind,
        area.name,
        area.subclass,
        area.summary,
        &description,
        &tags,
        &aliases,
        area.icon,
        true,
        false,
        vec![
            exec_input(),
            input("query", "string", Some("query"), "the search text or provider-specific query", query_description),
            input(
                "provider",
                "string",
                Some("provider"),
                "one of the listed provider ids",
                &format!("The source to search: {}.", provider_hints.join("; ")),
            ),
            input(
                "max_results",
                "int",
                Some("max_results"),
                "a whole number from 0 to 100",
                "Most records to return.",
            ),
        ],
        vec![
            output("records", "list", "The records the chosen source returned, as JSON objects."),
            output(
                "failures",
                "list",
                "One entry per failed search with provider, name, kind, message and any missing key names; empty when the search worked.",
            ),
        ],
        controls,
    )
}

/// Every general declaration, in manifest order.
pub fn general_raw() -> Vec<Json> {
    vec![
        web_search_declaration(),
        read_web_page_declaration(),
        download_file_declaration(),
        find_paper_declaration(),
        check_links_declaration(),
        paper_list_declaration(),
        export_bibtex_declaration(),
    ]
}

/// The five research declarations, built from the library catalogue.
pub fn research_raw() -> Vec<Json> {
    AREAS.iter().map(research_declaration).collect()
}

/// Every declaration, in manifest order.
pub fn all_raw() -> Vec<Json> {
    general_raw().into_iter().chain(research_raw()).collect()
}

/// The raw declaration for *kind* (without the computed state signature).
pub fn raw(kind: &str) -> Option<Json> {
    all_raw().into_iter().find(|declaration| declaration["kind"] == kind)
}

/// The finalized declaration for *kind*.
pub fn declaration(kind: &str) -> Json {
    finalize(raw(kind).unwrap_or_else(|| panic!("no declaration for {kind}")))
}

/// Every declaration file name and its generated text, for the drift test.
pub fn rendered_files() -> Vec<(String, String)> {
    all_raw()
        .into_iter()
        .map(|declaration| {
            let kind = declaration["kind"].as_str().unwrap_or_default().to_string();
            let mut text = serde_json::to_string_pretty(&declaration).unwrap_or_default();
            text.push('\n');
            (format!("{kind}.json"), text)
        })
        .collect()
}
