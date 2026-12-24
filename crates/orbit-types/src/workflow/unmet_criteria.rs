//! Acceptance criteria an implementer hands off unmet or only partly met.
//!
//! An implementer that delivers without meeting every criterion names each
//! shortfall in its `unmet_criteria` output. The implement step records the
//! list as the task's current report, and a completion-authorized run then
//! leaves the task in `review` for a person to decide instead of moving it to
//! `done`. A later handoff that reports every criterion met clears the
//! report.
//!
//! A `partial` criterion may name the post-handoff evidence it is owed to
//! ([`PostHandoffEvidence`]): evidence only the pipeline can observe after the
//! handoff, such as the pull request's required checks. A completion or
//! landing step that observed that evidence on the head it landed records the
//! criterion met by the pipeline ([`UNMET_CRITERIA_MET_BY_PIPELINE_EVENT`])
//! instead of holding the task. Any other shortfall still holds.
//!
//! A new handoff that owes `base_ci` also states which proof it owes
//! ([`BaseCiProof`]). Nothing observes base CI yet, so such a criterion always
//! holds. A report stored before the proof was required stays readable
//! ([`UnmetCriterion::lacks_base_ci_proof`]).
//!
//! A resident holding the `accept_shortfall` right may complete a landed
//! task held this way when every held criterion is only partly met: it
//! names, per held criterion, why it accepts the shortfall and the follow-up
//! task or `none` with a reason ([`ShortfallAcceptance`]), and the
//! completion records them as a [`SHORTFALL_ACCEPTED_EVENT`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::identity::is_automation_actor;
use crate::task::TaskHistoryEntry;

/// The implementer output field that carries the unmet criteria.
pub const UNMET_CRITERIA_FIELD: &str = "unmet_criteria";

/// Task history event recording an implementer's current unmet-criteria
/// report. Its note is an [`UnmetCriteriaReport`]; an empty list clears an
/// earlier report.
pub const UNMET_CRITERIA_REPORTED_EVENT: &str = "unmet_criteria_reported";

/// Task history event recording that a completion-authorized run left the
/// task in `review` because its current report names an unmet criterion.
pub const UNMET_CRITERIA_HELD_EVENT: &str = "unmet_criteria_held";

/// Task history event recording that a completion or landing step observed
/// the post-handoff evidence a `partial` criterion was owed to, so it did not
/// hold the task for it. Its note is a [`MetByPipelineRecord`].
pub const UNMET_CRITERIA_MET_BY_PIPELINE_EVENT: &str = "unmet_criteria_met_by_pipeline";

/// The field of an owner landing's completion evidence that carries the
/// [`ObservedEvidence`] list the landing step observed on the merged head.
pub const POST_HANDOFF_EVIDENCE_FIELD: &str = "post_handoff_evidence";

/// Task history event recording a resident's acceptance of the partly met
/// criteria that held a landed task in review, written with the move to
/// `done`. Its note is a [`ShortfallAcceptedNote`].
pub const SHORTFALL_ACCEPTED_EVENT: &str = "shortfall_accepted";

/// The `follow_up` value of a [`ShortfallAcceptance`] that files no
/// follow-up task.
pub const NO_FOLLOW_UP: &str = "none";

/// The two [`BaseCiProof`] shapes, as refusals show them.
const BASE_CI_PROOF_SHAPE: &str = "{\"scope\": \"all\"} or {\"scope\": \"tests\", \
     \"platform\": \"linux\", \"tests\": [\"binary-id test\"]}";

/// Longest acceptance or no-follow-up reason, in characters.
const MAX_ACCEPTANCE_REASON_CHARS: usize = 1000;

/// The post-handoff evidence a `partial` criterion is owed to: something only
/// the pipeline can observe after the implementer hands off.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PostHandoffEvidence {
    /// Every check branch protection requires passed on the pull request head
    /// that landed.
    RequiredChecks,
    /// Hosted Linux CI actually ran the named Bubblewrap tests on the PR head.
    BubblewrapTests,
    /// The delivery merged into its target branch at the handed-off head.
    Merged,
    /// The base branch's CI passed on the commit the delivery landed as.
    /// Which part of it is the criterion's [`BaseCiProof`].
    BaseCi,
}

impl PostHandoffEvidence {
    /// Every kind, in a fixed order.
    pub const ALL: [Self; 4] = [
        Self::RequiredChecks,
        Self::BubblewrapTests,
        Self::Merged,
        Self::BaseCi,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RequiredChecks => "required_checks",
            Self::BubblewrapTests => "bubblewrap_tests",
            Self::Merged => "merged",
            Self::BaseCi => "base_ci",
        }
    }
}

/// Post-handoff evidence a completion or landing step observed on the head it
/// landed, with what it saw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedEvidence {
    pub kind: PostHandoffEvidence,
    /// What was observed, such as `pull request #42 merged as <sha>`.
    pub detail: String,
    /// Exact nextest test identities for a hosted Linux observation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bubblewrap_tests: Vec<String>,
}

impl ObservedEvidence {
    /// The list under [`POST_HANDOFF_EVIDENCE_FIELD`] of a JSON completion
    /// evidence string. Absent, unparseable or malformed evidence observes
    /// nothing, so every owed criterion keeps holding.
    pub fn from_completion_evidence(evidence: &str) -> Vec<Self> {
        serde_json::from_str::<serde_json::Value>(evidence)
            .ok()
            .and_then(|value| value.get(POST_HANDOFF_EVIDENCE_FIELD).cloned())
            .and_then(|list| serde_json::from_value(list).ok())
            .unwrap_or_default()
    }

    pub fn new(kind: PostHandoffEvidence, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
            bubblewrap_tests: Vec::new(),
        }
    }
}

/// How far short of an acceptance criterion a handoff falls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CriterionShortfall {
    /// Nothing the criterion asks for is delivered.
    Unmet,
    /// Some of it is delivered, not all.
    Partial,
}

impl CriterionShortfall {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unmet => "unmet",
            Self::Partial => "partial",
        }
    }
}

/// The base CI proof a `partial` criterion owed to
/// [`PostHandoffEvidence::BaseCi`] names, read on the commit the delivery
/// merges as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub enum BaseCiProof {
    // A struct variant, so `deny_unknown_fields` refuses a `tests` list here.
    /// All of base CI.
    All {},
    /// Named tests.
    Tests {
        /// Where the tests run.
        platform: BaseCiPlatform,
        /// Exact nextest identities, each `binary-id test`.
        tests: Vec<String>,
    },
}

/// A platform whose base CI publishes per-test results. No macOS workflow
/// does, so Linux is the only one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BaseCiPlatform {
    Linux,
}

/// One acceptance criterion a handoff does not fully meet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnmetCriterion {
    /// 1-based index of the task's acceptance criteria.
    pub criterion: usize,
    /// Whether the criterion is unmet or partly met.
    pub status: CriterionShortfall,
    /// What is missing and why.
    pub reason: String,
    /// The post-handoff evidence a `partial` criterion is owed to. A step
    /// that observes it on the landed head records the criterion met instead
    /// of holding the task. Never set on an `unmet` criterion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owed_to: Option<PostHandoffEvidence>,
    /// The deferred tests that must all pass for this criterion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bubblewrap_tests: Vec<String>,
    /// Which base CI proof a criterion owed to `base_ci` waits for. A new
    /// handoff must name it; an older stored report may lack it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ci: Option<BaseCiProof>,
}

impl UnmetCriterion {
    /// The unmet criteria in an implementer's `output`: empty when it names
    /// none, refused when the field is malformed, names a criterion twice or
    /// owes `base_ci` without saying which proof. [`Self::check_named_tests`]
    /// needs the task, so the caller runs it.
    pub fn from_output(output: &Value) -> Result<Vec<Self>, String> {
        let value = match output.get(UNMET_CRITERIA_FIELD) {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(value) => value,
        };
        let unmet: Vec<Self> = serde_json::from_value(value.clone()).map_err(|error| {
            format!(
                "`{UNMET_CRITERIA_FIELD}` must be `[{{\"criterion\": N, \"status\": \
                 \"unmet\"|\"partial\", \"reason\": ..., \"owed_to\": \
                 \"required_checks\"|\"bubblewrap_tests\"|\"merged\"|\"base_ci\" (optional, partial only), \
                 \"base_ci\": {BASE_CI_PROOF_SHAPE} (only when owed to `base_ci`)}}]`: {error}"
            )
        })?;
        Self::check_all(&unmet)?;
        Self::check_base_ci_stated(&unmet)?;
        Ok(unmet)
    }

    /// The rules a new handoff's list meets, checked against the task's
    /// `acceptance_criteria`: [`Self::check_all`], a stated proof for every
    /// criterion owed to `base_ci`, and [`Self::check_named_tests`].
    pub fn check_handoff(unmet: &[Self], acceptance_criteria: &[String]) -> Result<(), String> {
        Self::check_all(unmet)?;
        Self::check_base_ci_stated(unmet)?;
        Self::check_named_tests(unmet, acceptance_criteria)
    }

    /// Refuse a base CI test whose path the task's `acceptance_criteria` do
    /// not name, so an implementer cannot choose a proof narrower than the
    /// criterion asks for.
    pub fn check_named_tests(unmet: &[Self], acceptance_criteria: &[String]) -> Result<(), String> {
        for entry in unmet {
            let unnamed = entry.base_ci_tests().iter().find(|test| {
                !acceptance_criteria
                    .iter()
                    .any(|criterion| names_test(criterion, test))
            });
            if let Some(test) = unnamed {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion {} owes base CI test `{test}`, but no \
                     acceptance criterion names that test's path; name a test the acceptance \
                     criteria name, or use `{{\"scope\": \"all\"}}`",
                    entry.criterion
                ));
            }
        }
        Ok(())
    }

    /// Refuse a list that names a criterion twice, names criterion 0, leaves
    /// a reason empty, owes an `unmet` criterion to post-handoff evidence or
    /// gives a proof its evidence kind does not take. A stored report meets
    /// these; a new handoff meets [`Self::check_handoff`].
    pub fn check_all(unmet: &[Self]) -> Result<(), String> {
        let mut seen = Vec::new();
        for entry in unmet {
            if entry.criterion == 0 {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion must be a 1-based acceptance criterion index"
                ));
            }
            if entry.reason.trim().is_empty() {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion {} needs a non-empty reason",
                    entry.criterion
                ));
            }
            if entry.owed_to.is_some() && entry.status != CriterionShortfall::Partial {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion {} is unmet; only a partial criterion \
                     may be owed to post-handoff evidence",
                    entry.criterion
                ));
            }
            if seen.contains(&entry.criterion) {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` names criterion {} twice",
                    entry.criterion
                ));
            }
            if (entry.owed_to == Some(PostHandoffEvidence::BubblewrapTests))
                == entry.bubblewrap_tests.is_empty()
                || entry
                    .bubblewrap_tests
                    .iter()
                    .any(|test| !is_nextest_identity(test))
            {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion {} must name exact `binary-id test` \
                     identities in `bubblewrap_tests` only when owed to `bubblewrap_tests`",
                    entry.criterion,
                ));
            }
            if entry.base_ci.is_some() && entry.owed_to != Some(PostHandoffEvidence::BaseCi) {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion {} gives `base_ci` but is not owed to it; \
                     remove `base_ci` or set `owed_to` to `base_ci`",
                    entry.criterion
                ));
            }
            if matches!(&entry.base_ci, Some(BaseCiProof::Tests { tests, .. })
                if tests.is_empty() || tests.iter().any(|test| !is_nextest_identity(test)))
            {
                return Err(format!(
                    "`{UNMET_CRITERIA_FIELD}` criterion {} must name at least one exact \
                     `binary-id test` identity in `base_ci.tests`",
                    entry.criterion
                ));
            }
            seen.push(entry.criterion);
        }
        Ok(())
    }

    fn check_base_ci_stated(unmet: &[Self]) -> Result<(), String> {
        match unmet.iter().find(|entry| entry.lacks_base_ci_proof()) {
            Some(entry) => Err(format!(
                "`{UNMET_CRITERIA_FIELD}` criterion {} is owed to `base_ci` without saying which \
                 proof; add `\"base_ci\": {BASE_CI_PROOF_SHAPE}`, or owe it to `required_checks` \
                 when the pull request's CI proves it",
                entry.criterion
            )),
            None => Ok(()),
        }
    }

    /// Whether this criterion owes `base_ci` without saying which proof, as
    /// only a report stored before the proof was required does.
    pub fn lacks_base_ci_proof(&self) -> bool {
        self.owed_to == Some(PostHandoffEvidence::BaseCi) && self.base_ci.is_none()
    }

    /// The base CI tests this criterion names; empty for any other proof.
    pub fn base_ci_tests(&self) -> &[String] {
        match &self.base_ci {
            Some(BaseCiProof::Tests { tests, .. }) => tests,
            Some(BaseCiProof::All {}) | None => &[],
        }
    }

    /// The evidence kind that can discharge this criterion once a step observes
    /// it: its `owed_to`, when the criterion is `partial` and the kind is not
    /// `base_ci`, which no step reads (see [`UnmetCriteriaReport::settle_with`]).
    /// `None` when no post-handoff evidence can discharge it.
    pub fn dischargeable_by(&self) -> Option<PostHandoffEvidence> {
        self.owed_to.filter(|kind| {
            self.status == CriterionShortfall::Partial && *kind != PostHandoffEvidence::BaseCi
        })
    }
}

/// The note of an [`UNMET_CRITERIA_REPORTED_EVENT`]: the run whose
/// implementer handed off and the criteria it left unmet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnmetCriteriaReport {
    pub run_id: String,
    pub criteria: Vec<UnmetCriterion>,
}

impl UnmetCriteriaReport {
    /// The task's current report: the newest automation-written
    /// [`UNMET_CRITERIA_REPORTED_EVENT`]. `Ok(None)` when there is none or it
    /// names no criterion. An unreadable newest report is an error, so
    /// completion fails closed rather than reuse an older one. Entries from a
    /// non-automation writer are ignored: only the pipeline records a
    /// handoff's report.
    pub fn current(history: &[TaskHistoryEntry]) -> Result<Option<Self>, String> {
        let Some(entry) = history.iter().rev().find(|entry| {
            entry.event == UNMET_CRITERIA_REPORTED_EVENT && is_automation_actor(&entry.by)
        }) else {
            return Ok(None);
        };
        let unreadable = |reason: String| {
            format!(
                "unmet-criteria report at {} is unreadable: {reason}",
                entry.at
            )
        };
        let note = entry
            .note
            .as_deref()
            .ok_or_else(|| unreadable("missing note".to_string()))?;
        let report: Self =
            serde_json::from_str(note).map_err(|error| unreadable(error.to_string()))?;
        UnmetCriterion::check_all(&report.criteria).map_err(unreadable)?;
        Ok((!report.criteria.is_empty()).then_some(report))
    }

    /// The current report when a completion held the task on it: an
    /// automation-written [`UNMET_CRITERIA_HELD_EVENT`] follows the report's
    /// entry. Criteria the pipeline has since recorded met
    /// ([`UNMET_CRITERIA_MET_BY_PIPELINE_EVENT`]) no longer hold it, so they
    /// are left out. `Ok(None)` when there is no current report or nothing
    /// held the task on it; an unreadable newest report is an error, as in
    /// [`Self::current`].
    pub fn current_hold(history: &[TaskHistoryEntry]) -> Result<Option<Self>, String> {
        let report = Self::current_unmet(history)?;
        Ok(report.filter(|_| Self::has_completion_hold(history)))
    }

    /// The current report less every criterion an automation-written
    /// [`UNMET_CRITERIA_MET_BY_PIPELINE_EVENT`] recorded at or after the
    /// newest report's entry. `Ok(None)` when there is no current report or
    /// the pipeline has met every criterion; an unreadable newest report is an
    /// error, as in [`Self::current`].
    pub fn current_unmet(history: &[TaskHistoryEntry]) -> Result<Option<Self>, String> {
        let Some(mut report) = Self::current(history)? else {
            return Ok(None);
        };
        let reported = history
            .iter()
            .rposition(|entry| {
                entry.event == UNMET_CRITERIA_REPORTED_EVENT && is_automation_actor(&entry.by)
            })
            .unwrap_or_default();
        for met in history[reported..]
            .iter()
            .filter(|entry| {
                entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT
                    && is_automation_actor(&entry.by)
            })
            .filter_map(|entry| entry.note.as_deref())
            .filter_map(|note| serde_json::from_str::<MetByPipelineRecord>(note).ok())
        {
            report.criteria.retain(|held| {
                met.criteria
                    .iter()
                    .all(|met| met.criterion != held.criterion)
            });
        }
        Ok((!report.criteria.is_empty()).then_some(report))
    }

    /// Whether an automation-written [`UNMET_CRITERIA_HELD_EVENT`] follows the
    /// newest automation-written [`UNMET_CRITERIA_REPORTED_EVENT`] in `history`,
    /// including when that report is unreadable.
    pub fn has_completion_hold(history: &[TaskHistoryEntry]) -> bool {
        let Some(reported) = history.iter().rposition(|entry| {
            entry.event == UNMET_CRITERIA_REPORTED_EVENT && is_automation_actor(&entry.by)
        }) else {
            return false;
        };
        history[reported..]
            .iter()
            .any(|entry| entry.event == UNMET_CRITERIA_HELD_EVENT && is_automation_actor(&entry.by))
    }

    /// Why a completion-authorized run must keep the task in `review`, or
    /// `None` when its current report names no criterion the pipeline has not
    /// since recorded met ([`UNMET_CRITERIA_MET_BY_PIPELINE_EVENT`]). An
    /// unreadable report holds too. No post-handoff evidence is observed here;
    /// see [`Self::settle`].
    pub fn hold_reason(history: &[TaskHistoryEntry]) -> Option<String> {
        match Self::current_unmet(history) {
            Ok(None) => None,
            Ok(Some(report)) => report.settle_with(&[]).hold,
            Err(reason) => Some(format!("held for review: {reason}")),
        }
    }

    /// Weigh the task's current report against the post-handoff evidence a
    /// completion or landing step `observed` on the head it landed. A
    /// `partial` criterion owed to an observed kind is met by the pipeline;
    /// every other criterion still holds, and an unreadable report holds. A
    /// criterion owed to `base_ci` holds whatever was observed: no step reads
    /// the proof it names.
    pub fn settle(
        history: &[TaskHistoryEntry],
        observed: &[ObservedEvidence],
    ) -> CriteriaSettlement {
        match Self::current(history) {
            Ok(None) => CriteriaSettlement::default(),
            Ok(Some(report)) => report.settle_with(observed),
            Err(reason) => CriteriaSettlement {
                hold: Some(format!("held for review: {reason}")),
                met: None,
                remaining: None,
            },
        }
    }

    /// [`Self::settle`] for a settlement that may follow earlier ones: a
    /// criterion the pipeline already recorded met neither holds nor is
    /// recorded again.
    pub fn settle_unmet(
        history: &[TaskHistoryEntry],
        observed: &[ObservedEvidence],
    ) -> CriteriaSettlement {
        match Self::current_unmet(history) {
            Ok(None) => CriteriaSettlement::default(),
            Ok(Some(report)) => report.settle_with(observed),
            Err(reason) => CriteriaSettlement {
                hold: Some(format!("held for review: {reason}")),
                met: None,
                remaining: None,
            },
        }
    }

    /// [`Self::settle`] for this report.
    pub fn settle_with(&self, observed: &[ObservedEvidence]) -> CriteriaSettlement {
        let mut met = Vec::new();
        let mut remaining = Vec::new();
        for entry in &self.criteria {
            let evidence = entry.dischargeable_by().and_then(|kind| {
                observed.iter().find(|seen| {
                    seen.kind == kind
                        && (kind != PostHandoffEvidence::BubblewrapTests
                            || (!entry.bubblewrap_tests.is_empty()
                                && entry
                                    .bubblewrap_tests
                                    .iter()
                                    .all(|test| seen.bubblewrap_tests.contains(test))))
                })
            });
            match evidence {
                Some(evidence) => met.push(MetCriterion {
                    criterion: entry.criterion,
                    owed_to: evidence.kind,
                    evidence: if evidence.kind == PostHandoffEvidence::BubblewrapTests {
                        format!(
                            "{} ({})",
                            evidence.detail,
                            entry.bubblewrap_tests.join(", ")
                        )
                    } else {
                        evidence.detail.clone()
                    },
                }),
                None => remaining.push(entry.clone()),
            }
        }
        let remaining = Self {
            run_id: self.run_id.clone(),
            criteria: remaining,
        };
        CriteriaSettlement {
            hold: (!remaining.criteria.is_empty()).then(|| {
                format!(
                    "held for review: the implementer of run {} handed off {}",
                    remaining.run_id,
                    remaining.summary()
                )
            }),
            met: (!met.is_empty()).then(|| MetByPipelineRecord {
                run_id: self.run_id.clone(),
                criteria: met,
            }),
            remaining: (!remaining.criteria.is_empty()).then_some(remaining),
        }
    }

    /// The post-handoff evidence kinds this report's `partial` criteria are
    /// owed to, so a step reads only the evidence a criterion waits on.
    pub fn owed_kinds(&self) -> Vec<PostHandoffEvidence> {
        let mut kinds: Vec<_> = self
            .criteria
            .iter()
            .filter(|entry| entry.status == CriterionShortfall::Partial)
            .filter_map(|entry| entry.owed_to)
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        kinds
    }

    /// One line naming each criterion and its shortfall, such as
    /// `criterion 1 partial, criterion 4 unmet`.
    pub fn summary(&self) -> String {
        self.criteria
            .iter()
            .map(|entry| format!("criterion {} {}", entry.criterion, entry.status.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The outcome of weighing an unmet-criteria report against observed
/// post-handoff evidence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CriteriaSettlement {
    /// Why the task stays in `review`, or `None` when nothing holds it.
    pub hold: Option<String>,
    /// The criteria the observed evidence met, to record beside the
    /// transition, or `None` when it met none.
    pub met: Option<MetByPipelineRecord>,
    /// The readable report's criteria the evidence did not meet; `None` when
    /// none remain or the report is unreadable.
    pub remaining: Option<UnmetCriteriaReport>,
}

/// One `partial` criterion the pipeline met with the evidence it was owed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetCriterion {
    pub criterion: usize,
    pub owed_to: PostHandoffEvidence,
    /// What the step observed.
    pub evidence: String,
}

/// The note of an [`UNMET_CRITERIA_MET_BY_PIPELINE_EVENT`]: the run whose
/// implementer handed the criteria off, and each criterion the pipeline met
/// with its evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetByPipelineRecord {
    pub run_id: String,
    pub criteria: Vec<MetCriterion>,
}

impl MetByPipelineRecord {
    /// The history note: this record as JSON.
    pub fn note(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| self.summary())
    }

    /// One line naming each criterion and the evidence that met it.
    pub fn summary(&self) -> String {
        self.criteria
            .iter()
            .map(|entry| {
                format!(
                    "criterion {} met by {}: {}",
                    entry.criterion,
                    entry.owed_to.as_str(),
                    entry.evidence
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

/// A resident's acceptance of one partly met criterion that holds a landed
/// task in review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortfallAcceptance {
    /// 1-based index of the held acceptance criterion.
    pub criterion: usize,
    /// Why the resident accepts the shortfall.
    pub reason: String,
    /// The follow-up task's ID, or [`NO_FOLLOW_UP`].
    pub follow_up: String,
    /// Why no follow-up is needed; required when `follow_up` is
    /// [`NO_FOLLOW_UP`], refused otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_reason: Option<String>,
}

impl ShortfallAcceptance {
    /// The acceptances a call's `value` carries, refused when malformed.
    pub fn from_input(value: &Value) -> Result<Vec<Self>, String> {
        serde_json::from_value(value.clone()).map_err(|error| {
            format!(
                "`accept_shortfall` must be `[{{\"criterion\": N, \"reason\": ..., \
                 \"follow_up\": \"<task ID>\"|\"none\", \"follow_up_reason\": ...}}]`: {error}"
            )
        })
    }

    /// Why `acceptances` do not accept exactly the criteria `report` holds,
    /// or `Ok` when they do: every held criterion must be `partial` (an
    /// `unmet` one stays with the operator) and accepted once, with a reason
    /// and a follow-up task or [`NO_FOLLOW_UP`] with a reason, and no
    /// criterion the report does not hold may be accepted.
    pub fn check_against(report: &UnmetCriteriaReport, acceptances: &[Self]) -> Result<(), String> {
        if let Some(unmet) = report
            .criteria
            .iter()
            .find(|entry| entry.status != CriterionShortfall::Partial)
        {
            return Err(format!(
                "criterion {} is held {}, not partial; only the operator waives it",
                unmet.criterion,
                unmet.status.as_str()
            ));
        }
        let mut seen = Vec::new();
        for acceptance in acceptances {
            let criterion = acceptance.criterion;
            if seen.contains(&criterion) {
                return Err(format!("criterion {criterion} is accepted twice"));
            }
            seen.push(criterion);
            if !report
                .criteria
                .iter()
                .any(|held| held.criterion == criterion)
            {
                return Err(format!("criterion {criterion} is not held"));
            }
            check_reason(&acceptance.reason, criterion, "reason")?;
            match (acceptance.follow_up_task(), &acceptance.follow_up_reason) {
                (Some(""), _) => {
                    return Err(format!(
                        "criterion {criterion} needs a `follow_up` task ID or `{NO_FOLLOW_UP}`"
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(format!(
                        "criterion {criterion} names a follow-up task, so it takes no \
                         `follow_up_reason`"
                    ));
                }
                (Some(_), None) => {}
                (None, reason) => check_reason(
                    reason.as_deref().unwrap_or_default(),
                    criterion,
                    "follow_up_reason",
                )?,
            }
        }
        if let Some(missing) = report
            .criteria
            .iter()
            .find(|held| !seen.contains(&held.criterion))
        {
            return Err(format!(
                "held criterion {} has no acceptance reason",
                missing.criterion
            ));
        }
        Ok(())
    }

    /// The follow-up task's ID, or `None` for [`NO_FOLLOW_UP`].
    pub fn follow_up_task(&self) -> Option<&str> {
        let follow_up = self.follow_up.trim();
        (follow_up != NO_FOLLOW_UP).then_some(follow_up)
    }
}

/// The note of a [`SHORTFALL_ACCEPTED_EVENT`]: the resident action that
/// accepted the shortfall, the report and landed commit it judged, and each
/// acceptance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortfallAcceptedNote {
    /// The cycle's `resident:<mandate>:<cycle>:<n>` ledger key.
    pub action_key: String,
    /// The run whose implementer's report held the task.
    pub report_run_id: String,
    /// The commit the task's delivery landed as.
    pub landed_commit: String,
    /// One acceptance per held criterion.
    pub criteria: Vec<ShortfallAcceptance>,
}

impl ShortfallAcceptedNote {
    /// The task comment beside the event: one line per criterion.
    pub fn comment(&self) -> String {
        let lines = self
            .criteria
            .iter()
            .map(|acceptance| {
                let follow_up = match acceptance.follow_up_task() {
                    Some(task) => format!("follow-up {task}"),
                    None => format!(
                        "no follow-up: {}",
                        acceptance
                            .follow_up_reason
                            .as_deref()
                            .unwrap_or_default()
                            .trim()
                    ),
                };
                format!(
                    "- criterion {} (partial): {}; {follow_up}",
                    acceptance.criterion,
                    acceptance.reason.trim()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "Shortfall accepted by resident action {} on landed commit {}, completing the task \
             held on the report of run {}:\n{lines}",
            self.action_key, self.landed_commit, self.report_run_id
        )
    }
}

/// An exact nextest binary ID and Rust test path, in nextest's display format.
pub fn is_nextest_identity(identity: &str) -> bool {
    let Some((binary, test)) = identity.split_once(' ') else {
        return false;
    };
    !binary.is_empty()
        && binary.chars().all(is_binary_id_char)
        && test.split("::").all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

/// Whether `c` may appear in a nextest binary ID.
fn is_binary_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.' | '/')
}

/// Whether `text` names the test path of nextest identity `identity` as a
/// whole path: not as part of a longer one, except after its own whole binary
/// ID (`binary-id::path` or `binary-id path`).
fn names_test(text: &str, identity: &str) -> bool {
    let Some((binary, path)) = identity.split_once(' ') else {
        return false;
    };
    let in_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(path).any(|(start, _)| {
        let before = &text[..start];
        let after = &text[start + path.len()..];
        let starts = if let Some(prefix) = before.strip_suffix("::") {
            ends_with_binary_id(prefix, binary)
        } else if let Some(prefix) = before.strip_suffix(' ') {
            if is_qualified_binary_id(trailing_binary_word(prefix), binary) {
                // A qualified binary ID before the space is `binary` or another one.
                ends_with_binary_id(prefix, binary)
            } else if prefix.ends_with(binary) {
                // A longer binary ID ending in `binary` is another binary.
                ends_with_binary_word(prefix, binary)
            } else {
                true
            }
        } else {
            !before.ends_with(in_name)
        };
        let ends = !after.starts_with(in_name)
            && !after
                .strip_prefix("::")
                .is_some_and(|rest| rest.starts_with(in_name));
        starts && ends
    })
}

/// Whether `text` ends with `binary` as a whole binary ID, not as the tail of
/// a longer one such as `other-orbit-web::http_api` for `orbit-web::http_api`.
fn ends_with_binary_id(text: &str, binary: &str) -> bool {
    text.strip_suffix(binary)
        .is_some_and(|head| !head.ends_with(is_binary_id_char))
}

/// Whether the word that ends `text` is `binary`, for a path written after a
/// space. The word is the trailing run of binary-ID characters, so
/// `other-orbit-web::http_api` is a longer binary ID, not `orbit-web::http_api`.
/// A plain alphabetic prose word that only ends in the binary's letters, such as
/// `Restore` for `store`, names no other binary; any other such word does.
fn ends_with_binary_word(text: &str, binary: &str) -> bool {
    let word = trailing_binary_word(text);
    word == binary
        || (word.ends_with(binary) && word.bytes().all(|byte| byte.is_ascii_alphabetic()))
}

/// The word that ends `text`: its trailing run of binary-ID characters.
fn trailing_binary_word(text: &str) -> &str {
    &text[text.trim_end_matches(is_binary_id_char).len()..]
}

/// Whether `word`, written before a test path, is a qualified binary ID and not
/// an earlier test path or prose. It is one `package::target` pair, such as
/// `orbit-cli::cli`, that holds a `-` or `/`, which no Rust path can, or names a
/// target of `binary`'s own package.
fn is_qualified_binary_id(word: &str, binary: &str) -> bool {
    let own_package = binary
        .split_once("::")
        .map_or(binary, |(package, _)| package);
    word.split_once("::").is_some_and(|(package, target)| {
        !package.is_empty()
            && !target.is_empty()
            && !target.contains("::")
            && (word.contains(['-', '/']) || package == own_package)
    })
}

/// The note of an [`UNMET_CRITERIA_HELD_EVENT`]: the hold's `reason` and the
/// completion run it held.
pub fn unmet_criteria_hold_note(reason: &str, run_id: &str) -> String {
    format!("{reason}; completion run {run_id}")
}

/// The task comment beside an [`UNMET_CRITERIA_HELD_EVENT`].
pub fn unmet_criteria_hold_comment(reason: &str, run_id: &str) -> String {
    format!(
        "{reason}. Run {run_id} was authorized to complete this task; it stays in review for a \
         person to accept the shortfall or follow it up."
    )
}

fn check_reason(reason: &str, criterion: usize, field: &str) -> Result<(), String> {
    if reason.trim().is_empty() {
        return Err(format!("criterion {criterion} needs a non-empty `{field}`"));
    }
    if reason.chars().count() > MAX_ACCEPTANCE_REASON_CHARS {
        return Err(format!(
            "criterion {criterion} `{field}` is longer than {MAX_ACCEPTANCE_REASON_CHARS} characters"
        ));
    }
    Ok(())
}
