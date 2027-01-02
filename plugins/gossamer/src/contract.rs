// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! `contract/gossamer-rpc-1.json`: the method list and a JSON Schema per
//! method, generated from the method table and the parameter structs.
//!
//! Regenerate with `GOSSAMER_BLESS=1 cargo test -p gossamer-plugin --test contract`
//! or `gossamer-plugin contract > plugins/gossamer/contract/gossamer-rpc-1.json`.

use serde_json::{json, Map, Value as Json};

use crate::rpc::{self, Method};

/// The contract name and major version.
pub const CONTRACT: &str = "gossamer-rpc";
pub const CONTRACT_MAJOR: u64 = 1;

/// The committed contract file, relative to the crate.
pub const CONTRACT_PATH: &str = "contract/gossamer-rpc-1.json";

/// JSON Schema for one hint (`string`, `integer`, `number`, `boolean`,
/// `array<T>`, `object`, or `A|B` alternatives).
pub fn hint_schema(hint: &str, nullable: bool) -> Json {
    let alternatives: Vec<Json> = hint.split('|').map(|alt| single_hint(alt.trim())).collect();
    let mut schema = if alternatives.len() == 1 {
        alternatives.into_iter().next().unwrap_or_else(|| json!({}))
    } else {
        json!({"anyOf": alternatives})
    };
    if nullable {
        schema = match schema {
            Json::Object(mut object) if object.get("type").is_some_and(Json::is_string) => {
                let ty = object.remove("type").unwrap_or(Json::Null);
                object.insert("type".into(), json!([ty, "null"]));
                Json::Object(object)
            }
            Json::Object(mut object) if object.contains_key("anyOf") => {
                if let Some(Json::Array(list)) = object.get_mut("anyOf") {
                    list.push(json!({"type": "null"}));
                }
                Json::Object(object)
            }
            other => other,
        };
    }
    schema
}

fn single_hint(hint: &str) -> Json {
    if hint == "object" {
        return json!({"type": "object"});
    }
    if let Some(inner) = hint.strip_prefix("array<").and_then(|rest| rest.strip_suffix('>')) {
        return json!({"type": "array", "items": single_hint(inner)});
    }
    json!({"type": hint})
}

/// A sample value of a hint's first alternative.
pub fn hint_sample(hint: &str) -> Json {
    let first = hint.split('|').next().unwrap_or("string").trim();
    if first == "object" {
        return json!({});
    }
    if let Some(inner) = first.strip_prefix("array<").and_then(|rest| rest.strip_suffix('>')) {
        return json!([hint_sample(inner)]);
    }
    match first {
        "integer" => json!(1),
        "number" => json!(0.5),
        "boolean" => json!(true),
        _ => json!("x"),
    }
}

fn value_schema(value: &Json) -> Result<Json, String> {
    Ok(match value {
        Json::Bool(_) => json!({"type": "boolean"}),
        Json::Number(number) if number.is_i64() || number.is_u64() => json!({"type": "integer"}),
        Json::Number(_) => json!({"type": "number"}),
        Json::String(_) => json!({"type": "string"}),
        Json::Array(items) => match items.first() {
            Some(first) => json!({"type": "array", "items": value_schema(first)?}),
            None => return Err("an empty array default needs a hint".to_string()),
        },
        Json::Object(_) => json!({"type": "object"}),
        Json::Null => return Err("a null default needs a hint".to_string()),
    })
}

fn param_enum(method_name: &str, field: &str) -> Option<&'static [&'static str]> {
    match (method_name, field) {
        ("gossamer.extract", "tables_as") => Some(&["json", "markdown", "csv"]),
        ("gossamer.check", "mode") => Some(&["status", "content"]),
        ("gossamer.download", "expect_format") => Some(&["auto", "pdf"]),
        ("gossamer.cite", "style") => Some(&["bibtex", "csl-json", "apa", "mla"]),
        _ => None,
    }
}

/// Plain-language notes for parameters where the name alone is not enough.
fn param_description(method_name: &str, field: &str) -> Option<&'static str> {
    match (method_name, field) {
        ("gossamer.inspect", "url")
        | ("gossamer.discover", "url")
        | ("gossamer.crawl", "root_url") => Some("Absolute http(s) web address; anything else is refused."),
        ("gossamer.download", "source") => Some("Absolute http(s) address of the file; anything else is refused."),
        ("gossamer.download", "try_mirrors") => {
            Some("Absolute http(s) mirror addresses; anything else is refused.")
        }
        ("gossamer.crawl", "seed_urls") => Some("Absolute http(s) seed addresses; anything else is refused."),
        ("gossamer.check", "urls") => Some("Absolute http(s) web addresses; anything else is refused."),
        ("gossamer.extract", "url") => {
            Some("Absolute http(s) address of the document; anything else is refused. Provide 'url' or 'file', not both.")
        }
        ("gossamer.extract", "file") => Some(
            "Absolute path to a local file. The caller is responsible for the right to read this file. Provide 'url' or 'file', not both.",
        ),
        ("gossamer.cite", "results") => {
            Some("DOIs, absolute http(s) addresses or JSON records. Local PDF files must use 'files'.")
        }
        ("gossamer.cite", "files") => Some(
            "Absolute paths to local PDF files. The caller is responsible for the right to read these files.",
        ),
        ("gossamer.research", "query") => {
            Some("What to search for. May be blank when at least one provider option is set.")
        }
        ("gossamer.research", "provider") => {
            Some("Source id from the catalogue. Use either 'provider' or 'providers'.")
        }
        ("gossamer.research", "providers") => Some(
            "One to four source ids from the same area, merged and deduplicated with gossamer's research merge; use instead of 'provider'.",
        ),
        ("gossamer.search", "provider") => {
            Some("duckduckgo, google, bing or exa. Browser engines are refused because this plugin never starts a browser.")
        }
        ("gossamer.inspect", "max_tokens") => {
            Some("Token limit for the returned Markdown; 0 means no token limit.")
        }
        ("gossamer.inspect", "store") => {
            Some("Store the full Markdown and page resources in a fresh staging folder even when query or offset shortens the answer.")
        }
        ("gossamer.route", "query") => Some("Question or phrase to classify with gossamer's library classifier; no network is used."),
        _ => None,
    }
}

fn params_any_of(method_name: &str) -> Option<Json> {
    match method_name {
        "gossamer.extract" => Some(json!([{"required": ["url"]}, {"required": ["file"]}])),
        "gossamer.cite" => Some(json!([{"required": ["results"]}, {"required": ["files"]}])),
        "gossamer.research" => Some(json!([
            {
                "required": ["query", "provider"],
                "properties": {"provider": {"minLength": 1}}
            },
            {
                "required": ["query", "providers"],
                "properties": {"providers": {"minItems": 1, "maxItems": 4}}
            },
            {
                "required": ["provider", "options"],
                "properties": {"provider": {"minLength": 1}, "options": {"minProperties": 1}}
            },
            {
                "required": ["providers", "options"],
                "properties": {"providers": {"minItems": 1, "maxItems": 4}, "options": {"minProperties": 1}}
            }
        ])),
        _ => None,
    }
}

/// The parameter schema of one method.
pub fn params_schema(method: &Method) -> Result<Json, String> {
    let mut properties = Map::new();
    let mut required: Vec<Json> = Vec::new();
    let defaults = (method.defaults)();
    let Json::Object(fields) = defaults else {
        return Err(format!("{}: parameter defaults are not an object", method.name));
    };
    for (field, default) in fields {
        let hint = method.hints.iter().find(|(name, _)| *name == field).map(|(_, hint)| *hint);
        let mut schema = match hint {
            Some(hint) => hint_schema(hint, default.is_null()),
            None => value_schema(&default).map_err(|why| format!("{}.{field}: {why}", method.name))?,
        };
        if let Json::Object(object) = &mut schema {
            if !default.is_null() {
                object.insert("default".into(), default);
            }
            if let Some(allowed) = param_enum(method.name, &field) {
                object.insert("enum".into(), json!(allowed));
            }
            if let Some(description) = param_description(method.name, &field) {
                object.insert("description".into(), json!(description));
            }
        }
        properties.insert(field, schema);
    }
    for (name, _) in method.hints {
        if !properties.contains_key(*name) {
            return Err(format!("{}: hint for unknown field {name}", method.name));
        }
    }
    for name in method.required {
        if !properties.contains_key(*name) {
            return Err(format!("{}: required field {name} is not a parameter", method.name));
        }
        required.push(json!(name));
    }
    let mut schema = json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
    if let Some(any_of) = params_any_of(method.name) {
        schema["anyOf"] = any_of;
    }
    Ok(schema)
}

fn error_entry_schema() -> Json {
    json!({
        "type": "object",
        "required": ["provider", "kind", "message"],
        "properties": {
            "provider": {"type": "string"},
            "name": {"type": "string"},
            "area": {"type": "string"},
            "kind": {"type": "string"},
            "message": {"type": "string"},
            "missing_keys": {"type": "array", "items": {"type": "string"}},
            "retryable": {"type": "boolean"},
            "source_kind": {"type": "string"}
        }
    })
}

fn follow_up_link_schema() -> Json {
    json!({
        "type": "object",
        "required": ["title", "url", "type"],
        "properties": {
            "title": {"type": "string"},
            "url": {"type": "string"},
            "type": {"type": "string"}
        }
    })
}

fn stored_object_schema() -> Json {
    json!({
        "type": "object",
        "properties": {
            "stored": {"type": "boolean"},
            "source": {"type": "string"},
            "directory": {"type": "string"},
            "dir": {"type": "string"},
            "original": {"type": "string"},
            "markdown": {"type": "string"},
            "markdown_path": {"type": "string"},
            "bytes_path": {"type": "string"},
            "text_path": {"type": "string"},
            "chars": {"type": "integer"},
            "original_bytes": {"type": "integer"},
            "markdown_chars": {"type": "integer"},
            "content_type": {"type": ["string", "null"]},
            "resources": {"type": "object"}
        }
    })
}

fn attempts_schema() -> Json {
    json!({
        "type": "array",
        "items": {
            "type": "object",
            "required": ["url", "error"],
            "properties": {
                "url": {"type": "string"},
                "error": {"type": ["string", "null"]}
            }
        }
    })
}

fn result_schema(method: &Method) -> Json {
    match method.name {
        "gossamer.status" => json!({
            "type": "object",
            "description": "Liveness, plugin folders and limits, the five research areas, search provider availability and key status, and every research source with its options and key names (never a key value).",
            "required": [
                "ok", "engine", "version", "library", "data_dir", "cache_dir",
                "downloads_dir", "extracts_dir", "key_file", "config_file", "settings",
                "areas", "default_search_provider", "search_providers", "sources"
            ],
            "properties": {
                "ok": {"type": "boolean"},
                "engine": {"type": "string"},
                "version": {"type": "string"},
                "library": {"type": "string"},
                "data_dir": {"type": "string"},
                "cache_dir": {"type": "string"},
                "downloads_dir": {"type": "string"},
                "extracts_dir": {"type": "string"},
                "key_file": {"type": "string"},
                "config_file": {"type": "string"},
                "settings": {
                    "type": "object",
                    "required": ["allow_private_addresses", "timeout_seconds", "max_output_chars", "max_download_bytes"],
                    "properties": {
                        "allow_private_addresses": {"type": "boolean"},
                        "timeout_seconds": {"type": "number"},
                        "max_output_chars": {"type": "integer"},
                        "max_download_bytes": {"type": "integer"}
                    }
                },
                "areas": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["id", "name", "description", "default_provider"],
                        "properties": {
                            "id": {"type": "string"},
                            "name": {"type": "string"},
                            "description": {"type": "string"},
                            "default_provider": {"type": ["string", "null"]}
                        }
                    }
                },
                "default_search_provider": {"type": "string", "enum": ["duckduckgo"]},
                "search_providers": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": [
                            "id", "name", "description", "default", "requires_key",
                            "requires_browser", "key_names", "missing_keys", "has_key",
                            "key_missing", "available"
                        ],
                        "properties": {
                            "id": {"type": "string"},
                            "name": {"type": "string"},
                            "description": {"type": "string"},
                            "default": {"type": "boolean"},
                            "requires_key": {"type": "boolean"},
                            "requires_browser": {"type": "boolean"},
                            "key_names": {"type": "array", "items": {"type": "string"}},
                            "missing_keys": {"type": "array", "items": {"type": "string"}},
                            "has_key": {"type": "boolean"},
                            "key_missing": {"type": "boolean"},
                            "available": {"type": "boolean"}
                        }
                    }
                },
                "sources": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": [
                            "id", "area", "name", "description", "requires_key", "has_key",
                            "missing_keys", "key_names", "optional_keys", "options"
                        ],
                        "properties": {
                            "id": {"type": "string"},
                            "area": {"type": "string"},
                            "name": {"type": "string"},
                            "description": {"type": "string"},
                            "requires_key": {"type": "boolean"},
                            "has_key": {"type": "boolean"},
                            "missing_keys": {"type": "array", "items": {"type": "string"}},
                            "key_names": {"type": "array", "items": {"type": "string"}},
                            "optional_keys": {"type": "array", "items": {"type": "string"}},
                            "options": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "required": ["name", "type", "description"],
                                    "properties": {
                                        "name": {"type": "string"},
                                        "type": {"type": "string"},
                                        "description": {"type": "string"}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }),
        "gossamer.route" => json!({
            "type": "object",
            "description": "{area, provider}: the library classifier's research category and its default source; both are null for a general question. No network is used.",
            "required": ["area", "provider"],
            "properties": {
                "area": {"type": ["string", "null"]},
                "provider": {"type": ["string", "null"]}
            }
        }),
        "gossamer.search" => {
            let hit = json!({
                "type": "object",
                "required": ["title", "url", "snippet"],
                "properties": {
                    "title": {"type": "string"},
                    "url": {"type": "string"},
                    "snippet": {"type": "string"}
                },
                "additionalProperties": true
            });
            let fallback = json!({
                "anyOf": [
                    {"type": "null"},
                    {
                        "type": "object",
                        "required": ["requested", "reason", "used"],
                        "properties": {
                            "requested": {"type": "string"},
                            "reason": {"type": "string"},
                            "used": {"type": "array", "items": {"type": "string"}}
                        }
                    }
                ]
            });
            let hits_array = json!({
                "type": "array",
                "items": hit.clone()
            });
            let envelope = json!({
                "type": "object",
                "required": ["results"],
                "properties": {
                    "results": {"type": "array", "items": hit.clone()},
                    "provider_fallback": fallback,
                    "guard": {"type": ["object", "null"]}
                }
            });
            let source_item = json!({
                "type": "object",
                "required": ["url", "title", "snippet"],
                "properties": {
                    "url": {"type": "string"},
                    "title": {"type": "string"},
                    "snippet": {"type": "string"},
                    "status": {"type": "string", "enum": ["ok", "error"]},
                    "result": {"type": "object"},
                    "error": {"type": "string"}
                }
            });
            let research = json!({
                "type": "object",
                "required": ["topic", "depth", "provider", "sources", "count", "dropped_dupes"],
                "properties": {
                    "topic": {"type": "string"},
                    "depth": {"type": "integer"},
                    "provider": {"type": ["string", "null"]},
                    "sources": {"type": "array", "items": source_item},
                    "count": {"type": "integer"},
                    "dropped_dupes": {"type": "integer"},
                    "provider_fallback": fallback
                }
            });
            json!({
                "description": "Two result shapes: with search_only=true, an array of {title, url, snippet} hits (or a {results, provider_fallback, guard} envelope when the prompt-injection guard is configured); with search_only=false, a research object {topic, depth, provider, sources, count, dropped_dupes} whose sources each carry status and either the inspected page result or an error.",
                "anyOf": [hits_array, envelope, research]
            })
        }
        "gossamer.research" => {
            let merged_record = json!({
                "type": "object",
                "required": ["key", "canonical", "sources", "source_records", "conflicts"],
                "properties": {
                    "key": {"type": ["string", "null"]},
                    "canonical": {"type": "object"},
                    "sources": {"type": "array", "items": {"type": "string"}},
                    "source_records": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["provider", "record"],
                            "properties": {
                                "provider": {"type": "string"},
                                "record": {"type": "object"}
                            }
                        }
                    },
                    "conflicts": {"type": "object"}
                }
            });
            let single = json!({
                "type": "object",
                "required": ["provider", "name", "area", "query", "providers", "results", "errors"],
                "properties": {
                    "provider": {"type": "string"},
                    "name": {"type": "string"},
                    "area": {"type": "string"},
                    "query": {"type": "string"},
                    "providers": {"type": "array", "items": {"type": "string"}},
                    "results": {"type": "array", "items": {"type": "object"}},
                    "errors": {"type": "array", "items": error_entry_schema()}
                }
            });
            let multi = json!({
                "type": "object",
                "required": ["providers", "area", "query", "results", "errors"],
                "properties": {
                    "providers": {"type": "array", "items": {"type": "string"}},
                    "area": {"type": "string"},
                    "query": {"type": "string"},
                    "results": {"type": "array", "items": merged_record},
                    "errors": {"type": "array", "items": error_entry_schema()}
                }
            });
            json!({
                "description": "For one provider: {provider, name, area, query, providers, results, errors} with that source's records. For providers: {providers, area, query, results, errors} where results are the library research_merge::merge_scholarly_records records ({key, canonical, sources, source_records, conflicts}) and errors lists any failed providers; one failing provider still succeeds, all failing is a -32000 error whose data carries {providers, results, errors}.",
                "anyOf": [single, multi]
            })
        }
        "gossamer.inspect" => {
            let plain = json!({
                "type": "object",
                "description": "Plain Markdown inspection result, including stored and staging_folder when store=true. Answers stay paged by the library's default character limit; when max_tokens is set, the character budget is raised so max_tokens decides the cut.",
                "required": [
                    "url", "markdown", "markdown_tokens", "follow_up_links", "metadata",
                    "offset", "next_offset", "has_more", "chars_total", "final_url",
                    "http_status", "content_type"
                ],
                "properties": {
                    "url": {"type": "string"},
                    "markdown": {"type": "string"},
                    "markdown_tokens": {"type": "integer"},
                    "follow_up_links": {"type": "array", "items": follow_up_link_schema()},
                    "metadata": {"type": "object"},
                    "query": {"type": ["string", "null"]},
                    "offset": {"type": "integer"},
                    "next_offset": {"type": ["integer", "null"]},
                    "has_more": {"type": "boolean"},
                    "chars_total": {"type": "integer"},
                    "truncated": {"type": "boolean"},
                    "fetch_method": {"type": "string"},
                    "cache_hit": {"type": "boolean"},
                    "delivered_links": {"type": "integer"},
                    "total_links": {"type": "integer"},
                    "sections_available": {"type": "integer"},
                    "sections_selected": {"type": "integer"},
                    "section_anchors": {"type": "array", "items": {"type": "string"}},
                    "fetched_at": {"type": "string"},
                    "http_status": {"type": ["integer", "null"]},
                    "final_url": {"type": "string"},
                    "content_type": {"type": ["string", "null"]},
                    "content_hash": {"type": "string"},
                    "guard": {"type": ["object", "null"]},
                    "stored": {"anyOf": [{"type": "null"}, stored_object_schema()]},
                    "staging_folder": {"type": "string"}
                }
            });
            let structured = json!({
                "type": "object",
                "description": "Structured inspection result: metadata, page text, tables and links, plus url, final_url, http_status, content_type and follow_up_links; stored and staging_folder are present when store=true.",
                "required": [
                    "url", "final_url", "http_status", "content_type", "follow_up_links",
                    "metadata", "pages", "tables", "links", "guard"
                ],
                "properties": {
                    "url": {"type": "string"},
                    "final_url": {"type": ["string", "null"]},
                    "http_status": {"type": ["integer", "null"]},
                    "content_type": {"type": ["string", "null"]},
                    "follow_up_links": {"type": "array", "items": follow_up_link_schema()},
                    "metadata": {"type": "object"},
                    "pages": {"type": "array", "items": {"type": "object"}},
                    "tables": {"type": "array", "items": {"type": "object"}},
                    "links": {"type": "array", "items": follow_up_link_schema()},
                    "guard": {"type": ["object", "null"]},
                    "stored": {"anyOf": [{"type": "null"}, stored_object_schema()]},
                    "staging_folder": {"type": "string"}
                }
            });
            json!({
                "description": "The page data. Plain answers carry Markdown and metadata; structured answers carry metadata, pages, tables and links plus url, final_url, http_status, content_type and follow_up_links.",
                "anyOf": [plain, structured]
            })
        }
        "gossamer.extract" => json!({
            "type": "object",
            "description": "The extracted document. Both the plain {source, content, ...} answer and the structured payload carry bytes, format, resolved, final_url and content_type. Facts come from the extraction and store answers without another download: for a URL, bytes is the stored original's size or the structured payload's file_size_bytes (else null), and format comes from the stored original's first bytes or from content type and file name; final_url and content_type come from the library answer or its store call. For a cached answer, bytes, final_url and content_type can be null. Text limits are derived from max_output_chars, including JSON escaping, so long documents are shortened with a marker instead of failing the output limit. truncated is always present and is true exactly when the library shortened the text or shrank a structured answer; total_chars is included when known without extra work. With pages and structured together, pages wins (plain page text with structured: null), as in Silk's web.rs. With store=true, stored and staging_folder point inside that call's fresh extracts staging folder.",
            "required": ["bytes", "format", "resolved", "final_url", "content_type", "truncated"],
            "properties": {
                "source": {"type": "string"},
                "content": {"type": "string"},
                "content_tokens": {"type": "integer"},
                "text": {"type": ["string", "null"]},
                "structured": {"type": ["object", "null"]},
                "truncated": {
                    "type": "boolean",
                    "description": "True exactly when the library shortened the returned text or shrank the structured payload; always present."
                },
                "total_chars": {
                    "type": "integer",
                    "description": "Total extracted text characters when known without another extraction, such as the stored Markdown length or an untruncated answer."
                },
                "bytes": {
                    "type": ["integer", "null"],
                    "description": "Stored original size, structured file_size_bytes, or local file size; null for a URL when neither is available (for example a cached answer)."
                },
                "format": {"type": "string"},
                "resolved": {"type": "string"},
                "final_url": {
                    "type": ["string", "null"],
                    "description": "Final URL from the library answer or its store call; null for a cached answer."
                },
                "content_type": {
                    "type": ["string", "null"],
                    "description": "Content type from the library answer or its store call; null for a cached answer."
                },
                "http_status": {"type": ["integer", "null"]},
                "page_range": {"type": ["string", "null"]},
                "page_start": {"type": "integer"},
                "page_end": {"type": "integer"},
                "total_pages": {"type": "integer"},
                "stored": {"anyOf": [{"type": "null"}, stored_object_schema()]},
                "staging_folder": {"type": "string"},
                "metadata": {"type": "object"},
                "pages": {"type": "array", "items": {"type": "object"}},
                "tables": {"type": "array", "items": {"type": "object"}},
                "links": {"type": "array"},
                "guard": {"type": ["object", "null"]},
                "cache_hit": {"type": "boolean"}
            }
        }),
        "gossamer.check" => json!({
            "type": "object",
            "description": "{tool, count, mode, summary, results}: one result per address with status, alive, http_status and any error.",
            "required": ["tool", "count", "mode", "summary", "results"],
            "properties": {
                "tool": {"type": "string", "enum": ["check_sources"]},
                "count": {"type": "integer"},
                "mode": {"type": "string", "enum": ["status", "content"]},
                "summary": {
                    "type": "object",
                    "required": ["ok", "unreachable", "blocked", "error"],
                    "properties": {
                        "ok": {"type": "integer"},
                        "unreachable": {"type": "integer"},
                        "blocked": {"type": "integer"},
                        "error": {"type": "integer"}
                    }
                },
                "results": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["url", "status", "alive", "http_status"],
                        "properties": {
                            "url": {"type": "string"},
                            "status": {"type": "string", "enum": ["ok", "unreachable", "blocked", "error"]},
                            "alive": {"type": "boolean"},
                            "http_status": {"type": ["integer", "null"]},
                            "error": {"type": "string"}
                        }
                    }
                }
            }
        }),
        "gossamer.download" => json!({
            "type": "object",
            "description": "The download report including file (the staged file's path), staging_folder (a fresh folder per call, reused only by resume), resumed, attempts ([{url, error: string|null}]), bytes, sha256 and source. On failure the -32000 error data carries staging_folder, file, resumed and attempts too.",
            "required": ["source", "status", "file", "staging_folder", "resumed", "attempts"],
            "properties": {
                "source": {"type": "string"},
                "requested_source": {"type": "string"},
                "status": {"type": "string", "enum": ["downloaded"]},
                "file": {"type": "string"},
                "staging_folder": {"type": "string"},
                "resumed": {"type": "boolean"},
                "attempts": attempts_schema(),
                "final_url": {"type": "string"},
                "output_path": {"type": "string"},
                "bytes": {"type": "integer"},
                "sha256": {"type": "string"},
                "content_type": {"type": ["string", "null"]},
                "http_status": {"type": "integer"},
                "resume_offset": {"type": "integer"},
                "resume_restarted": {"type": "boolean"},
                "mirror_fallback_used": {"type": "boolean"}
            }
        }),
        "gossamer.locate_pdf" => {
            let candidates = json!({
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["url", "kind", "pdf_url", "landing_page_url", "is_best"],
                    "properties": {
                        "url": {"type": "string"},
                        "kind": {"type": "string"},
                        "pdf_url": {"type": ["string", "null"]},
                        "landing_page_url": {"type": ["string", "null"]},
                        "source": {"type": ["string", "null"]},
                        "source_id": {"type": ["string", "null"]},
                        "is_oa": {"type": "boolean"},
                        "license": {"type": ["string", "null"]},
                        "version": {"type": ["string", "null"]},
                        "is_best": {"type": "boolean"}
                    }
                }
            });
            let success = json!({
                "type": "object",
                "description": "{doi, provider, sources, status, work, candidates}: open-access candidates, each with url, kind, pdf_url, landing_page_url, source, source_id, is_oa, license, version and is_best.",
                "required": ["doi", "provider", "status", "candidates"],
                "properties": {
                    "doi": {"type": "string"},
                    "provider": {"type": "string"},
                    "sources": {"type": "array", "items": {"type": "string"}},
                    "status": {"type": "string", "enum": ["open_access", "open_access_no_location", "closed_access", "not_found"]},
                    "work": {"type": ["object", "null"]},
                    "candidates": candidates.clone(),
                    "provider_errors": {"type": "array", "items": {"type": "object"}}
                }
            });
            let failure = json!({
                "type": "object",
                "description": "Error answer from the library lookup, including an invalid DOI, with doi, status error, error {code, message} and candidates.",
                "required": ["doi", "status", "error", "candidates"],
                "properties": {
                    "doi": {"type": "string"},
                    "provider": {"type": "string"},
                    "sources": {"type": "array", "items": {"type": "string"}},
                    "status": {"type": "string", "enum": ["error"]},
                    "error": {
                        "type": "object",
                        "required": ["code", "message"],
                        "properties": {
                            "code": {"type": "string"},
                            "message": {"type": "string"},
                            "unpaywall": {"type": ["object", "null"]}
                        }
                    },
                    "candidates": candidates
                }
            });
            json!({
                "description": "An open-access lookup answer or a typed lookup error.",
                "anyOf": [success, failure]
            })
        }
        "gossamer.discover" => json!({
            "type": "object",
            "description": "Feeds, sitemaps and page addresses discovered on the site.",
            "required": ["url", "site_root", "feeds", "sitemaps", "urls", "count", "truncated"],
            "properties": {
                "url": {"type": "string"},
                "site_root": {"type": ["string", "null"]},
                "feeds": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["url", "type"],
                        "properties": {
                            "url": {"type": "string"},
                            "type": {"type": "string"}
                        }
                    }
                },
                "sitemaps": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["url", "kind", "count"],
                        "properties": {
                            "url": {"type": "string"},
                            "kind": {"type": "string"},
                            "count": {"type": "integer"}
                        }
                    }
                },
                "urls": {"type": "array", "items": {"type": "string"}},
                "count": {"type": "integer"},
                "truncated": {"type": "boolean"}
            }
        }),
        "gossamer.crawl" => json!({
            "type": "object",
            "description": "Crawl summary: pages, documents, skipped links, errors and totals.",
            "required": [
                "root", "query", "max_depth", "max_pages", "same_host", "min_score",
                "excerpts", "search_prior", "pages", "errors", "errors_total",
                "documents", "documents_total", "documents_below_score", "skipped",
                "skipped_total", "queue_dropped", "count", "stop"
            ],
            "properties": {
                "root": {"type": "string"},
                "query": {"type": ["string", "null"]},
                "max_depth": {"type": "integer"},
                "max_pages": {"type": "integer"},
                "same_host": {"type": "boolean"},
                "min_score": {"type": "number"},
                "excerpts": {"type": "boolean"},
                "search_prior": {"type": "boolean"},
                "pages": {"type": "array", "items": {"type": "object"}},
                "errors": {"type": "array", "items": {"type": "object"}},
                "errors_total": {"type": "integer"},
                "documents": {"type": "array", "items": {"type": "object"}},
                "documents_total": {"type": "integer"},
                "documents_below_score": {"type": "integer"},
                "skipped": {"type": "array", "items": {"type": "object"}},
                "skipped_total": {"type": "integer"},
                "queue_dropped": {"type": "integer"},
                "count": {"type": "integer"},
                "stop": {"type": "string"},
                "search_results": {"type": "array", "items": {"type": "object"}}
            }
        }),
        "gossamer.cite" => json!({
            "description": "For csl-json an array of citation records; for bibtex, apa and mla {style, text}. A citable result is always returned (nothing citable is a -32000 error).",
            "anyOf": [
                {"type": "array", "items": {"type": "object"}},
                {
                    "type": "object",
                    "required": ["style", "text"],
                    "properties": {
                        "style": {"type": "string", "enum": ["bibtex", "apa", "mla"]},
                        "text": {"type": "string"}
                    }
                }
            ]
        }),
        _ => json!({"description": "The method's data."}),
    }
}

/// Generate the whole contract.
pub fn try_generate() -> Result<Json, String> {
    let mut methods = Vec::new();
    for method in rpc::methods() {
        methods.push(json!({
            "name": method.name,
            "summary": method.summary,
            "params": params_schema(method)?,
            "result": result_schema(method),
        }));
    }
    Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "contract": CONTRACT,
        "version": format!("{CONTRACT_MAJOR}.0"),
        "namespace": "gossamer",
        "library": gossamer::USER_AGENT,
        "transports": {
            "weave-node": "gossamer-plugin --weave-node: weave-node 2.0 service child; {\"op\":\"rpc\"} / {\"op\":\"rpc_cancel\"} frames, replies {\"op\":\"rpc_result\"}.",
            "serve": "gossamer-plugin serve: JSON-RPC 2.0, one JSON object per line on stdin/stdout; cancel with the $/cancelRequest notification {\"id\": k}.",
        },
        "limits": {
            "cancellation": "Every call can be cancelled (rpc_cancel in service mode, $/cancelRequest in serve mode); a cancelled call returns -32800.",
            "size": "Tool answers and research record lists are capped by the plugin's max_output_chars; downloads by max_download_bytes; array and count arguments are capped per method.",
            "time": "Every call has a wall-clock deadline from the plugin's timeout_seconds setting; a timed-out call returns -32001.",
            "private_addresses": "Private, loopback and link-local addresses are allowed only by the plugin's own settings.json, never by a call argument.",
        },
        "errors": {
            "-32601": "Unknown method.",
            "-32602": "Invalid params: unknown field, missing required field, or a value outside its range or choices.",
            "-32603": "Internal error.",
            "-32000": "The call failed: a tool or source error, a missing key (data.kind MissingKey), a blocked address, or a source that refused or could not answer. data.provider names the source and data.retryable says whether retrying may help.",
            "-32001": "A time or size limit stopped the call.",
            "-32800": "The call was cancelled.",
        },
        "methods": methods,
    }))
}

/// [`try_generate`], panicking on a table error (caught by the contract test).
pub fn generate() -> Json {
    try_generate().unwrap_or_else(|why| panic!("gossamer-rpc contract: {why}"))
}

/// The generated contract as the committed file's text.
pub fn render() -> String {
    let mut text = serde_json::to_string_pretty(&generate()).unwrap_or_default();
    text.push('\n');
    text
}
