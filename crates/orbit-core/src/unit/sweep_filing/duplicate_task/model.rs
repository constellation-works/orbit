use orbit_common::OrbitError;
use orbit_types::task::CodeScanningAlertEvidence;
use serde_json::Value;

use super::lookup::DuplicateMatchKind;
use super::matching::canonical_text;

#[derive(Debug, Clone)]
pub(crate) struct DuplicateCandidate {
    pub(super) exact_tag: String,
    pub(super) fingerprints: Vec<CoverageFingerprint>,
    pub(super) completed_fingerprints: Vec<CoverageFingerprint>,
    pub(super) rejected_owner_fingerprint: Option<CoverageFingerprint>,
}

impl DuplicateCandidate {
    pub(crate) fn new(exact_tag: String, fingerprints: Vec<CoverageFingerprint>) -> Self {
        Self {
            exact_tag,
            fingerprints,
            completed_fingerprints: Vec::new(),
            rejected_owner_fingerprint: None,
        }
    }

    pub(crate) fn with_completed_fingerprints(
        mut self,
        fingerprints: Vec<CoverageFingerprint>,
    ) -> Self {
        self.completed_fingerprints = fingerprints;
        self
    }

    /// Suppress the candidate while a task rejected under its exact key still
    /// records everything `fingerprint` names. A rejection that points at a
    /// covering owner is a duplicate verdict, not one on the finding, and never
    /// suppresses.
    pub(crate) fn with_rejected_owner_fingerprint(
        mut self,
        fingerprint: CoverageFingerprint,
    ) -> Self {
        self.rejected_owner_fingerprint = Some(fingerprint);
        self
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CoverageFingerprint {
    pub(super) name: &'static str,
    pub(super) anchors: Vec<CoverageAnchor>,
    /// Anchor `field` names that a rejected-owner match must satisfy together
    /// from one per-alert ledger bullet. Empty keeps whole-text matching.
    pub(super) colocated_fields: &'static [&'static str],
    /// The alert those fields describe, matched against a rejected task's
    /// typed creation decision instead of its ledger prose.
    pub(super) colocated_alert: Option<ColocatedAlert>,
}

impl CoverageFingerprint {
    pub(crate) fn new(name: &'static str, anchors: Vec<CoverageAnchor>) -> Self {
        Self {
            name,
            anchors,
            colocated_fields: &[],
            colocated_alert: None,
        }
    }

    /// Require `fields` to co-occur in one ledger bullet when the rejected
    /// task records a per-alert ledger. A body without that ledger, such as
    /// a single-alert record, still matches these anchors across the whole
    /// task text.
    pub(crate) fn with_colocated_fields(mut self, fields: &'static [&'static str]) -> Self {
        self.colocated_fields = fields;
        self
    }

    /// Bind the colocated fields to `alert` for a rejected task that records
    /// its alerts as a typed creation decision.
    pub(crate) fn with_colocated_alert(mut self, alert: ColocatedAlert) -> Self {
        self.colocated_alert = Some(alert);
        self
    }
}

/// One alert's number and location, compared as values against the alerts a
/// rejected task's typed creation decision owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColocatedAlert {
    pub(super) number: u64,
    pub(super) path: String,
    /// `(start, end)`; a missing end is the start line, as the prose renders.
    pub(super) lines: Option<(u64, u64)>,
}

impl ColocatedAlert {
    pub(crate) fn new(
        number: u64,
        path: impl Into<String>,
        start_line: Option<u64>,
        end_line: Option<u64>,
    ) -> Self {
        Self {
            number,
            path: path.into(),
            lines: start_line.map(|start| (start, end_line.unwrap_or(start))),
        }
    }

    pub(super) fn of(evidence: &CodeScanningAlertEvidence) -> Self {
        Self::new(
            evidence.number,
            evidence.path.as_str(),
            evidence.start_line,
            evidence.end_line,
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CoverageAnchor {
    pub(super) field: &'static str,
    pub(super) value: String,
}

impl CoverageAnchor {
    pub(crate) fn new(field: &'static str, value: impl Into<String>) -> Self {
        Self {
            field,
            value: value.into(),
        }
    }
}

/// The task a duplicate match was derived from. Internal and never
/// serialized: the rendered evidence keeps its own `matched_fields` rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DuplicateMatchSource {
    /// The matched task is itself the source of the match.
    MatchedOwner,
    /// The match came from this rejected exact-key task, whose rejection
    /// pointed at (or, for a rejected-owner match, is) the matched task.
    RejectedTask { task_id: String },
}

#[derive(Debug, Clone)]
pub(crate) struct DuplicateTaskMatch {
    pub task_id: String,
    pub match_kind: DuplicateMatchKind,
    pub evidence: Value,
    pub source: DuplicateMatchSource,
}

impl DuplicateTaskMatch {
    /// A match whose source is the matched task itself.
    pub(crate) fn owned(task_id: String, match_kind: DuplicateMatchKind, evidence: Value) -> Self {
        Self {
            task_id,
            match_kind,
            evidence,
            source: DuplicateMatchSource::MatchedOwner,
        }
    }

    /// The task whose identity record supplied the match: the original
    /// rejected task when there is one, else the matched owner.
    pub(crate) fn source_task_id(&self) -> &str {
        match &self.source {
            DuplicateMatchSource::MatchedOwner => &self.task_id,
            DuplicateMatchSource::RejectedTask { task_id } => task_id,
        }
    }
}

pub(super) fn validate_candidate(candidate: &DuplicateCandidate) -> Result<(), OrbitError> {
    if candidate.exact_tag.trim().is_empty()
        || candidate.fingerprints.is_empty()
        || candidate
            .fingerprints
            .iter()
            .any(|fingerprint| fingerprint.anchors.is_empty())
        || candidate
            .fingerprints
            .iter()
            .flat_map(|fingerprint| &fingerprint.anchors)
            .any(|anchor| canonical_text(&anchor.value).trim().is_empty())
    {
        return Err(OrbitError::InvalidInput(
            "duplicate-task candidate has an incomplete coverage fingerprint".to_string(),
        ));
    }
    Ok(())
}
