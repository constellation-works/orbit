use serde::{Deserialize, Serialize};

#[cfg(doc)]
use super::ClaimSettlementRecord;
use super::LeafInvocationReport;

/// A follower's late report of the reasoning effort a leaf it already settled
/// ran at [ORB-24115]: the effort its settlement did not carry, read afterwards
/// from the follower's own records by the rule it reports at settlement. The
/// owner keeps it in its own immutable row beside the claim, and a claim
/// inspection fills an absent [`ClaimSettlementRecord::reasoning_effort`] from
/// it, so the agent scorecards count it exactly as a reported settlement.
/// Attribution only, like the settlement's own report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LateLeafEffort {
    /// The machine that reported it: the claim's executing machine, from the
    /// trusted session, never from the report.
    pub machine_id: String,
    /// The leaf run the claim was bound to.
    pub run_id: String,
    /// The effort's wire name, or `null` for the provider default. Always
    /// present: a report of an unknown effort is never sent.
    pub reasoning_effort: Option<String>,
    /// The crew the leaf run used, as the report carried it [ORB-24206]. Absent
    /// when the follower predates the field or did not know the crew. The
    /// attempt is keyed to this crew and the model read with it, not to the
    /// task's crew at the attempt's start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<String>,
    pub recorded_at: String,
}

impl LateLeafEffort {
    /// Whether `other` reports the same effort for the same leaf.
    #[must_use]
    pub fn same_fact(&self, other: &Self) -> bool {
        self.machine_id == other.machine_id
            && self.run_id == other.run_id
            && self.reasoning_effort == other.reasoning_effort
    }
}

/// A crew added to an already-recorded late effort report. Kept in its own
/// immutable row so a newer follower can enrich a crewless report without
/// rewriting the effort row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LateLeafCrew {
    /// The machine that reported it: the claim's executing machine, from the
    /// trusted session, never from the report.
    pub machine_id: String,
    /// The leaf run the claim was bound to.
    pub run_id: String,
    /// The effort report this crew enriches.
    pub reasoning_effort: Option<String>,
    /// The crew the leaf run used.
    pub crew: String,
    pub recorded_at: String,
}

/// A follower's late report of the model a leaf it already settled ran its
/// implementing agent on [ORB-24150], read from the follower's own records
/// by the rule that reads the effort (the leaf's main implementing
/// invocation, else its latest matching launch record), never from a crew
/// name or configuration. Kept in its own immutable row beside the claim;
/// a claim inspection fills an absent [`ClaimSettlementRecord::crew_model`]
/// from it. Attribution only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LateLeafModel {
    /// The machine that reported it: the claim's executing machine, from the
    /// trusted session, never from the report.
    pub machine_id: String,
    /// The leaf run the claim was bound to.
    pub run_id: String,
    pub crew_model: String,
    pub recorded_at: String,
}

impl LateLeafModel {
    /// Whether `other` reports the same model for the same leaf.
    #[must_use]
    pub fn same_fact(&self, other: &Self) -> bool {
        self.machine_id == other.machine_id
            && self.run_id == other.run_id
            && self.crew_model == other.crew_model
    }
}

/// What recording a late model report for a settled claim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LateLeafModelWrite {
    /// The report was recorded.
    Recorded,
    /// The claim already holds this model; nothing was written.
    Replayed,
    /// The claim already holds a different model, which stands. `held` is
    /// that model.
    Conflict { held: String },
}

/// Attribution fields a follower sends in a late report for a settled claim.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LateLeafReport {
    /// Reasoning effort wire name, or `None` for the provider default.
    pub effort: Option<String>,
    /// Crew the leaf run used, when known.
    pub crew: Option<String>,
    /// Implementing model the leaf run used, when known.
    pub model: Option<String>,
    /// Completed invocations of the leaf run, when reported.
    pub invocations: Vec<LeafInvocationReport>,
}

/// What recording late invocation telemetry for a settled claim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LateLeafInvocationsWrite {
    /// The invocations were recorded.
    Recorded,
    /// The claim already holds identical invocations; nothing was written.
    Replayed,
    /// The claim already holds different invocations, which stand.
    Conflict,
}

/// What a late report for a settled claim did: its effort and, when it
/// carried them, its model and invocations. A conflict on any writes none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LateLeafReportWrite {
    pub effort: LateLeafEffortWrite,
    pub model: Option<LateLeafModelWrite>,
    pub invocations: Option<LateLeafInvocationsWrite>,
}

/// What recording a late effort report for a settled claim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LateLeafEffortWrite {
    /// The report was recorded.
    Recorded,
    /// The claim already holds this effort, on its settlement or from an
    /// earlier report; nothing was written.
    Replayed,
    /// The claim already holds a different effort, which stands; nothing was
    /// written. `held` is that effort (`None` for the provider default).
    Conflict { held: Option<String> },
}
