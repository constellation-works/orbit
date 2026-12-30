use serde::{Deserialize, Serialize};

use crate::contract::{ClaimAttribution, ClaimEvidence, ClaimRun};

/// Largest reason a [`ClaimSettlementRecord`] keeps.
const MAX_SETTLEMENT_REASON_BYTES: usize = 1024;

const CLAIM_FAILED_NOTE_PREFIX: &str = "claimed leaf failed: ";

/// A typed release the owner applied, kept on the claim's lifecycle state so
/// the task's release budget can count it [ORB-14257].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimReleaseRecord {
    pub class: orbit_types::workflow::ClaimFailureClass,
    pub reason: String,
    pub released_at: String,
    /// Set on the settlement that exhausted the budget and blocked the task;
    /// releases before it no longer count.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budget_exhausted: bool,
    /// [ORB-14634] The release was for a forge outage
    /// ([`ClaimEvidence::forge_hold`]), which blames neither the drain's host
    /// nor its crew: admission does not keep the task from that drain.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forge_unavailable: bool,
    /// [ORB-14695] The release was for a provider usage limit
    /// (`ClaimFailure::provider_limit`), which does not count against the
    /// task's release budget.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provider_limit: bool,
    /// The release was for the owner's own busy store
    /// (`ClaimFailure::owner_busy`), which blames neither the drain's host
    /// nor its crew nor the task: admission does not keep the task or the
    /// host from that drain, and the release does not count against the
    /// task's release budget.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_busy: bool,
    /// The release was a task-scoped delivery hold (such as a retained
    /// stale-branch setup refusal), which holds only that task for operator
    /// inspection and blames neither the drain's host nor its crew.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delivery_hold: bool,
    /// The release limited the task to this OS
    /// (`ClaimFailure::os_requirement`): the drain's host could not run a
    /// required check, which suppresses that task, not the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_os: Option<orbit_types::task::HostOs>,
}

impl ClaimReleaseRecord {
    /// Whether this release counts against the task's release budget.
    #[must_use]
    pub fn budgeted(&self) -> bool {
        self.class.budgeted() && !self.provider_limit && !self.owner_busy
    }
}

/// What a claimed leaf's settlement told the owner, kept on the claim's
/// lifecycle state [ORB-14439]. The leaf ran on another host, so the owner's
/// run history never records it; this is the owner's only durable account of
/// why it ended and of the crew and model it ran as. Claims settled before
/// the record existed carry none, and a typed handoff records one only since
/// the record kept the leaf's crew and model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimSettlementRecord {
    /// The settlement the leaf sent. A release the owner turned into a
    /// failure still reads `release`; the claim's phase says what applied.
    pub kind: ClaimSettlementKind,
    /// The most specific evidence the settlement carried.
    pub evidence: ClaimSettlementEvidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_class: Option<orbit_types::workflow::ClaimFailureClass>,
    /// A review refusal awaiting a recorded decision, rather than an
    /// implementation failure. The claim's blocking outcome is unchanged.
    /// Missing on settlements from older builds; those default to false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_decision_pending: bool,
    /// The typed failure's reason, else the settlement summary; bounded.
    pub reason: String,
    /// The crew the leaf ran as: the settlement's own report, else the crew
    /// its typed failure or unusable provider named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<String>,
    /// The model the leaf's crew resolved to, when its follower reported it.
    /// Absent for a follower that predates the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew_model: Option<String>,
    /// The leaf's worktree branch, when its follower reported it. Absent for
    /// a follower that predates the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The leaf's absolute worktree path on its executing machine, when its
    /// follower reported it. Absent for a follower that predates the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// The leaf's effective reasoning effort, when its follower reported it,
    /// in the agent scorecards' encoding: the effort's wire name, `null` for
    /// the provider default, and absent when the follower did not know it or
    /// predates the report. Attribution only, like `crew_model`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::contract::reported_effort"
    )]
    pub reasoning_effort: Option<Option<String>>,
    /// The first leaf step that did not complete, when the leaf kept a
    /// candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_id: Option<String>,
    pub settled_at: String,
}

impl ClaimSettlementRecord {
    /// The record of `evidence`. Crew and model come from the evidence's own
    /// report first, then from what the follower `reported` beside it, and
    /// the crew last from the typed failure or unusable provider.
    #[must_use]
    pub fn of(
        kind: ClaimSettlementKind,
        evidence: &ClaimEvidence,
        reported: &ClaimAttribution,
        settled_at: String,
    ) -> Self {
        let named = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
        let failure = evidence.failure.as_ref();
        let reason = failure
            .map(|failure| failure.reason.as_str())
            .or(evidence.summary.as_deref())
            .unwrap_or_default()
            .trim();
        let cut = orbit_common::text::floor_char_boundary(reason, MAX_SETTLEMENT_REASON_BYTES);
        Self {
            kind,
            evidence: ClaimSettlementEvidence::of(evidence),
            failure_class: failure.map(|failure| failure.class),
            review_decision_pending: failure.is_some_and(|failure| failure.review_decision_pending),
            reason: reason[..cut].to_string(),
            crew: named(&evidence.crew)
                .or_else(|| named(&reported.crew))
                .or_else(|| failure.and_then(|failure| failure.crew.clone()))
                .or_else(|| {
                    evidence
                        .provider_unavailable
                        .as_ref()
                        .and_then(|provider| provider.crew.clone())
                }),
            crew_model: named(&evidence.crew_model).or_else(|| named(&reported.crew_model)),
            branch: named(&reported.branch),
            worktree_path: named(&reported.worktree_path),
            reasoning_effort: reported.reasoning_effort.as_ref().and_then(|effort| {
                match effort.as_deref().map(str::trim) {
                    None => Some(None),
                    Some("") => None,
                    Some(name) => Some(Some(name.to_string())),
                }
            }),
            failed_step_id: failure
                .and_then(|failure| failure.candidate.as_ref())
                .and_then(|candidate| candidate.failed_step_id.clone()),
            settled_at,
        }
    }
}

/// The status note of the owner's `claim_failed` history entry: what the
/// leaf's settlement told the owner, in the `key=value` shape of a run
/// failure's note (`workflow run failed: job=…, run_id=…, error=…`), so task
/// history and every reader of it see the cause. The settlement record stays
/// the typed source; claims failed before the note existed record none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimFailedNote {
    /// The machine the leaf ran on, by name when the claim recorded one.
    pub host: String,
    /// The leaf run, on the executing host's store; `None` when the claim
    /// failed before a leaf was bound.
    pub run_id: Option<String>,
    pub evidence: ClaimSettlementEvidence,
    pub failure_class: Option<orbit_types::workflow::ClaimFailureClass>,
    pub failed_step_id: Option<String>,
    /// The settlement's bounded reason, redacted when rendered.
    pub reason: String,
}

impl ClaimFailedNote {
    #[must_use]
    pub fn of(
        record: &ClaimSettlementRecord,
        executed_on: &orbit_types::task::ExecutionLocation,
        run: Option<&ClaimRun>,
    ) -> Self {
        Self {
            host: executed_on
                .machine_name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| executed_on.machine_id.clone()),
            run_id: run.map(|run| run.run_id.clone()),
            evidence: record.evidence,
            failure_class: record.failure_class,
            failed_step_id: record.failed_step_id.clone(),
            reason: record.reason.clone(),
        }
    }

    /// Read a note [`Self::text`] wrote; `None` for any other note.
    #[must_use]
    pub fn parse(note: &str) -> Option<Self> {
        let rest = note.strip_prefix(CLAIM_FAILED_NOTE_PREFIX)?;
        let (header, reason) = rest.split_once(", error=")?;
        let mut fields = std::collections::BTreeMap::new();
        for field in header.split(", ") {
            let (key, value) = field.split_once('=')?;
            fields.insert(key, Some(value).filter(|value| *value != "-"));
        }
        let field = |key: &str| fields.get(key).copied().flatten().map(str::to_string);
        Some(Self {
            host: field("host").unwrap_or_default(),
            run_id: field("run_id"),
            evidence: ClaimSettlementEvidence::parse(fields.get("evidence").copied().flatten()?)?,
            failure_class: match field("failure_class") {
                Some(class) => Some(serde_json::from_value(serde_json::Value::String(class)).ok()?),
                None => None,
            },
            failed_step_id: field("failed_step"),
            reason: if reason == "-" {
                String::new()
            } else {
                reason.to_string()
            },
        })
    }

    /// The note text. Field values never contain the `, ` separator, and the
    /// reason, last, is redacted.
    #[must_use]
    pub fn text(&self) -> String {
        let value = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map_or_else(|| "-".to_string(), |value| value.replace([',', ' '], "_"))
        };
        let reason = orbit_common::security::redaction::redact_all(self.reason.trim());
        format!(
            "{CLAIM_FAILED_NOTE_PREFIX}host={}, run_id={}, evidence={}, failure_class={}, \
             failed_step={}, error={}",
            value(Some(&self.host)),
            value(self.run_id.as_deref()),
            self.evidence.as_str(),
            value(self.failure_class.map(|class| class.as_str())),
            value(self.failed_step_id.as_deref()),
            if reason.is_empty() { "-" } else { &reason },
        )
    }
}

/// Which settlement a claimed leaf sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimSettlementKind {
    /// The leaf failed its claim; the owner blocks the task.
    Fail,
    /// The leaf gave its claim back unfinished.
    Release,
    /// The leaf handed off its typed candidate; the record keeps its crew and
    /// model, and its execution summary as the reason.
    Handoff,
}

/// The evidence class of a claimed leaf's settlement, most specific first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimSettlementEvidence {
    /// [`ClaimEvidence::provider_unavailable`].
    ProviderUnavailable,
    /// [`ClaimEvidence::baseline_red`].
    BaselineRed,
    /// [`ClaimEvidence::forge_hold`].
    ForgeUnavailable,
    /// [`ClaimEvidence::evidence_hold`].
    EvidenceHold,
    /// [`ClaimEvidence::final_recovery`].
    FinalRecovery,
    /// Only a typed [`ClaimEvidence::failure`].
    Failure,
    /// Only a summary: an untyped settlement, such as a leaf that never
    /// launched because the owner refused its bind, or a typed handoff.
    Summary,
}

impl ClaimSettlementEvidence {
    #[must_use]
    pub fn of(evidence: &ClaimEvidence) -> Self {
        if evidence.provider_unavailable.is_some() {
            Self::ProviderUnavailable
        } else if evidence.baseline_red.is_some() {
            Self::BaselineRed
        } else if evidence.forge_hold.is_some() {
            Self::ForgeUnavailable
        } else if evidence.evidence_hold.is_some() {
            Self::EvidenceHold
        } else if evidence.final_recovery.is_some() {
            Self::FinalRecovery
        } else if evidence.failure.is_some() {
            Self::Failure
        } else {
            Self::Summary
        }
    }

    /// The class a wire name names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::ProviderUnavailable,
            Self::BaselineRed,
            Self::ForgeUnavailable,
            Self::EvidenceHold,
            Self::FinalRecovery,
            Self::Failure,
            Self::Summary,
        ]
        .into_iter()
        .find(|class| class.as_str() == name)
    }

    /// The class's wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProviderUnavailable => "provider_unavailable",
            Self::BaselineRed => "baseline_red",
            Self::ForgeUnavailable => "forge_unavailable",
            Self::EvidenceHold => "evidence_hold",
            Self::FinalRecovery => "final_recovery",
            Self::Failure => "failure",
            Self::Summary => "summary",
        }
    }
}
