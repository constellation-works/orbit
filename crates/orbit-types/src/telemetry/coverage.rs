//! What a grouped figure covers and what it leaves out.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The reconciliation a grouped, filtered or joined figure reports beside its
/// rows: `population == counted + excluded` over records, and
/// `groups == listed rows + groups_omitted` over groups.
///
/// The record equation holds by construction, because the builder derives the
/// population from the parts. Callers must therefore count every record they
/// read into exactly one part.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FigureCoverage {
    /// What one record is, such as `task` or `audit_event`.
    pub unit: String,
    /// The eligible records.
    pub population: u64,
    /// The records that fall in at least one group, listed or not.
    pub counted: u64,
    /// The eligible records in no group, by reason. A known reason is present
    /// even at zero.
    pub excluded: BTreeMap<String, u64>,
    /// Whether one record can count in several groups. The groups then sum to
    /// more than `counted`, so their sum is not a total.
    pub groups_overlap: bool,
    /// The groups found, listed or not.
    pub groups: u64,
    /// The groups found but not listed, by reason.
    pub groups_omitted: BTreeMap<String, u64>,
    /// Whether a cut source read left records that neither `counted` nor
    /// `excluded` holds, so `population` is a floor. Absent when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

impl FigureCoverage {
    /// A figure that places `counted` records in `groups` groups.
    pub fn new(unit: &str, counted: u64, groups: u64) -> Self {
        Self {
            unit: unit.to_string(),
            population: counted,
            counted,
            groups,
            ..Self::default()
        }
    }

    /// Add `count` eligible records that `reason` keeps out of every group.
    #[must_use]
    pub fn excluding(mut self, reason: &str, count: u64) -> Self {
        self.population += count;
        *self.excluded.entry(reason.to_string()).or_default() += count;
        self
    }

    /// Record that `count` of the groups are not listed because of `reason`.
    #[must_use]
    pub fn omitting(mut self, reason: &str, count: u64) -> Self {
        *self.groups_omitted.entry(reason.to_string()).or_default() += count;
        self
    }

    /// Mark a population that is incomplete when `cut` says the source read
    /// stopped short.
    #[must_use]
    pub fn partial_if(mut self, cut: bool) -> Self {
        self.partial = cut;
        self
    }

    /// Mark groups that share records.
    #[must_use]
    pub fn overlapping(mut self) -> Self {
        self.groups_overlap = true;
        self
    }
}
