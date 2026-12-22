// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Small HTTP helpers shared by the plugin hosts.

/// Decode a chunked transfer body. Malformed chunk sizes and truncated chunks
/// are errors instead of being silently accepted as a partial answer.
pub fn dechunk(mut raw: &[u8]) -> Result<String, String> {
    let mut out = Vec::new();
    loop {
        let Some(end) = raw.windows(2).position(|window| window == b"\r\n") else {
            if raw.is_empty() {
                break;
            }
            return Err("truncated chunked body: missing chunk size line".to_string());
        };
        let size_line = String::from_utf8_lossy(&raw[..end]).into_owned();
        let size_text = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("malformed chunk size {size_text:?}"))?;
        raw = &raw[end + 2..];
        if size == 0 {
            break;
        }
        if raw.len() < size {
            return Err(format!("truncated chunk: wanted {size} bytes, got {}", raw.len()));
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size..];
        if raw.starts_with(b"\r\n") {
            raw = &raw[2..];
        } else {
            return Err("malformed chunk: missing CRLF after chunk data".to_string());
        }
    }
    String::from_utf8(out).map_err(|err| format!("chunked body is not UTF-8: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_chunked_body() {
        let raw = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(dechunk(raw).unwrap(), "Wikipedia");
    }

    #[test]
    fn refuses_malformed_chunk_sizes_and_truncated_chunks() {
        assert!(dechunk(b"zz\r\nWiki\r\n0\r\n\r\n").is_err());
        assert!(dechunk(b"9\r\nshort\r\n").is_err());
        assert!(dechunk(b"4\r\nWiki").is_err());
    }
}
