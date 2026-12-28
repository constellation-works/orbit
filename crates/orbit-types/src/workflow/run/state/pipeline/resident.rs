//! Resident checkpoint refusals recorded on a run.

use serde::{Deserialize, Serialize};

/// Stable machine-readable classification of why a resident checkpoint or
/// record failed validation or redaction safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidentCheckpointRefusalCode {
    /// The record failed schema, size, or field validation (`resident_record_invalid`).
    ResidentRecordInvalid,
    /// The record contained sensitive text requiring redaction
    /// (`resident_record_redaction_refused`).
    ResidentRecordRedactionRefused,
    /// Checkpoint admission refused the record outside schema parsing
    /// (`resident_checkpoint_invalid`).
    ResidentCheckpointInvalid,
}

impl ResidentCheckpointRefusalCode {
    /// Stable snake_case identifier matching the serialized JSON form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ResidentRecordInvalid => "resident_record_invalid",
            Self::ResidentRecordRedactionRefused => "resident_record_redaction_refused",
            Self::ResidentCheckpointInvalid => "resident_checkpoint_invalid",
        }
    }
}

impl std::fmt::Display for ResidentCheckpointRefusalCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Latest rejected checkpoint validation refusal observed for a live resident
/// cycle on this run, so terminal synthesis can surface the cause and field
/// instead of reporting an unknown termination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResidentCheckpointRefusal {
    pub cycle: String,
    pub code: ResidentCheckpointRefusalCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub message: String,
}
