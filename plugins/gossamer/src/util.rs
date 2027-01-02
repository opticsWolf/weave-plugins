// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Small shared helpers for names, paths and web addresses.

use std::path::{Path, PathBuf};

/// Check that *value* is a plain http:// or https:// web address with a host.
/// Local paths, file addresses and other schemes are refused.
pub fn check_http_address(value: &str) -> Result<(), &'static str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("is required");
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
        .ok_or("must be an http:// or https:// address")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.starts_with(':') {
        return Err("must include a host name");
    }
    if trimmed.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err("must not contain spaces or control characters");
    }
    Ok(())
}

/// Check that *value* is an absolute local path. The caller is responsible
/// for having the right to read the file.
pub fn check_absolute_path(value: &str) -> Result<(), &'static str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("is required");
    }
    if trimmed.chars().any(char::is_control) {
        return Err("must not contain control characters");
    }
    if !Path::new(trimmed).is_absolute() {
        return Err("must be an absolute path");
    }
    Ok(())
}

/// Turn one URL path segment into a safe local file name.
pub fn safe_file_name(part: &str) -> String {
    let cleaned: String = part
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') { ch } else { '_' })
        .collect();
    let trimmed = cleaned.trim_matches('.').to_string();
    if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed
    }
}

/// The file name a URL suggests: its last path segment, without query or
/// fragment. A URL with no path (only a host) suggests `download`.
pub fn url_file_name(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let path = match without_query.split("://").nth(1) {
        Some(rest) => match rest.find('/') {
            Some(index) => &rest[index + 1..],
            None => "",
        },
        None => without_query,
    };
    let last = path.rsplit('/').next().unwrap_or("");
    if last.is_empty() {
        return "download".to_string();
    }
    safe_file_name(&last.replace("%20", "_"))
}

/// A stable 64-bit hash of *text* (FNV-1a), used for staging folder names.
pub fn fnv1a64(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// Expand a leading `~` or `~/` to the user's home folder.
pub fn expand_tilde(path: &str) -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    let Some(home) = home.filter(|value| !value.is_empty()) else {
        return PathBuf::from(path);
    };
    if path == "~" {
        return PathBuf::from(home);
    }
    for prefix in ["~/", "~\\"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_plain_and_safe() {
        assert_eq!(url_file_name("https://example.org/a/My Paper.pdf?x=1"), "My_Paper.pdf");
        assert_eq!(url_file_name("https://example.org/"), "download");
        assert_eq!(safe_file_name(".."), "download");
        assert_ne!(fnv1a64("a"), fnv1a64("b"));
    }

    #[test]
    fn web_addresses_and_absolute_paths_are_checked() {
        assert!(check_http_address("https://example.org/a.pdf").is_ok());
        assert!(check_http_address("HTTP://127.0.0.1:8080/x").is_ok());
        for bad in ["", "example.org", "ftp://example.org/a", "file:///tmp/a", "/tmp/a", "C:/tmp/a"] {
            assert!(check_http_address(bad).is_err(), "{bad}");
        }
        let absolute = if cfg!(windows) { "C:/tmp/a.txt" } else { "/tmp/a.txt" };
        assert!(check_absolute_path(absolute).is_ok());
        assert!(check_absolute_path("relative/a.txt").is_err());
    }
}
