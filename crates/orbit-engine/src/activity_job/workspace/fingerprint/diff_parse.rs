//! Parsing Git porcelain and combined-diff output into per-path chunks.

use std::collections::BTreeMap;

use crate::activity_job::dispatcher::DispatchError;

pub(super) fn parse_porcelain_v2(
    bytes: &[u8],
) -> Result<(Vec<String>, Vec<String>), DispatchError> {
    let mut tracked_dirty = Vec::new();
    let mut untracked = Vec::new();
    let mut records = bytes
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    while let Some(record) = records.next() {
        if record.starts_with(b"#") {
            continue;
        }
        if record.starts_with(b"? ") {
            untracked.push(lossy_path(&record[2..]));
            continue;
        }
        if record.starts_with(b"! ") {
            continue;
        }
        if record.starts_with(b"1 ") {
            tracked_dirty.push(porcelain_path(record, 8)?);
            continue;
        }
        if record.starts_with(b"u ") {
            tracked_dirty.push(porcelain_path(record, 10)?);
            continue;
        }
        if record.starts_with(b"2 ") {
            tracked_dirty.push(porcelain_path(record, 9)?);
            // `-z` rename records are followed by the original path.
            let _orig = records.next();
            continue;
        }
        return Err(DispatchError::CliInvocationPermanent(format!(
            "unrecognized git status --porcelain=v2 record: {}",
            String::from_utf8_lossy(record)
        )));
    }
    Ok((tracked_dirty, untracked))
}

fn porcelain_path(record: &[u8], fields_before_path: usize) -> Result<String, DispatchError> {
    rest_after_n_spaces(record, fields_before_path)
        .map(lossy_path)
        .ok_or_else(|| {
            DispatchError::CliInvocationPermanent(format!(
                "git status --porcelain=v2 record missing path: {}",
                String::from_utf8_lossy(record)
            ))
        })
}

fn rest_after_n_spaces(bytes: &[u8], n: usize) -> Option<&[u8]> {
    let mut seen = 0;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b' ' {
            seen += 1;
            if seen == n {
                return Some(&bytes[index + 1..]);
            }
        }
    }
    None
}

fn lossy_path(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub(super) fn index_entries_by_path(index: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut entries = BTreeMap::new();
    for record in index
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
    {
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let path = lossy_path(&record[tab + 1..]);
        let entry: &mut Vec<u8> = entries.entry(path).or_default();
        entry.extend_from_slice(record);
        entry.push(0);
    }
    entries
}

pub(super) fn split_combined_diff(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut patches = BTreeMap::new();
    for chunk in diff_chunks(bytes) {
        if let Some(path) = path_from_diff_chunk(chunk) {
            patches.insert(path, chunk.to_vec());
        }
    }
    patches
}

pub(in crate::activity_job::workspace) fn diff_chunks(bytes: &[u8]) -> Vec<&[u8]> {
    let starts = diff_chunk_starts(bytes);
    if starts.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::with_capacity(starts.len());
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(bytes.len());
        chunks.push(&bytes[*start..end]);
    }
    chunks
}

fn is_diff_chunk_start(bytes: &[u8]) -> bool {
    const MARKERS: [&[u8]; 3] = [b"diff --git ", b"diff --cc ", b"diff --combined "];
    MARKERS.iter().any(|marker| bytes.starts_with(marker))
}

pub(in crate::activity_job::workspace) fn diff_chunk_starts(bytes: &[u8]) -> Vec<usize> {
    const PREFIX: &[u8] = b"\ndiff ";
    let mut starts = Vec::new();
    if is_diff_chunk_start(bytes) {
        starts.push(0);
    }
    let mut search_from = 0;
    while search_from + PREFIX.len() <= bytes.len() {
        let rest = &bytes[search_from..];
        let Some(pos) = rest
            .windows(PREFIX.len())
            .position(|window| window == PREFIX)
        else {
            break;
        };
        let candidate = search_from + pos + 1;
        if is_diff_chunk_start(&bytes[candidate..]) {
            starts.push(candidate);
        }
        search_from = candidate;
    }
    starts
}

fn path_from_diff_chunk(chunk: &[u8]) -> Option<String> {
    let line_end = chunk
        .iter()
        .position(|byte| *byte == b'\n')
        .unwrap_or(chunk.len());
    let line = String::from_utf8_lossy(&chunk[..line_end]);
    let line = line.trim_end_matches('\r');
    if let Some(rest) = line.strip_prefix("diff --git ") {
        return parse_diff_git_paths(rest);
    }
    if let Some(rest) = line.strip_prefix("diff --cc ") {
        return parse_single_diff_path(rest);
    }
    if let Some(rest) = line.strip_prefix("diff --combined ") {
        return parse_single_diff_path(rest);
    }
    None
}

fn parse_diff_git_paths(rest: &str) -> Option<String> {
    if rest.starts_with('"') {
        let (first, rest) = unescape_git_c_quoted(rest)?;
        let rest = rest.trim_start();
        let (second, _) = unescape_git_c_quoted(rest)?;
        return strip_diff_prefix(&second).or_else(|| strip_diff_prefix(&first));
    }

    let rest = rest.strip_prefix("a/")?;
    if rest.len() >= 3 && rest.len() % 2 == 1 {
        let path_len = (rest.len() - 3) / 2;
        if rest.get(path_len..path_len + 3) == Some(" b/")
            && rest.get(..path_len) == rest.get(path_len + 3..)
        {
            return Some(rest[..path_len].to_string());
        }
    }
    rest.split_once(" b/").map(|(_, right)| right.to_string())
}

fn parse_single_diff_path(rest: &str) -> Option<String> {
    let rest = rest.trim();
    if rest.starts_with('"') {
        let (quoted, _) = unescape_git_c_quoted(rest)?;
        return Some(strip_diff_prefix(&quoted).unwrap_or(quoted));
    }
    Some(rest.to_string())
}

fn strip_diff_prefix(path: &str) -> Option<String> {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .map(ToOwned::to_owned)
}

/// Decode a C-quoted Git path. Escapes and raw bytes are collected as bytes
/// and decoded once, so an octal-escaped UTF-8 sequence (`\303\251`) yields
/// the same path the status scan reports rather than one char per byte.
fn unescape_git_c_quoted(input: &str) -> Option<(String, &str)> {
    let input = input.strip_prefix('"')?;
    let mut decoded = Vec::new();
    let mut bytes = input.as_bytes();
    while let Some((head, rest)) = bytes.split_first() {
        match *head {
            b'"' => {
                return Some((lossy_path(&decoded), std::str::from_utf8(rest).ok()?));
            }
            b'\\' => {
                let (escaped, remaining) = unescape_git_escape(rest)?;
                decoded.push(escaped);
                bytes = remaining;
            }
            byte => {
                decoded.push(byte);
                bytes = rest;
            }
        }
    }
    None
}

fn unescape_git_escape(bytes: &[u8]) -> Option<(u8, &[u8])> {
    let (head, rest) = bytes.split_first()?;
    match *head {
        b'n' => Some((b'\n', rest)),
        b't' => Some((b'\t', rest)),
        b'r' => Some((b'\r', rest)),
        b'a' => Some((0x07, rest)),
        b'b' => Some((0x08, rest)),
        b'f' => Some((0x0c, rest)),
        b'v' => Some((0x0b, rest)),
        b'0'..=b'7' => {
            if bytes.len() < 3 {
                return None;
            }
            let octal = std::str::from_utf8(&bytes[..3]).ok()?;
            let value = u8::from_str_radix(octal, 8).ok()?;
            Some((value, &bytes[3..]))
        }
        byte => Some((byte, rest)),
    }
}
