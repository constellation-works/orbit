//! Exact-consent recovery for interrupted YAML tool-name rewrites.
//!
//! New writes retain the original before publishing. For older writes without
//! receipts, recovery tries the all-legacy form, then up to ten convertible
//! items per mixed-search pass: first skipping comments, then including
//! list-shaped comment items when they add convertible occurrences. The cutoff
//! applies separately to each pass, and the inclusive pass counts comment
//! items. Each pass evaluates at most 1,023 candidates; because the inclusive
//! pass runs only when it adds comment items, both passes make at most 1,534
//! evaluations (511 for nine items, then 1,023 for ten). Spellings can repeat
//! between passes, so evaluation and distinct-string counts differ; there are
//! at most 1,024 distinct strings overall. An inclusive pass above the cutoff
//! can add only its all-legacy candidate to those from the first pass. The
//! all-legacy form is still tried above the cutoff. Each candidate preimage
//! must hash to the recorded digest and replay to the exact on-disk bytes with
//! the current rewrite. For historical comment-list rewrites, the former
//! scanner must reproduce those bytes and parse to the same YAML document as
//! the current rewrite.

use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, create_private_dir_all, sync_parent_dir};
use orbit_types::tool::pre_family_tool_name;
use std::fs;
use std::path::{Path, PathBuf};

use super::ToolNameRewrite;
use super::auto_task_catalog::{
    historical_yaml_list_tool_names, rewrite_yaml_keyed_list, rewrite_yaml_list_item_tokens,
    rewrite_yaml_list_item_tokens_including_comments, tool_name_len,
};
use super::plugin_manifest::plugin_manifest_tool_rewrite;

/// Bound compatibility work for writes made before originals were retained.
/// New writes recover from retained bytes regardless of the list's length.
// compat-until: 2026-12-15 (53c282bbe790, ORB-25109)
const MAX_LEGACY_MIXED_ITEMS: usize = 10;

const PLUGIN_ORIGINALS_SUBDIR: &str = "plugin-tool-name-originals";

fn retained_original_path(state_dir: &Path, subdir: &str, digest: &str) -> Option<PathBuf> {
    // The stored digest is not a path component until it is a SHA-256 hex
    // digest. A malformed or absent digest never supplies consent evidence.
    orbit_types::identity::is_sha256_hex(digest)
        .then(|| state_dir.join(subdir).join(format!("{digest}.yaml")))
}

/// Persist the exact, already digest-verified original under
/// `<state_dir>/<subdir>/<digest>.yaml` before publishing its rewrite.
pub(super) fn retain_tool_name_original(
    state_dir: &Path,
    subdir: &str,
    raw: &str,
    digest: &str,
    kind: &str,
) -> Result<(), OrbitError> {
    let path = retained_original_path(state_dir, subdir, digest)
        .ok_or_else(|| OrbitError::Store(format!("invalid {kind} digest")))?;
    let retained = (|| -> std::io::Result<()> {
        let originals_dir = state_dir.join(subdir);
        create_private_dir_all(&originals_dir)?;
        atomic_write_text(&path, raw)?;
        sync_parent_dir(&fs::File::open(&originals_dir)?)?;
        sync_parent_dir(&fs::File::open(state_dir)?)?;
        if let Some(root) = state_dir.parent()
            && root.exists()
        {
            sync_parent_dir(&fs::File::open(root)?)?;
        }
        Ok(())
    })();
    retained.map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!("retain {kind} original {}: {error}", path.display()),
        )
    })
}

/// Persist the exact, already digest-verified plugin manifest original before
/// publishing its rewrite. These content-addressed receipts stay available for
/// retries.
pub(super) fn retain_plugin_tool_original(global_root: &Path, raw: &str) -> Result<(), OrbitError> {
    let digest = orbit_tools::plugin::manifest_digest(raw.as_bytes());
    retain_tool_name_original(
        &global_root.join("state"),
        PLUGIN_ORIGINALS_SUBDIR,
        raw,
        &digest,
        "plugin manifest",
    )
}

/// Recognize only an exact forward rewrite of digest-verified consented
/// bytes. Prefer retained originals, which preserve mixed formats, duplicates
/// and layout without guessing. For pre-receipt writes, check the all-legacy
/// form and bounded mixed preimages; a larger ambiguous list needs re-consent.
pub(super) fn consented_yaml_tool_rewrite(
    state_dir: Option<&Path>,
    subdir: &str,
    key: &str,
    raw: &str,
    stored_digest: &str,
    digest_fn: impl Fn(&[u8]) -> String,
    mut forward_rewrite: impl FnMut(&str) -> Option<(String, ToolNameRewrite)>,
) -> Option<ToolNameRewrite> {
    let mut recognize = |original: &str| {
        if original == raw || digest_fn(original.as_bytes()) != stored_digest {
            return None;
        }
        let (healed, rewrite) = forward_rewrite(original)?;
        if healed == raw {
            return Some(rewrite);
        }
        // The former scanner also rewrote list-shaped comments. Reproduce its
        // exact bytes and require the same parsed document as the current
        // validated rewrite before recognizing an interrupted historical write.
        let historical = historical_yaml_list_tool_names(original, key);
        (historical == raw
            && serde_yaml::from_str::<serde_yaml::Value>(&historical).ok()?
                == serde_yaml::from_str::<serde_yaml::Value>(&healed).ok()?)
        .then_some(rewrite)
    };
    if let Some(original) = state_dir
        .and_then(|dir| retained_original_path(dir, subdir, stored_digest))
        .and_then(|path| fs::read_to_string(path).ok())
        && let Some(rewrite) = recognize(&original)
    {
        return Some(rewrite);
    }

    // Writers before receipts kept no original, and the scanner of one of them
    // also rewrote list-shaped comments. Offer comment items only in a second
    // pass, and skip it when no comment holds one: its candidates would repeat.
    let mut plain_count = 0;
    for scan_comments in [false, true] {
        let mut count = 0;
        let reversed = reverse_yaml_list_tool_names(raw, key, scan_comments, &mut || {
            count += 1;
            true
        });
        if scan_comments && count == plain_count {
            break;
        }
        plain_count = count;
        if let Some(rewrite) = recognize(&reversed) {
            return Some(rewrite);
        }
        if count > MAX_LEGACY_MIXED_ITEMS {
            continue;
        }
        // All-canonical is `raw` and all-legacy was tried above. The mask is
        // over item occurrences, so duplicates need not share their old
        // spelling.
        for mask in 1..(1_usize << count).saturating_sub(1) {
            let mut index = 0;
            let candidate = reverse_yaml_list_tool_names(raw, key, scan_comments, &mut || {
                let reverse = mask & (1 << index) != 0;
                index += 1;
                reverse
            });
            if let Some(rewrite) = recognize(&candidate) {
                return Some(rewrite);
            }
        }
    }
    None
}

/// Plugin-manifest wrapper over [`consented_yaml_tool_rewrite`].
pub(super) fn consented_plugin_tool_rewrite(
    global_root: &Path,
    path: &Path,
    name: &str,
    raw: &str,
    stored_digest: &str,
) -> Option<ToolNameRewrite> {
    let state_dir = global_root.join("state");
    consented_yaml_tool_rewrite(
        Some(&state_dir),
        PLUGIN_ORIGINALS_SUBDIR,
        "orbit_tools",
        raw,
        stored_digest,
        orbit_tools::plugin::manifest_digest,
        |original| plugin_manifest_tool_rewrite(path, name, original),
    )
}

/// Construct a possible old spelling, not an inverse: forward rewriting
/// leaves already-canonical actions alone. The caller chooses each occurrence
/// to reverse and must prove the result with the original digest.
/// `scan_comments` also offers list-shaped comment items, as the former
/// scanner rewrote them.
fn reverse_yaml_list_tool_names(
    raw: &str,
    key: &str,
    scan_comments: bool,
    reverse: &mut impl FnMut() -> bool,
) -> String {
    rewrite_yaml_keyed_list(raw, key, |line| {
        reverse_line_tool_names(line, scan_comments, reverse)
    })
}

/// Offer each known family-action list item for reversal, with the same item
/// boundaries as the forward rewrite. Prose and other tokens stay untouched.
fn reverse_line_tool_names(
    line: &str,
    scan_comments: bool,
    reverse: &mut impl FnMut() -> bool,
) -> String {
    let map = |token: &str| {
        let old = pre_family_tool_name(token);
        (old != token && reverse()).then(|| old.to_string())
    };
    if scan_comments {
        rewrite_yaml_list_item_tokens_including_comments(line, family_action_len, map)
    } else {
        rewrite_yaml_list_item_tokens(line, family_action_len, map)
    }
}

/// The byte length of a family action such as `orbit.task.artifact:put`: the
/// name, extended across its colon only when a nonempty action follows.
fn family_action_len(tail: &str) -> usize {
    let name_end = tool_name_len(tail);
    let Some(action) = tail[name_end..].strip_prefix(':') else {
        return name_end;
    };
    let action_len = action
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(action.len());
    if action_len > 0 {
        name_end + 1 + action_len
    } else {
        name_end
    }
}
