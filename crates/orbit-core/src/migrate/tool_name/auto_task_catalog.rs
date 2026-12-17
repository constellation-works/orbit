//! Rewriting pre-family tool names in auto-task definitions and catalogs,
//! and the ledger each rewrite is recorded in.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, create_private_dir_all};
use orbit_common::protocol::yaml::parse_auto_task_yaml;
use orbit_common::security::release::sha256_hex;
use orbit_types::tool::{
    family_action_tool_names, is_tool_family_operation, tool_requirement_name,
};
use std::fs;
use std::path::Path;

#[cfg(any(test, feature = "test-support"))]
use super::plugin_manifest_publish_hook;
use super::plugin_recovery::{consented_yaml_tool_rewrite, retain_tool_name_original};
use super::{TOOL_NAME_MIGRATION_LEDGER, ToolNameRewrite};
use crate::app::auto_task::AUTO_TASK_ASSET_KIND;
use crate::app::auto_task::auto_tasks_dir;
use crate::unit::managed_asset::{
    MANAGED_ASSET_MANIFEST_FILE, ManagedAssetLayout, load_managed_asset_manifest,
    restore_managed_asset,
};

const AUTO_TASK_ORIGINALS_SUBDIR: &str = "auto-task-tool-name-originals";

enum HealFileError {
    Read(OrbitError),
    Write(OrbitError),
}

/// Rewrite the operation names of the YAML list under `key` in `raw`: a block
/// sequence below the key or a flow sequence on its line. Everything else,
/// including comments and prose elsewhere, is left byte for byte. Callers
/// verify the parsed result, so a layout this does not recognize is refused
/// rather than half rewritten.
pub(super) fn rewrite_yaml_list_tool_names(raw: &str, key: &str) -> String {
    rewrite_yaml_keyed_list(raw, key, rewrite_line_tool_names)
}

pub(super) fn rewrite_yaml_keyed_list(
    raw: &str,
    key: &str,
    mut rewrite_line: impl FnMut(&str) -> String,
) -> String {
    let mut rewritten = String::with_capacity(raw.len());
    let mut list_indent: Option<usize> = None;
    for line in raw.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let trimmed = content.trim_start();
        let indent = content.len() - trimmed.len();
        if let Some(key_indent) = list_indent {
            let continues = trimmed.is_empty()
                || trimmed.starts_with('#')
                || indent > key_indent
                || (indent == key_indent && trimmed.starts_with('-'));
            if !continues {
                list_indent = None;
            }
        }
        let is_key = trimmed
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with(':'));
        if is_key {
            list_indent = Some(indent);
        }
        if list_indent.is_some() {
            rewritten.push_str(&rewrite_line(line));
        } else {
            rewritten.push_str(line);
        }
    }
    rewritten
}

/// Split `line` before its YAML `#` comment, respecting single- and
/// double-quoted scalars so comments stay byte-identical.
fn split_yaml_comment(line: &str) -> (&str, &str) {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate() {
        if in_double {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if byte == b'\'' {
                in_single = false;
            }
            continue;
        }
        match byte {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'#' if index == 0 || bytes[index - 1] == b' ' || bytes[index - 1] == b'\t' => {
                return line.split_at(index);
            }
            _ => {}
        }
    }
    (line, "")
}

/// Rewrite each whole list item on `line` that `map` changes. An item is a
/// token after `-`, `[` or `,` and before `,`, `]`, `#` or the line end,
/// optionally quoted. `token_len` gives the byte length of the token at the
/// start of its argument. `map` sees only items and returns the replacement,
/// or `None` to keep the token. Whole-line and trailing YAML comments and every
/// other byte are copied as they are.
pub(super) fn rewrite_yaml_list_item_tokens(
    line: &str,
    token_len: impl Fn(&str) -> usize,
    map: impl FnMut(&str) -> Option<String>,
) -> String {
    let (code, comment) = split_yaml_comment(line);
    let mut rewritten = rewrite_yaml_list_item_tokens_including_comments(code, token_len, map);
    rewritten.push_str(comment);
    rewritten
}

// Historical scanner, retained only to prove interrupted writes made by it.
pub(super) fn rewrite_yaml_list_item_tokens_including_comments(
    line: &str,
    token_len: impl Fn(&str) -> usize,
    mut map: impl FnMut(&str) -> Option<String>,
) -> String {
    let mut rewritten = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find(is_tool_name_char) {
        let (before, tail) = rest.split_at(start);
        let (token, after) = tail.split_at(token_len(tail));
        rewritten.push_str(before);
        let opened = rewritten
            .trim_end()
            .trim_end_matches(['"', '\''])
            .trim_end()
            .ends_with(['-', '[', ',']);
        let closed = after
            .trim_start_matches(['"', '\''])
            .trim_start()
            .chars()
            .next()
            .is_none_or(|next| matches!(next, ',' | ']' | '#' | '\n' | '\r'));
        let replacement = if opened && closed { map(token) } else { None };
        rewritten.push_str(replacement.as_deref().unwrap_or(token));
        rest = after;
    }
    rewritten.push_str(rest);
    rewritten
}

/// Replay the former scanner solely to recognize its published bytes.
pub(super) fn historical_yaml_list_tool_names(raw: &str, key: &str) -> String {
    rewrite_yaml_keyed_list(raw, key, |line| {
        rewrite_yaml_list_item_tokens_including_comments(line, tool_name_len, |token| {
            is_tool_family_operation(token).then(|| tool_requirement_name(token).into_owned())
        })
    })
}

/// The byte length of the plain tool-name token at the start of `text`.
pub(super) fn tool_name_len(text: &str) -> usize {
    text.find(|c: char| !is_tool_name_char(c))
        .unwrap_or(text.len())
}

fn is_tool_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.'
}

/// Replace each operation name on `line` that stands as a whole list item.
fn rewrite_line_tool_names(line: &str) -> String {
    rewrite_yaml_list_item_tokens(line, tool_name_len, |token| {
        is_tool_family_operation(token).then(|| tool_requirement_name(token).into_owned())
    })
}

fn auto_task_tool_rewrite(path: &Path, name: &str, raw: &str) -> Option<(String, ToolNameRewrite)> {
    let definition = parse_auto_task_yaml(raw).ok()?;
    let after = family_action_tool_names(&definition.template.required_tools)?;
    let healed = rewrite_yaml_list_tool_names(raw, "required_tools");
    let mut expected = definition.clone();
    expected.template.required_tools = after.clone();
    if parse_auto_task_yaml(&healed).ok().as_ref() != Some(&expected) {
        tracing::warn!(
            target: "orbit.core.tool_names",
            path = %path.display(),
            "auto-task definition names pre-family tools in a layout that cannot be rewritten \
             in place; admission still reads them as family actions"
        );
        return None;
    }
    Some((
        healed,
        ToolNameRewrite {
            kind: "auto_task",
            name: name.to_string(),
            path: path.to_path_buf(),
            before: definition.template.required_tools,
            after,
        },
    ))
}

fn write_auto_task_managed_digest(
    dir: &Path,
    name: &str,
    digest: String,
) -> Result<(), OrbitError> {
    #[cfg(any(test, feature = "test-support"))]
    if plugin_manifest_publish_hook::take_auto_task_manifest_write_failure() {
        return Err(OrbitError::Store(
            "injected auto-task manifest write failure".to_string(),
        ));
    }
    restore_managed_asset(
        dir,
        AUTO_TASK_ASSET_KIND,
        ManagedAssetLayout::YamlStem,
        name,
        digest,
    )
}

fn settle_failed_auto_task_digest_record(
    dir: &Path,
    path: &Path,
    name: &str,
    consented: &str,
    raw_digest: &str,
    healed_digest: &str,
    error: OrbitError,
) -> Result<bool, OrbitError> {
    let recorded = match load_managed_asset_manifest(
        &dir.join(MANAGED_ASSET_MANIFEST_FILE),
        AUTO_TASK_ASSET_KIND,
        ManagedAssetLayout::YamlStem,
    ) {
        Ok(manifest) => manifest.and_then(|manifest| manifest.assets.get(name).cloned()),
        Err(read_error) => {
            tracing::warn!(
                target: "orbit.core.tool_names",
                definition = name,
                %error,
                %read_error,
                "left rewritten auto-task definition in place because its managed manifest could not be re-read"
            );
            return Err(error);
        }
    };
    if recorded.as_deref() == Some(healed_digest) {
        return Ok(true);
    }
    if recorded.as_deref() == Some(raw_digest) {
        #[cfg(any(test, feature = "test-support"))]
        if plugin_manifest_publish_hook::take_auto_task_restore_failure() {
            return Err(error);
        }
        if let Err(restore) = atomic_write_text(path, consented) {
            tracing::warn!(
                target: "orbit.core.tool_names",
                definition = name,
                %error,
                %restore,
                "auto-task definition rewrite could not be restored after its managed digest was not recorded"
            );
        }
    }
    Err(error)
}

/// Rewrite one auto-task definition file whose `template.required_tools`
/// names a pre-family operation, and keep a tracked file managed. `None` when
/// the file needs nothing, cannot be parsed (doctor reports it faulty), or its
/// layout cannot be rewritten in place exactly (logged and left alone).
/// `write: false` reports the rewrite without making it.
///
/// A managed file whose rewritten body already landed on disk while its
/// manifest digest stayed at the pre-family bytes converges its digest back to
/// the healed bytes without treating an operator fork as managed.
///
/// The caller holds the workspace auto-task cursor lock when `write`.
fn heal_auto_task_definition_file(
    dir: &Path,
    path: &Path,
    write: bool,
    preserve_managed_forks: bool,
) -> Result<Option<ToolNameRewrite>, HealFileError> {
    let raw = fs::read_to_string(path).map_err(|error| {
        HealFileError::Read(OrbitError::io_with_context(
            &error,
            format!("read {}: {error}", path.display()),
        ))
    })?;
    let Ok(definition) = parse_auto_task_yaml(&raw) else {
        return Ok(None);
    };
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(definition.name.as_str())
        .to_string();
    let raw_digest = sha256_hex(raw.as_bytes());
    let tracked = load_managed_asset_manifest(
        &dir.join(MANAGED_ASSET_MANIFEST_FILE),
        AUTO_TASK_ASSET_KIND,
        ManagedAssetLayout::YamlStem,
    )
    .map_err(HealFileError::Write)?
    .and_then(|manifest| manifest.assets.get(&name).cloned());
    let state_dir = dir.parent().map(|root| root.join("state"));

    if let Some((healed, rewrite)) = auto_task_tool_rewrite(path, &name, &raw) {
        if preserve_managed_forks
            && tracked
                .as_deref()
                .is_some_and(|expected| expected != raw_digest)
        {
            return Ok(None);
        }
        if write {
            let is_managed = tracked.as_deref() == Some(raw_digest.as_str());
            if is_managed && let Some(state_dir) = state_dir.as_deref() {
                retain_tool_name_original(
                    state_dir,
                    AUTO_TASK_ORIGINALS_SUBDIR,
                    &raw,
                    &raw_digest,
                    "auto-task definition",
                )
                .map_err(HealFileError::Write)?;
            }
            #[cfg(any(test, feature = "test-support"))]
            plugin_manifest_publish_hook::before_auto_task_publish();
            atomic_write_text(path, &healed).map_err(|error| {
                HealFileError::Write(OrbitError::io_with_context(
                    &error,
                    format!("rewrite {}: {error}", path.display()),
                ))
            })?;
            // The manifest proves Orbit wrote the old bytes; the rename is
            // Orbit's too, so the file stays managed rather than reading as a
            // fork.
            if is_managed {
                let healed_digest = sha256_hex(healed.as_bytes());
                if let Err(error) =
                    write_auto_task_managed_digest(dir, &name, healed_digest.clone())
                {
                    settle_failed_auto_task_digest_record(
                        dir,
                        path,
                        &name,
                        &raw,
                        &raw_digest,
                        &healed_digest,
                        error,
                    )
                    .map_err(HealFileError::Write)?;
                }
            }
        }
        return Ok(Some(rewrite));
    }

    // Torn pair recovery: the rewritten definition already landed on disk, but
    // the managed manifest still holds the pre-family digest.
    if let Some(tracked_digest) = tracked
        && tracked_digest != raw_digest
        && let Some(rewrite) = consented_yaml_tool_rewrite(
            state_dir.as_deref(),
            AUTO_TASK_ORIGINALS_SUBDIR,
            "required_tools",
            &raw,
            &tracked_digest,
            |bytes| sha256_hex(bytes),
            |original| auto_task_tool_rewrite(path, &name, original),
        )
    {
        if write {
            write_auto_task_managed_digest(dir, &name, raw_digest).map_err(HealFileError::Write)?;
        }
        return Ok(Some(rewrite));
    }

    Ok(None)
}

/// [`heal_auto_task_definition_file`] over every regular `*.yaml` file in
/// `<orbit_root>/auto_tasks`. A file that fails to read is logged and
/// skipped, so one bad file never stops the rest converging.
pub(crate) fn heal_auto_task_catalog(
    orbit_root: &Path,
    write: bool,
) -> Result<Vec<ToolNameRewrite>, OrbitError> {
    heal_auto_task_catalog_with_fork_policy(orbit_root, write, false)
}

/// Rewrite pre-family names during workspace sync while preserving edits to a
/// tracked definition. Upgrade and load paths use `heal_auto_task_catalog`
/// and still migrate every stored definition, including forks.
pub(crate) fn heal_workspace_sync_auto_task_catalog(
    orbit_root: &Path,
    write: bool,
) -> Result<Vec<ToolNameRewrite>, OrbitError> {
    heal_auto_task_catalog_with_fork_policy(orbit_root, write, true)
}

fn heal_auto_task_catalog_with_fork_policy(
    orbit_root: &Path,
    write: bool,
    preserve_managed_forks: bool,
) -> Result<Vec<ToolNameRewrite>, OrbitError> {
    let dir = auto_tasks_dir(orbit_root);
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        _ => return Ok(Vec::new()),
    }
    let mut paths = fs::read_dir(&dir)
        .map_err(|error| {
            OrbitError::io_with_context(&error, format!("read {}: {error}", dir.display()))
        })?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "yaml")
        })
        .collect::<Vec<_>>();
    paths.sort();
    let mut rewrites = Vec::new();
    let mut first_write_error: Option<OrbitError> = None;
    for path in paths {
        match heal_auto_task_definition_file(&dir, &path, write, preserve_managed_forks) {
            Ok(Some(rewrite)) => rewrites.push(rewrite),
            Ok(None) => {}
            Err(HealFileError::Read(error)) => tracing::warn!(
                target: "orbit.core.tool_names",
                path = %path.display(),
                %error,
                "skipped rewriting pre-family tool names in an auto-task definition"
            ),
            Err(HealFileError::Write(error)) => {
                tracing::warn!(
                    target: "orbit.core.tool_names",
                    path = %path.display(),
                    %error,
                    "failed to persist auto-task tool-name migration"
                );
                if first_write_error.is_none() {
                    first_write_error = Some(error);
                }
            }
        }
    }
    if write {
        record_tool_name_rewrites(&orbit_root.join("state"), &rewrites);
    }
    if let Some(error) = first_write_error {
        return Err(error);
    }
    Ok(rewrites)
}

/// Append each rewrite to the root's ledger and log it. Recording is
/// bookkeeping: a failure is logged, never fails the rewrite it describes.
pub(crate) fn record_tool_name_rewrites(state_dir: &Path, rewrites: &[ToolNameRewrite]) {
    if rewrites.is_empty() {
        return;
    }
    for rewrite in rewrites {
        tracing::info!(
            target: "orbit.core.tool_names",
            kind = rewrite.kind,
            name = rewrite.name.as_str(),
            path = %rewrite.path.display(),
            before = ?rewrite.before,
            after = ?rewrite.after,
            "rewrote stored pre-family tool names to family actions"
        );
    }
    let ledger = state_dir.join(TOOL_NAME_MIGRATION_LEDGER);
    let at = Utc::now().to_rfc3339();
    let result = (|| {
        create_private_dir_all(state_dir)?;
        let mut content = match fs::read_to_string(&ledger) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        for rewrite in rewrites {
            let line = serde_json::json!({ "at": at, "rewrite": rewrite });
            content.push_str(&line.to_string());
            content.push('\n');
        }
        atomic_write_text(&ledger, &content)
    })();
    if let Err(error) = result {
        tracing::warn!(
            target: "orbit.core.tool_names",
            path = %ledger.display(),
            %error,
            "skipped recording tool name rewrites"
        );
    }
}
