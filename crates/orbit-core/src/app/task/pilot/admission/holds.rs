//! Typed pilot admission holds and their persisted finding identities.

use orbit_types::task::{
    DecisionAnswer, HostOs, PilotAdmissionVerdict, Task, TaskDecision, TaskHistoryEntry,
    TaskOsRequirement,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::backlog::{criteria_digest, host_operational_material, validation_material};

/// History events an operator handoff of a typed hold is recorded on, each
/// carrying [`TaskDecision::PilotOperatorHandoff`].
pub(super) const HOST_OPERATIONAL_HELD: &str = "host_operational_held";

pub(super) const OPERATOR_VALIDATION_HELD: &str = "operator_validation_held";

/// Task tag declaring a breaking change to a stable-tier crate.
pub(crate) const STABLE_TIER_BREAKING_TAG: &str = "stable-tier-breaking";

/// Hold classification and exclusion reason for an unsigned
/// `stable-tier-breaking` proposal.
pub(crate) const STABLE_TIER_BREAKING_HOLD: &str = "stable_tier_breaking";

/// A finding in the latest applied assessment (or a deterministic admission
/// policy on the task) that requires an operator decision.
pub(crate) enum PilotAdmissionHold {
    /// Deterministic hold on a `proposed` task tagged `stable-tier-breaking`
    /// in a workspace whose guide defines a stable-tier sign-off rule, until
    /// an operator signs off or removes the tag.
    StableTierBreaking(StableTierBreakingHold),
    /// Changed task requirements or pilot rules require a new assessment.
    StaleAssessment(String),
    Duplicate,
    AlreadyLanded,
    OperatorValidation(OperatorValidationHold),
    HostOperational(HostOperationalHold),
    /// The latest assessment carries the host's `footprint_unresolved`
    /// marker: the pilot could not establish the task's lock footprint, so
    /// whatever selectors it holds are not verified. Holds like a duplicate
    /// finding; the text names the unread evidence.
    FootprintUnresolved(String),
    /// Reported only while the task's `os:` tags miss a required OS or the
    /// pilot required this owner's machine. It holds a host by
    /// [`NativeOsHold::wait_on`], so a capable host may still start the task.
    NativeOs(NativeOsHold),
}

impl PilotAdmissionHold {
    /// Backlog hold detail for an unoverridden `duplicate_of` finding.
    pub(crate) fn duplicate_detail() -> String {
        Self::decision_detail("duplicate_of")
    }

    /// Backlog hold detail for an unoverridden `already_landed` finding.
    pub(crate) fn already_landed_detail() -> String {
        Self::decision_detail("already_landed")
    }

    fn decision_detail(field: &str) -> String {
        format!(
            "The latest task-pilot assessment records {field}. Run task-pilot again \
             to clear the finding, or append a human comment whose first line is \
             `task-pilot-admission: approve-anyway` or `task-pilot-admission: clear`. \
             A later pilot assessment supersedes that decision."
        )
    }

    /// Whether evidenced operator clear/override actions can resolve this hold.
    pub(crate) fn is_resolvable(&self) -> bool {
        matches!(
            self,
            Self::StableTierBreaking(_)
                | Self::OperatorValidation(_)
                | Self::NativeOs(_)
                | Self::HostOperational(_)
                | Self::FootprintUnresolved(_)
                | Self::Duplicate
                | Self::AlreadyLanded
        )
    }

    /// Answers a decision request for this hold may offer.
    ///
    /// Duplicate, already-landed, unresolved-footprint and stable-tier-breaking
    /// holds resolve only through a verdict that overrides the finding.
    /// `evaluated` does not, so it is not offered: an operator who chose it
    /// would spend the request and leave the hold.
    pub(crate) fn decision_request_answers(&self) -> Vec<DecisionAnswer> {
        match self {
            Self::StableTierBreaking(_)
            | Self::Duplicate
            | Self::AlreadyLanded
            | Self::FootprintUnresolved(_) => {
                PilotAdmissionVerdict::finding_override_decision_answers()
            }
            _ => PilotAdmissionVerdict::decision_answers(),
        }
    }

    /// Whether `verdict` records a resolution for this hold.
    ///
    /// A duplicate, already-landed, unresolved-footprint or
    /// stable-tier-breaking hold accepts only an overriding verdict, and a
    /// stale assessment accepts none: only a new pilot resolves it. Every
    /// other hold keeps the answers it already accepted; evidence rules for
    /// `evaluated` still run when that comment is applied.
    pub(crate) fn accepts_decision_answer(&self, verdict: PilotAdmissionVerdict) -> bool {
        match self {
            Self::StaleAssessment(_) => false,
            Self::StableTierBreaking(_)
            | Self::Duplicate
            | Self::AlreadyLanded
            | Self::FootprintUnresolved(_) => verdict.overrides_findings(),
            _ => true,
        }
    }

    pub(super) fn operator_handoff(
        &self,
        operation_id: &str,
    ) -> Option<(TaskHistoryEntry, &'static str)> {
        match self {
            Self::OperatorValidation(hold) => {
                Some((hold.history(operation_id), "operator-validation-handoff"))
            }
            Self::HostOperational(hold) => {
                Some((hold.history(operation_id), "host-operational-handoff"))
            }
            _ => None,
        }
    }
}

/// Deterministic admission hold for a `proposed` task tagged
/// `stable-tier-breaking` in a workspace whose guide requires owner sign-off
/// for breaking changes to stable-tier crates.
///
/// The pilot's assessment can neither add nor remove this hold. Only an
/// operator-attributed typed sign-off or removing the `stable-tier-breaking`
/// tag releases it; editing the task text does not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StableTierBreakingHold {
    /// Workspace guide file declaring the stable-tier sign-off rule (for
    /// example `ARCHITECTURE.md`).
    pub(crate) guide_file: String,
}

impl StableTierBreakingHold {
    pub(crate) fn new(guide_file: impl Into<String>) -> Self {
        Self {
            guide_file: guide_file.into(),
        }
    }

    pub(crate) fn detail(&self) -> String {
        let rule = if self.guide_file == "ARCHITECTURE.md" {
            "ARCHITECTURE.md (\"Stability tiers\")".to_string()
        } else {
            format!("{} (stable-tier sign-off rule)", self.guide_file)
        };
        format!(
            "Stable-tier breaking change sign-off required: this task is tagged `{STABLE_TIER_BREAKING_TAG}`, and {rule} requires owner sign-off for breaking changes to stable-tier crates. Remove the `{STABLE_TIER_BREAKING_TAG}` tag if not applicable, or record an operator sign-off with evidence using `task-pilot-admission: clear` or `task-pilot-admission: approve-anyway` as the comment's first line (or via the operator pilot-admission decision path)."
        )
    }
}

/// Operator-side work that no managed lane can perform, scoped to the material
/// the pilot assessed. Lifecycle approval does not satisfy this finding.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostOperationalHold {
    pub(super) material: String,
    evidence: String,
}

impl HostOperationalHold {
    pub(crate) fn new(task: &Task, evidence: String) -> Self {
        Self {
            material: host_operational_material(task),
            evidence,
        }
    }

    pub(crate) fn detail(&self) -> String {
        format!(
            "Operator handoff: the latest task pilot recorded a `host_operational` hold. Pilot evidence: {}. Re-scope the work, or record an operator decision with evidence using `task-pilot-admission: evaluated`, `clear`, or `approve-anyway` as the comment's first line. A newer assessment supersedes the decision. This decision does not grant tools.",
            self.evidence
        )
    }

    pub(crate) fn history(&self, operation_id: &str) -> TaskHistoryEntry {
        TaskHistoryEntry::new(chrono::Utc::now(), "task-pilot", HOST_OPERATIONAL_HELD)
            .with_note(Some(
                json!({
                    "operation_id": operation_id, "disposition": "host_operational", "hold": self,
                })
                .to_string(),
            ))
            .with_decision(Some(TaskDecision::PilotOperatorHandoff {
                operation_id: operation_id.into(),
                hold: json!(self),
            }))
    }
}

/// A typed requirement that the implementing Agent capability cannot satisfy.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperatorValidationRequirement {
    pub(crate) criterion: usize,
    pub(crate) tool: String,
}

/// An assessment-scoped hold, persisted with the pilot's atomic audit.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperatorValidationHold {
    pub(super) material: String,
    pub(crate) requirements: Vec<OperatorValidationRequirement>,
}

impl OperatorValidationHold {
    pub(crate) fn new(task: &Task, requirements: Vec<OperatorValidationRequirement>) -> Self {
        Self {
            material: validation_material(task),
            requirements,
        }
    }

    pub(crate) fn detail(&self) -> String {
        let requirements = self
            .requirements
            .iter()
            .map(|requirement| {
                format!(
                    "criterion {} requires `{}`",
                    requirement.criterion, requirement.tool
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "Operator validation handoff: {requirements}. Re-scope the criterion, or record an operator evaluation or override with evidence using `task-pilot-admission: evaluated`, `clear`, or `approve-anyway` as the comment's first line. A newer assessment supersedes the decision."
        )
    }

    pub(crate) fn history(&self, operation_id: &str) -> TaskHistoryEntry {
        TaskHistoryEntry::new(chrono::Utc::now(), "task-pilot", OPERATOR_VALIDATION_HELD)
            .with_note(Some(
                json!({"operation_id": operation_id, "hold": self}).to_string(),
            ))
            .with_decision(Some(TaskDecision::PilotOperatorHandoff {
                operation_id: operation_id.into(),
                hold: json!(self),
            }))
    }
}

/// A criterion whose evidence only a host of one native OS can produce.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeOsRequirement {
    /// 1-based, like an [`OperatorValidationRequirement`].
    pub(crate) criterion: usize,
    pub(crate) os: HostOs,
}

/// Criteria whose evidence only the machine that owns the task store can
/// produce: its live store, services or data [ORB-15278].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MachineRequirement {
    /// 1-based, like a [`NativeOsRequirement`].
    pub(crate) criteria: Vec<usize>,
    pub(crate) machine_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) machine_name: Option<String>,
}

/// The pilot's typed native-host finding, persisted with its atomic audit.
/// It stays current while the acceptance criteria it assessed are unchanged,
/// so re-scoping a criterion releases it; adding the matching `os:` tag
/// satisfies an OS requirement without a decision. A machine requirement
/// has no tag: only that machine, a re-scope or a decision satisfies it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeOsHold {
    pub(super) criteria: String,
    pub(crate) requirements: Vec<NativeOsRequirement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) machine: Option<MachineRequirement>,
}

impl NativeOsHold {
    pub(crate) fn new(
        task: &Task,
        requirements: Vec<NativeOsRequirement>,
        machine: Option<MachineRequirement>,
    ) -> Self {
        Self {
            criteria: criteria_digest(task),
            requirements,
            machine,
        }
    }

    /// Requirement order and repetitions do not change the assessed finding.
    pub(super) fn same_finding(&self, other: &Self) -> bool {
        let requirements = |hold: &Self| {
            let mut requirements = hold
                .requirements
                .iter()
                .map(|requirement| (requirement.criterion, requirement.os))
                .collect::<Vec<_>>();
            requirements.sort_unstable();
            requirements.dedup();
            requirements
        };
        self.criteria == other.criteria
            && self.machine == other.machine
            && requirements(self) == requirements(other)
    }

    /// Whether anything is left for admission to judge under `tags`.
    pub(super) fn outstanding(&self, tags: &TaskOsRequirement) -> bool {
        self.machine.is_some() || self.untagged(tags).next().is_some()
    }

    /// Requirements whose OS the task's `os:` tags do not name.
    fn untagged<'a>(
        &'a self,
        tags: &'a TaskOsRequirement,
    ) -> impl Iterator<Item = &'a NativeOsRequirement> {
        self.requirements
            .iter()
            .filter(|requirement| !tags.any_of.contains(&requirement.os))
    }

    /// Why a host running `host` as machine `machine_id` may not start
    /// `task`, or `None` when it may. A host the task's own `os:` tags
    /// exclude is left to that routing, which names its own wait
    /// (`host_os_mismatch`).
    pub(crate) fn wait_on(
        &self,
        task: &Task,
        host: Option<HostOs>,
        machine_id: Option<&str>,
    ) -> Option<String> {
        let tags = TaskOsRequirement::from_tags(&task.tags);
        if !tags.satisfied_by(host) {
            return None;
        }
        if let Some(machine) = &self.machine
            && machine_id != Some(machine.machine_id.as_str())
        {
            let criteria = machine
                .criteria
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let name = machine
                .machine_name
                .as_deref()
                .unwrap_or(&machine.machine_id);
            let caller = machine_id.map_or_else(
                || "a host with no machine identity".to_string(),
                |id| format!("machine {id}"),
            );
            return Some(format!(
                "Machine requirement: criterion {criteria} needs evidence only machine {name} can produce, so {caller} cannot satisfy it. Run it on {name}, re-scope the criterion, or record an operator decision with evidence using `task-pilot-admission: clear` or `approve-anyway` as the comment's first line. The decision remains valid across newer assessments with the same criteria digest and native-host requirements; changed criteria or requirements supersede it."
            ));
        }
        let unmet = self
            .untagged(&tags)
            .filter(|requirement| host != Some(requirement.os))
            .collect::<Vec<_>>();
        if unmet.is_empty() {
            return None;
        }
        let needs = unmet
            .iter()
            .map(|requirement| {
                format!(
                    "criterion {} needs native {} evidence",
                    requirement.criterion, requirement.os
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let mut add = unmet
            .iter()
            .map(|requirement| format!("`{}`", requirement.os.tag()))
            .collect::<Vec<_>>();
        add.sort();
        add.dedup();
        let add = add.join(" or ");
        let host = host.map_or("an undeclared OS", HostOs::as_str);
        Some(format!(
            "Native OS requirement: {needs}, and the task's tags lack {add}, so a host running {host} cannot satisfy it. Add {add} with `orbit.task.update` so admission routes it to a capable host, re-scope the criterion, or record an operator decision with evidence using `task-pilot-admission: clear` or `approve-anyway` as the comment's first line. The decision remains valid across newer assessments with the same criteria digest and native-host requirements; changed criteria or requirements supersede it."
        ))
    }
}
