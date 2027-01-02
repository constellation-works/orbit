//! Directory layout of skills: one `<skill-id>/` directory holding `SKILL.md`
//! (and optionally `meta.json`) per skill under a workspace root,
//! layered over a global root of shipped skills.

use orbit_common::OrbitError;
use std::fs;
use std::path::PathBuf;

pub use crate::contract::{SkillCatalogDoctorRow, SkillCatalogDoctorStatus};

/// Workspace skills override same-named global skills (MergeByKey).
#[derive(Debug, Clone)]
pub struct SkillDirs {
    root: PathBuf,
    global_root: PathBuf,
}

impl SkillDirs {
    /// Skills under `workspace_root`, layered over `global_root`.
    pub fn layered(workspace_root: PathBuf, global_root: PathBuf) -> Self {
        Self {
            root: workspace_root,
            global_root,
        }
    }

    /// The workspace directory of `skill_id`.
    pub(crate) fn workspace_dir(&self, skill_id: &str) -> Result<PathBuf, OrbitError> {
        validate_skill_id(skill_id)?;
        Ok(self.root.join(skill_id))
    }

    /// The global directory of `skill_id`.
    pub(crate) fn global_dir(&self, skill_id: &str) -> Result<PathBuf, OrbitError> {
        validate_skill_id(skill_id)?;
        Ok(self.global_root.join(skill_id))
    }

    /// Every candidate skill id, with workspace IDs taking precedence.
    pub(crate) fn candidate_ids(&self) -> Result<Vec<String>, OrbitError> {
        let mut ids = collect_candidate_ids(&self.root)?;
        let global_ids = collect_candidate_ids(&self.global_root)?;
        let workspace_set: std::collections::HashSet<String> = ids.iter().cloned().collect();
        for id in global_ids {
            if !workspace_set.contains(&id) {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    /// The directory that answers for `skill_id`: the workspace one when it
    /// exists, otherwise the global one.
    pub(crate) fn candidate_path(&self, skill_id: &str) -> Result<PathBuf, OrbitError> {
        let workspace = self.workspace_dir(skill_id)?;
        if workspace.exists() {
            Ok(workspace)
        } else {
            Ok(self.global_root.join(skill_id))
        }
    }
}

fn validate_skill_id(skill_id: &str) -> Result<(), OrbitError> {
    if skill_id.trim().is_empty() {
        return Err(OrbitError::SkillValidation(
            "skill id must not be empty".to_string(),
        ));
    }
    orbit_common::fs::path::validate_single_path_component(skill_id, "skill")
}

/// Collect skill candidate IDs from a single directory.
fn collect_candidate_ids(root: &std::path::Path) -> Result<Vec<String>, OrbitError> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(root).map_err(|e| OrbitError::Io(e.to_string()))?;
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| OrbitError::Io(e.to_string()))?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|v| v.to_str()) else {
            continue;
        };
        ids.push(name.to_string());
    }
    Ok(ids)
}
