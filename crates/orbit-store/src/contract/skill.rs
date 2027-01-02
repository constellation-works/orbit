//! Skill catalog doctor rows.

use serde::Serialize;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub enum SkillCatalogDoctorStatus {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SkillCatalogDoctorRow {
    pub skill_id: String,
    pub path: PathBuf,
    pub status: SkillCatalogDoctorStatus,
    pub message: String,
}
