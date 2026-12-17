use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt::{Display, Formatter};
use std::str::FromStr;

use crate::record::RecordError;

/// Validated single-line dedupe key for automatic friction submissions.
///
/// Keyed submissions persist this value in the SQLite `automatic_dedupe_key`
/// column so lookups do not depend on mutable report body text. Legacy records
/// written before that column existed still match their embedded `dedupe-key:`
/// line when the column is `NULL`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FrictionDedupeKey(String);

impl FrictionDedupeKey {
    /// Parse a single non-empty line as an automatic friction dedupe key.
    pub fn new(raw: impl Into<String>) -> Result<Self, RecordError> {
        let raw = raw.into();
        if raw.trim().is_empty() || raw.contains(['\n', '\r']) {
            return Err(RecordError::Invalid(
                "friction dedupe key must be a single non-empty line".to_string(),
            ));
        }
        Ok(Self(raw))
    }

    /// The validated key text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Exact legacy body-marker line including its trailing newline.
    ///
    /// Legacy rows recorded before `automatic_dedupe_key` existed are matched
    /// on this full line so a longer key sharing this prefix stays distinct.
    // compat-until: 2027-01-03 (9fdb3160c)
    pub fn legacy_body_marker_line(&self) -> String {
        format!("dedupe-key: {}\n", self.0)
    }

    /// Consume the key and return its underlying text.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl Display for FrictionDedupeKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for FrictionDedupeKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for FrictionDedupeKey {
    type Err = RecordError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl TryFrom<String> for FrictionDedupeKey {
    type Error = RecordError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl TryFrom<&str> for FrictionDedupeKey {
    type Error = RecordError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum FrictionStatus {
    #[default]
    Open,
    Triaged,
    Resolved,
}

impl FrictionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            FrictionStatus::Open => "open",
            FrictionStatus::Triaged => "triaged",
            FrictionStatus::Resolved => "resolved",
        }
    }
}

impl Display for FrictionStatus {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FrictionStatus {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(FrictionStatus::Open),
            "triaged" => Ok(FrictionStatus::Triaged),
            "resolved" => Ok(FrictionStatus::Resolved),
            other => Err(format!("unknown friction status: {other}")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FrictionRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    pub id: String,
    /// The record's handle in lists, tables, and search.
    ///
    /// Author-supplied through `orbit.friction.add` / `.update`, and filled in
    /// from the body at write time when the author supplies none. `None` for a
    /// record written before the field existed; those derive a handle on read
    /// (`orbit_common::governance::friction::effective_title`), so no migration is owed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Model identifier for this friction record (per-invocation actual execution).
    pub model: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub status: FrictionStatus,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub during_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by_task: Option<String>,
    /// The workspace that owns this friction when it is not the one holding
    /// the record: curation's `rehome_required` disposition, or — on a record
    /// a move resolved — where the moved copy now lives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rehome_to: Option<String>,
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FrictionFrontmatter {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub model: String,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub status: FrictionStatus,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub during_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rehome_to: Option<String>,
}
