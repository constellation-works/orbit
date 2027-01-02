//! Reading, parsing, merging, and editing TOML documents.

use orbit_common::OrbitError;
use std::path::Path;

use super::load::ConfigDocument;
use crate::config_io::read_config_file;

pub(super) fn read_config_document(path: &Path) -> Result<Option<ConfigDocument>, OrbitError> {
    let Some(raw) = read_config_file(path)? else {
        return Ok(None);
    };
    parse_config_document(path, &raw).map(Some)
}

/// Parse one file. Retired spellings are not translated here. The loader checks
/// each document against its layer, and only the deprecated
/// `machine.worker_containment_strict` is translated, by
/// [`crate::alias::translate_worker_containment_strict`].
pub(super) fn parse_config_document(path: &Path, raw: &str) -> Result<ConfigDocument, OrbitError> {
    let value = toml::from_str(raw)
        .map_err(|err| crate::config_document::invalid_runtime_config(path, err))?;
    if let Some(patterns) = crate::config_document::read_typed_config_value::<Vec<String>>(
        &value,
        "worktree.reclaim",
        path,
    )? {
        for pattern in patterns {
            orbit_common::fs::path_glob::RelativePathGlob::new(&pattern)
                .map_err(|error| OrbitError::InvalidInput(format!("worktree.reclaim: {error}")))?;
        }
    }
    Ok(ConfigDocument {
        path: path.to_path_buf(),
        value,
    })
}

pub(super) fn empty_document() -> toml::Value {
    toml::Value::Table(toml::map::Map::new())
}

pub(super) fn merge_tables(base: &mut toml::Value, overlay: &toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base), toml::Value::Table(overlay)) => {
            for (key, value) in overlay {
                match base.get_mut(key) {
                    Some(existing) => merge_tables(existing, value),
                    None => {
                        base.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (base, overlay) => *base = overlay.clone(),
    }
}

pub(super) fn crew_entry<'a>(
    document: &'a toml::Value,
    name: &str,
) -> Option<&'a toml::map::Map<String, toml::Value>> {
    document
        .as_table()?
        .get("crews")?
        .as_table()?
        .get(name)?
        .as_table()
}
