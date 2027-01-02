//! Concrete repository for skills (`SKILL.md` and optional `meta.json` per
//! skill directory).
//!
//! Reached through [`FileSnapshot::skill`]. The directory layout and
//! workspace-over-global lookup belong to `driver/file/skill_store`.
//! Skills are read-only to Orbit; bootstrap installs them.

use orbit_common::{NotFoundKind, OrbitError};
use std::fs;
use std::path::Path;

use super::markdown::parse_skill_markdown;
use super::metadata::parse_meta_json;
use crate::contract::{SkillCatalogDoctorRow, SkillCatalogDoctorStatus};
use crate::driver::file::skill_store::SkillDirs;
use crate::file_store::FileSnapshot;

/// Read-only skill validation scoped to a snapshot.
pub struct SkillRepository<'a> {
    dirs: &'a SkillDirs,
}

impl<'a> SkillRepository<'a> {
    pub(crate) fn for_snapshot(snapshot: &'a FileSnapshot<'_, SkillDirs>) -> Self {
        Self {
            dirs: snapshot.layout(),
        }
    }

    /// One row per candidate skill, ordered by id, saying whether it loads.
    pub fn doctor(&self) -> Result<Vec<SkillCatalogDoctorRow>, OrbitError> {
        let mut ids = self.dirs.candidate_ids()?;
        ids.sort();
        let mut rows = Vec::new();
        for id in ids {
            let path = self.dirs.candidate_path(&id)?;
            match self.get(&id) {
                Ok(()) => rows.push(SkillCatalogDoctorRow {
                    skill_id: id,
                    path,
                    status: SkillCatalogDoctorStatus::Ok,
                    message: String::new(),
                }),
                Err(err) => {
                    let status = if path.is_dir() && !path.join("SKILL.md").exists() {
                        SkillCatalogDoctorStatus::Warning
                    } else {
                        SkillCatalogDoctorStatus::Error
                    };
                    rows.push(SkillCatalogDoctorRow {
                        skill_id: id,
                        path,
                        status,
                        message: err.to_string(),
                    });
                }
            }
        }
        Ok(rows)
    }

    /// Checks that the skill `skill_id` loads (workspace first, then global)
    /// and returns no record. Not found when neither exists.
    pub fn get(&self, skill_id: &str) -> Result<(), OrbitError> {
        let workspace = self.dirs.workspace_dir(skill_id)?;
        if workspace.exists() {
            return load_skill_from_dir(skill_id, &workspace);
        }
        let global = self.dirs.global_dir(skill_id)?;
        if global.exists() {
            load_skill_from_dir(skill_id, &global)
        } else {
            Err(OrbitError::not_found(
                NotFoundKind::Skill,
                skill_id.to_string(),
            ))
        }
    }
}

/// Load a skill from a specific directory on disk.
fn load_skill_from_dir(skill_id: &str, dir: &Path) -> Result<(), OrbitError> {
    if !dir.is_dir() {
        return Err(OrbitError::SkillValidation(format!(
            "skill path is not a directory: {}",
            dir.display()
        )));
    }

    let skill_md_path = dir.join("SKILL.md");
    if !skill_md_path.exists() {
        return Err(OrbitError::SkillValidation(format!(
            "skill directory '{}' is missing SKILL.md for skill '{}'",
            dir.display(),
            skill_id,
        )));
    }
    let content = fs::read_to_string(&skill_md_path).map_err(|e| OrbitError::Io(e.to_string()))?;
    parse_skill_markdown(&content)?;

    let meta_path = dir.join("meta.json");
    if meta_path.exists() {
        parse_meta_json(&meta_path)?;
    }
    Ok(())
}
