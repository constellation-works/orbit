//! Concrete repository for policy definitions (`<name>.yaml` Policy
//! resources), with a workspace directory optionally layered over a global
//! one.
//!
//! Reached only through [`FileSnapshot::policy_def`] (read-only) and
//! [`FileTx::policy_def`] (read-write inside [`FileStore::write`]). The
//! directory layout is `driver/file/policy_def_store`'s; this repository owns
//! the resource format, its mapping to [`PolicyDef`] and the layered read: a
//! name defined in both directories reads as [`PolicyDef::merged`], and a
//! write goes to the workspace (primary) directory. Seeding the shipped
//! defaults is the calling operation's rule.
//!
//! [`FileStore::write`]: crate::file_store::FileStore::write

use orbit_common::OrbitError;
use orbit_common::protocol::yaml::parse_policy_resource;
use orbit_types::policy::PolicyDef;
use std::fs;
use std::marker::PhantomData;

use crate::driver::file::policy_def_store::{PolicyDefDir, PolicyDefDirs};
use crate::driver::file::yaml::write_yaml_atomic_with;
use crate::file_store::{FileSnapshot, FileTx};

/// Concrete policy definition repository scoped to a [`FileSnapshot`]
/// (read-only) or a [`FileTx`] (read-write).
pub struct PolicyDefRepository<'a, Access> {
    dirs: &'a PolicyDefDirs,
    _access: PhantomData<&'a Access>,
}

impl<'a, 's> PolicyDefRepository<'a, FileSnapshot<'s, PolicyDefDirs>> {
    pub(crate) fn for_snapshot(snapshot: &'a FileSnapshot<'s, PolicyDefDirs>) -> Self {
        Self {
            dirs: snapshot.layout(),
            _access: PhantomData,
        }
    }
}

impl<'a, 'tx> PolicyDefRepository<'a, FileTx<'tx, PolicyDefDirs>> {
    pub(crate) fn for_tx(tx: &'a FileTx<'tx, PolicyDefDirs>) -> Self {
        Self {
            dirs: tx.layout(),
            _access: PhantomData,
        }
    }

    /// Write `def` to the primary directory, replacing any earlier
    /// definition there.
    pub fn put(&self, def: &PolicyDef) -> Result<(), OrbitError> {
        let dir = &self.dirs.primary;
        def.validate()?;
        let path = dir.path(&def.name)?;
        dir.ensure_layout()?;
        write_yaml_atomic_with(&path, &def.to_resource(dir.host_policy), |e| {
            OrbitError::InvalidInput(format!("failed to serialize policy {}: {e}", def.name))
        })
    }

    /// Write `def` to the primary directory while keeping `metadata.labels` and
    /// `metadata.annotations` from the existing file on disk (without
    /// overriding annotations that `def.to_resource` itself sets). Any entry in
    /// `fallback_annotations` is inserted only when neither `def.to_resource`
    /// nor the existing file sets that key.
    pub fn put_preserving_metadata(
        &self,
        def: &PolicyDef,
        fallback_annotations: &[(&str, &str)],
    ) -> Result<(), OrbitError> {
        let dir = &self.dirs.primary;
        def.validate()?;
        let path = dir.path(&def.name)?;
        dir.ensure_layout()?;
        let mut resource = def.to_resource(dir.host_policy);
        if path.exists() {
            let content = fs::read_to_string(&path).map_err(|e| OrbitError::Io(e.to_string()))?;
            let existing = parse_policy_resource(&content, &format!("policy {}", def.name))?;
            resource.metadata.labels = existing.metadata.labels;
            for (key, value) in existing.metadata.annotations {
                resource.metadata.annotations.entry(key).or_insert(value);
            }
        }
        for (key, value) in fallback_annotations {
            resource
                .metadata
                .annotations
                .entry((*key).to_string())
                .or_insert_with(|| (*value).to_string());
        }
        write_yaml_atomic_with(&path, &resource, |e| {
            OrbitError::InvalidInput(format!("failed to serialize policy {}: {e}", def.name))
        })
    }
}

impl<Access> PolicyDefRepository<'_, Access> {
    /// Every policy definition, ordered by name, layered as the module
    /// describes.
    pub fn list(&self) -> Result<Vec<PolicyDef>, OrbitError> {
        let Some(global) = &self.dirs.global else {
            return list_dir(&self.dirs.primary);
        };
        let global_defs = list_dir(global)?;
        let mut merged = list_dir(&self.dirs.primary)?;
        for def in global_defs {
            if let Some(existing) = merged
                .iter_mut()
                .find(|candidate| candidate.name == def.name)
            {
                *existing = PolicyDef::merged(&def, existing)?;
            } else {
                merged.push(def);
            }
        }
        merged.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(merged)
    }

    /// The definition named `name`, layered as the module describes.
    pub fn get(&self, name: &str) -> Result<Option<PolicyDef>, OrbitError> {
        let Some(global) = &self.dirs.global else {
            return get_in_dir(&self.dirs.primary, name);
        };
        let workspace = get_in_dir(&self.dirs.primary, name)?;
        let global = get_in_dir(global, name)?;
        match (global, workspace) {
            (Some(global), Some(workspace)) => Ok(Some(PolicyDef::merged(&global, &workspace)?)),
            (None, Some(workspace)) => Ok(Some(workspace)),
            (Some(global), None) => Ok(Some(global)),
            (None, None) => Ok(None),
        }
    }

    /// Whether the file for `def.name` in the primary directory is byte-for-byte
    /// identical to what Orbit writes for `def` without host annotations (including
    /// timestamps), allowing only `fsProfiles` key order differences from `HashMap`.
    pub fn primary_matches_unannotated_render(&self, def: &PolicyDef) -> Result<bool, OrbitError> {
        if def.created_at.is_none() || def.updated_at.is_none() {
            return Ok(false);
        }
        let path = self.dirs.primary.path(&def.name)?;
        if !path.exists() {
            return Ok(false);
        }
        let raw = fs::read_to_string(&path).map_err(|e| OrbitError::Io(e.to_string()))?;
        let Ok(raw_value) = serde_yaml::from_str::<serde_yaml::Value>(&raw) else {
            return Ok(false);
        };
        let Ok(mut rendered) = serde_yaml::to_value(def.to_resource(false)) else {
            return Ok(false);
        };
        if let (Some(raw_profiles), Some(rendered_profiles)) = (
            raw_value
                .get("spec")
                .and_then(|spec| spec.get("fsProfiles"))
                .and_then(serde_yaml::Value::as_mapping),
            rendered
                .get_mut("spec")
                .and_then(|spec| spec.get_mut("fsProfiles"))
                .and_then(serde_yaml::Value::as_mapping_mut),
        ) {
            let mut ordered = serde_yaml::Mapping::with_capacity(rendered_profiles.len());
            for key in raw_profiles.keys() {
                let Some(value) = rendered_profiles.remove(key) else {
                    return Ok(false);
                };
                ordered.insert(key.clone(), value);
            }
            if !rendered_profiles.is_empty() {
                return Ok(false);
            }
            *rendered_profiles = ordered;
        }
        Ok(serde_yaml::to_string(&rendered).is_ok_and(|text| text == raw))
    }
}

fn list_dir(dir: &PolicyDefDir) -> Result<Vec<PolicyDef>, OrbitError> {
    let names = dir.names()?;
    let mut defs = Vec::with_capacity(names.len());
    for name in names {
        if let Some(def) = get_in_dir(dir, &name)? {
            defs.push(def);
        }
    }
    defs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(defs)
}

fn get_in_dir(dir: &PolicyDefDir, name: &str) -> Result<Option<PolicyDef>, OrbitError> {
    let path = dir.path(name)?;
    if !path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path).map_err(|e| OrbitError::Io(e.to_string()))?;
    let def = parse_policy_def(&content, format!("policy {name}"), dir.host_policy)?;
    Ok(Some(def))
}

fn parse_policy_def(
    content: &str,
    label: String,
    host_policy: bool,
) -> Result<PolicyDef, OrbitError> {
    let doc = parse_policy_resource(content, &label)?;
    let def = PolicyDef::from_resource(doc, host_policy);
    def.validate()?;
    Ok(def)
}
