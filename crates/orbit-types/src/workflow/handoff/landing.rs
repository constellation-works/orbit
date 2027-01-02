//! Landing records of a handoff: attempts, stop evidence, event names and
//! operator retry requests.

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

use crate::plugin::is_sha1_commit_id;
use crate::task::{TaskDecision, TaskHistoryEntry, TaskStatus};

/// [ORB-16890] Times a task returns to the backlog because its handed-off
/// candidate fails its own required check at landing, after its one
/// automatic repair leaf, before the next such stop blocks it.
pub const LANDING_REPAIR_BUDGET: usize = 2;

/// History event of a landing stop that ended the claim and returned the
/// task to the backlog, keeping its candidate for the next run's repair.
pub const LANDING_REPAIR_REQUEUED_EVENT: &str = "landing_repair_requeued";

// Count all attempts, including explicit retries, so neither restarts nor
// alternating stop reasons replenish the automatic budget for this handoff.
const MAX_AUTOMATIC_LANDING_ATTEMPTS: u32 = 4;

/// Status event recorded when Orbit settles a task to `done` from its
/// delivery pull request merged outside Orbit. Like the delivery pipeline's
/// own completion, the settlement is not an edge of the status table: the
/// forge's merge, not a caller's claim, is its evidence. The owner's claim
/// journal records it too, when it settles a revoked handoff's claim in the
/// same commit. New events carry [`TaskDecision::ExternalMergeSettled`], read
/// through [`ExternalMergeSettlementEvidence::from_history_entry`].
pub const EXTERNAL_MERGE_SETTLED_EVENT: &str = "external_merge_settled";

/// Status event of an owner landing completion. Its note is the landing's
/// JSON evidence, read through [`LandingCompletedNote::from_history_entry`].
pub const LANDING_COMPLETED_EVENT: &str = "landing_completed";

/// History event of an owner landing that waits for its base branch to
/// recover from a failure inherited from it, before the landing deadline.
pub const LANDING_WAITING_FOR_BASE_EVENT: &str = "landing_waiting_for_base";

/// History event of the review watch that follows an owner-local delivery
/// left in review with an open pull request (a dashboard ship, `orbit run
/// ship` or a drain leaf, none of which hands off for landing). Its note is
/// the JSON outcome, a [`RecordedLandingChecksObservation`](super::RecordedLandingChecksObservation): `state`
/// (`passed`, `failed`, `conflicting`, `blocked` or `pending`), `pr_number`,
/// `head_sha`, and for `failed` the landing's `classification` of the failed
/// checks with its `detail`.
pub const LANDING_CHECKS_OBSERVED_EVENT: &str = "landing_checks_observed";

/// History event of the landing stop that found the task's landing repair
/// budget spent and blocked it. Requeues before it no longer count.
pub const LANDING_REPAIR_EXHAUSTED_EVENT: &str = "landing_repair_exhausted";

/// Exact suffix appended by historical revoked or stopped accepted-candidate
/// settlements after ` outside Orbit`.
const LEGACY_VERIFIED_HEAD_SUFFIX: &str =
    " outside Orbit; verified accepted candidate plus base merges at head ";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingStartState {
    Pending,
    Revoked,
    /// The owner consumer verified this handoff's merge evidence and completed it.
    Completed,
}

/// Durable outbox consumed by the owner landing job. A pending request survives
/// restart without a drain; only verified completion or explicit revocation
/// settles it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingStartRequest {
    pub handoff_id: String,
    pub authorization_id: String,
    pub state: LandingStartState,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingAttemptState {
    /// One owner landing job owns this handoff until it merges or stops.
    Dispatched,
    /// Merged and completed against verified external evidence.
    Merged,
    /// Stopped with durable evidence. The owner may automatically retry a cleared
    /// waiting gate within its budget; an operator may explicitly retry a healthy
    /// authorized handoff. Candidate repair needs validation and a new handoff.
    Stopped,
}

/// The owner's durable record of landing work for one handoff. Handoff identity
/// deduplicates job creation: a second dispatch for a live attempt is refused
/// rather than starting a second merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingAttempt {
    pub handoff_id: String,
    pub authorization_id: String,
    pub task_id: String,
    pub claim_id: String,
    pub attempt: u32,
    pub state: LandingAttemptState,
    /// The owner-local job run carrying this attempt, once it is submitted. An
    /// attempt reserved before submission records it on the next dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// How many earlier attempts only met the task's hold.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub held_attempts: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl LandingAttempt {
    /// The key the owner job of one attempt is submitted under. The store
    /// requires it before it lets a terminal job's attempt be succeeded.
    pub fn job_key(handoff_id: &str, attempt: u32) -> String {
        format!("landing:{handoff_id}:{attempt}")
    }

    /// This attempt's number without the ones that only met the task's hold:
    /// waiting for a hold spends no retry.
    pub fn counted_attempt(&self) -> u32 {
        self.attempt.saturating_sub(self.held_attempts)
    }

    /// Whether ordinary automatic retries are spent. Task holds bypass this limit.
    pub fn automatic_retries_spent(&self) -> bool {
        self.counted_attempt() >= MAX_AUTOMATIC_LANDING_ATTEMPTS
    }

    /// The gate a stopped attempt waits for, when its evidence names one.
    pub fn waiting_gate(&self) -> Option<LandingWaitGate> {
        match LandingStopEvidence::parse(self.evidence.as_deref()?) {
            LandingStopEvidence::OwnerRefusal(refusal) => refusal.waiting_gate,
            _ => None,
        }
    }
}

/// Discriminator of an [`OwnerLandingRefusal`]: its `kind` is always
/// `owner_landing_refusal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerLandingRefusalKind {
    OwnerLandingRefusal,
}

/// The bounded, redacted human reason of an [`OwnerLandingRefusal`], with
/// the size of the text it was cut from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingRefusalReason {
    pub value: String,
    #[serde(default)]
    pub original_chars: usize,
    #[serde(default)]
    pub truncated: bool,
}

/// A waiting gate that can clear without changing an accepted candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingWaitGate {
    /// The base's checks must finish successfully before landing resumes.
    BaseChecksPending,
    /// A reserved candidate rerun must yield passing checks before landing resumes.
    CandidateRerunPending,
    /// Required or owner-owed checks are still running on the candidate.
    RequiredChecksPending,
    /// Failed-job logs must become readable before the failure can be classified.
    JobLogsUnavailable,
    /// The forge must answer read-only observation queries again before landing resumes.
    ForgeObservationUnavailable,
    /// The task's hold must be released before landing resumes.
    TaskHeld,
}

impl LandingWaitGate {
    /// The delivery stop code recorded with an automatic retry reservation.
    pub fn stop_code(self) -> &'static str {
        match self {
            Self::BaseChecksPending => "delivery_base_checks_pending",
            Self::CandidateRerunPending => "delivery_candidate_rerun_pending",
            Self::RequiredChecksPending => "delivery_requirements_unsatisfied",
            Self::TaskHeld => "delivery_task_held",
            Self::JobLogsUnavailable | Self::ForgeObservationUnavailable => {
                "delivery_forge_observation_unavailable"
            }
        }
    }
}

/// The diagnostic an owner landing stop records as its attempt's evidence.
///
/// Fields serialize in this declaration order, which is the stored byte
/// order: keep it. The bounded observations no reader interprets stay
/// opaque JSON; they default to `null` when older evidence omits them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OwnerLandingRefusal {
    #[serde(default)]
    pub schema_version: u32,
    pub kind: OwnerLandingRefusalKind,
    pub reason: LandingRefusalReason,
    #[serde(default)]
    pub repairable: bool,
    /// Typed retry eligibility, separate from opaque diagnostic observations.
    /// Older stops lacking this evidence remain available for explicit retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_gate: Option<LandingWaitGate>,
    #[serde(default)]
    pub accepted: serde_json::Value,
    #[serde(default)]
    pub owner_owed: serde_json::Value,
    #[serde(default)]
    pub observation: serde_json::Value,
    #[serde(default)]
    pub workflow_prerequisites: serde_json::Value,
    #[serde(default)]
    pub emission_proof: serde_json::Value,
    /// The engine sets this to `true` for every `StopForRequeue`. If the
    /// landing repair budget is spent, the task is blocked while this evidence
    /// stays on the attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requeue: Option<bool>,
}

/// [`LandingAttempt::evidence`] read once: the stored string stays opaque
/// and byte-identical, and every reader decodes it through
/// [`LandingStopEvidence::parse`].
#[derive(Debug, Clone, PartialEq)]
pub enum LandingStopEvidence {
    /// An `owner_landing_refusal` diagnostic with a non-blank reason.
    OwnerRefusal(Box<OwnerLandingRefusal>),
    /// A stop reason the engine recorded as a JSON string literal: `raw`
    /// is the stored text, quotes included, and `decoded` its content.
    JsonString { raw: String, decoded: String },
    /// Anything else, shown as stored: older plain text, merge evidence,
    /// other JSON, or a refusal whose reason is missing or blank.
    Text(String),
}

impl LandingStopEvidence {
    /// Decode one stored evidence string. Never fails: what is not a
    /// readable refusal or JSON string stays [`LandingStopEvidence::Text`].
    pub fn parse(evidence: &str) -> Self {
        let raw = || evidence.to_string();
        match serde_json::from_str::<serde_json::Value>(evidence) {
            Err(_) => Self::Text(raw()),
            Ok(serde_json::Value::String(decoded)) => Self::JsonString {
                raw: raw(),
                decoded,
            },
            Ok(value) => match serde_json::from_value::<OwnerLandingRefusal>(value) {
                Ok(refusal) if !refusal.reason.value.trim().is_empty() => {
                    Self::OwnerRefusal(Box::new(refusal))
                }
                _ => Self::Text(raw()),
            },
        }
    }

    /// The text status notes, revocation reasons, repair stop text and
    /// blocked comments carry: a refusal's human reason, otherwise the
    /// evidence exactly as stored.
    pub fn operator_reason(&self) -> &str {
        match self {
            Self::OwnerRefusal(refusal) => &refusal.reason.value,
            Self::JsonString { raw, .. } | Self::Text(raw) => raw,
        }
    }
}

/// An operator's compare-and-reserve request for the same immutable handoff.
/// No pipeline input or replacement authority is accepted by this operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingRetryRequest {
    pub handoff_id: String,
    pub expected_candidate_commit: String,
    pub expected_base_commit: String,
    pub expected_latest_attempt: u32,
    pub expected_latest_state: LandingAttemptState,
    pub reason: String,
    pub request_key: String,
}

/// Durable outbox receipt, committed with the reserved attempt before submission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandingRetryReceipt {
    pub request: LandingRetryRequest,
    pub actor: String,
    pub attempt: u32,
    pub created_at: DateTime<Utc>,
}

/// The note of a [`LANDING_COMPLETED_EVENT`] history entry: the owner
/// landing's JSON evidence, read once.
///
/// Writers own the stored bytes; this type only reads them. Unknown keys are
/// ignored, and a field whose stored value has another shape reads as absent,
/// as the untyped readers it replaces treated it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct LandingCompletedNote {
    /// How the candidate was delivered.
    #[serde(default, deserialize_with = "lenient")]
    pub delivery: Option<LandingCompletedDelivery>,
    /// The outcome of reconciling an unresolved local merge intent.
    #[serde(default, deserialize_with = "lenient")]
    pub reconciled: Option<LandingReconciled>,
    /// The handed-off candidate commit.
    #[serde(default, deserialize_with = "lenient")]
    pub candidate: Option<String>,
    /// The local ref a local landing verified or advanced.
    #[serde(default, deserialize_with = "lenient")]
    pub landing_ref: Option<String>,
    /// The delivery identity friction resolution retries from.
    #[serde(default, deserialize_with = "lenient")]
    pub friction_resolution: Option<LandingFrictionResolution>,
}

impl LandingCompletedNote {
    /// Parse the note of a [`LANDING_COMPLETED_EVENT`] entry: `None` for
    /// another event, a missing note, or a note that is not a JSON object.
    pub fn from_history_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != LANDING_COMPLETED_EVENT {
            return None;
        }
        Self::parse(entry.note.as_deref()?)
    }

    /// Parse one stored note: `None` unless it is a JSON object.
    pub fn parse(note: &str) -> Option<Self> {
        let object =
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(note).ok()?;
        serde_json::from_value(serde_json::Value::Object(object)).ok()
    }

    /// Pull request number recorded in a [`LANDING_COMPLETED_EVENT`] entry's
    /// structured JSON note (`/delivery/pr_number` or `/pull_request`), or
    /// `None` for any other event or non-PR delivery.
    pub fn pr_number_from_entry(entry: &TaskHistoryEntry) -> Option<String> {
        if entry.event != LANDING_COMPLETED_EVENT {
            return None;
        }
        let object = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
            entry.note.as_deref()?,
        )
        .ok()?;
        let value = serde_json::Value::Object(object);
        let candidate = value
            .pointer("/delivery/pr_number")
            .or_else(|| value.get("pull_request"))?;
        let number = match candidate {
            serde_json::Value::String(raw) => raw.trim().parse::<u64>().ok()?,
            serde_json::Value::Number(raw) => raw.as_u64()?,
            _ => return None,
        };
        (number > 0).then(|| number.to_string())
    }

    /// The merge commit of a pull-request delivery.
    pub fn merge_commit(&self) -> Option<&str> {
        self.pull_request().map(|pr| pr.merge_commit.as_str())
    }

    /// The merged pull request's evidence, for a pull-request delivery.
    pub fn pull_request(&self) -> Option<&LandingCompletedPullRequest> {
        match &self.delivery {
            Some(LandingCompletedDelivery::PullRequest(pr)) => Some(pr),
            _ => None,
        }
    }

    /// Whether the candidate itself landed on a local ref: a `local_candidate`
    /// delivery, or a reconciled intent whose target contains the candidate.
    pub fn is_local_landing(&self) -> bool {
        self.delivery
            == Some(LandingCompletedDelivery::Local(
                LandingCompletedLocalDelivery::LocalCandidate,
            ))
            || self.reconciled == Some(LandingReconciled::LocalTargetContainsCandidate)
    }

    /// Whether the delivery landed no commit of its own: `already_landed`
    /// or `no_diff`.
    pub fn is_clean_tree(&self) -> bool {
        matches!(
            self.delivery,
            Some(LandingCompletedDelivery::Local(
                LandingCompletedLocalDelivery::AlreadyLanded
                    | LandingCompletedLocalDelivery::NoDiff
            ))
        )
    }

    /// The landed commit: a pull request's merge commit, else the candidate
    /// of a local landing. Returned as stored, unvalidated.
    pub fn landed_commit(&self) -> Option<&str> {
        self.merge_commit().or_else(|| {
            self.is_local_landing()
                .then_some(self.candidate.as_deref())
                .flatten()
        })
    }

    /// The branch [`landed_commit`](Self::landed_commit) landed on: a pull
    /// request's base ref, else a local landing's ref. Returned as stored.
    pub fn landed_branch(&self) -> Option<&str> {
        match self.pull_request() {
            Some(pr) => pr.base_ref.as_deref(),
            None => self
                .is_local_landing()
                .then_some(self.landing_ref.as_deref())
                .flatten(),
        }
    }
}

/// The `delivery` of a [`LandingCompletedNote`]: a merged pull request's
/// evidence object, or the name of a delivery with no external merge.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum LandingCompletedDelivery {
    /// The verified merge of the candidate pull request.
    PullRequest(LandingCompletedPullRequest),
    /// A delivery that performed no pull-request merge.
    Local(LandingCompletedLocalDelivery),
}

/// The verified evidence of a merged candidate pull request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LandingCompletedPullRequest {
    /// The commit the provider reports the merge created.
    pub merge_commit: String,
    /// The branch the pull request merged into.
    #[serde(default, deserialize_with = "lenient")]
    pub base_ref: Option<String>,
}

/// A [`LandingCompletedDelivery`] with no pull-request merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingCompletedLocalDelivery {
    /// The candidate was fast-forwarded onto, or found in, the landing ref.
    LocalCandidate,
    /// A covering commit already on the landing ref delivered the task.
    AlreadyLanded,
    /// The clean base itself was the delivery.
    NoDiff,
}

/// The `reconciled` outcome of a [`LandingCompletedNote`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LandingReconciled {
    /// The local target already contains the candidate.
    LocalTargetContainsCandidate,
    /// The local target does not contain the candidate.
    LocalTargetUnchanged,
}

/// The `friction_resolution` of a [`LandingCompletedNote`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LandingFrictionResolution {
    /// The commit that delivered the task.
    pub commit: String,
    /// The pull request that delivered it, when one did.
    #[serde(default, deserialize_with = "lenient")]
    pub pr_number: Option<u64>,
}

/// Verified merge evidence recorded on an [`EXTERNAL_MERGE_SETTLED_EVENT`]
/// history entry as [`TaskDecision::ExternalMergeSettled`].
///
/// Readers act on [`ExternalMergeSettlementEvidence::from_history_entry`],
/// which reads the typed decision first and consults the legacy note parser
/// only when an entry carries no decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalMergeSettlementEvidence {
    /// Pull request number merged into `base_branch`.
    pub pr_number: u64,
    /// Target branch the pull request merged into.
    pub base_branch: String,
    /// Full 40-character hexadecimal merge commit SHA.
    pub merge_commit: String,
}

impl ExternalMergeSettlementEvidence {
    /// Read verified external merge settlement evidence from one history entry.
    ///
    /// Requires [`EXTERNAL_MERGE_SETTLED_EVENT`] transitioning to
    /// [`TaskStatus::Done`]. Prefers [`TaskDecision::ExternalMergeSettled`];
    /// a malformed or unrelated typed decision returns `None` without falling
    /// through to the display note. Only entries written without a decision
    /// fall back to parsing the legacy settlement note.
    pub fn from_history_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != EXTERNAL_MERGE_SETTLED_EVENT || entry.to_status != Some(TaskStatus::Done)
        {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::ExternalMergeSettled(evidence)) => {
                evidence.is_valid().then(|| evidence.clone())
            }
            Some(_) => None,
            None => parse_legacy_external_merge_note(entry.note.as_deref()?),
        }
    }

    /// Whether every field holds a valid external merge settlement value: a
    /// non-zero pull request number, a non-blank branch without whitespace,
    /// and a full 40-hex SHA-1 merge commit.
    pub fn is_valid(&self) -> bool {
        self.pr_number > 0
            && !self.base_branch.is_empty()
            && !self.base_branch.chars().any(char::is_whitespace)
            && is_sha1_commit_id(&self.merge_commit)
    }
}

enum LegacySettlementForm {
    OutsideOrbit,
    OwnerDecision,
}

/// Read an optional field leniently: a value of another shape is absent.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// Parse one legacy [`EXTERNAL_MERGE_SETTLED_EVENT`] display note written
/// before [`TaskDecision::ExternalMergeSettled`] existed.
// compat-until: 2027-01-03 (658fd47c8)
fn parse_legacy_external_merge_note(note: &str) -> Option<ExternalMergeSettlementEvidence> {
    let landed = note.strip_prefix("settled from pull request #")?;
    let (pr_part, merged) = landed.split_once(", merged into ")?;
    let pr_number = parse_legacy_pr_number(pr_part)?;
    let (body, form) = strip_legacy_settlement_suffix(merged)?;
    let (branch_part, commit) = body.rsplit_once(" as ")?;
    let merge_commit = commit.trim();
    if !is_sha1_commit_id(merge_commit) {
        return None;
    }
    let base_branch = parse_legacy_base_branch(branch_part, form)?;
    let evidence = ExternalMergeSettlementEvidence {
        pr_number,
        base_branch: base_branch.to_string(),
        merge_commit: merge_commit.to_string(),
    };
    evidence.is_valid().then_some(evidence)
}

fn parse_legacy_pr_number(pr_part: &str) -> Option<u64> {
    let digits = match pr_part.split_once(' ') {
        Some((digits, detail)) if detail.starts_with('(') && detail.ends_with(')') => digits,
        Some(_) => return None,
        None => pr_part,
    };
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|&number| number > 0)
}

fn strip_legacy_settlement_suffix(merged: &str) -> Option<(&str, LegacySettlementForm)> {
    if let Some((body, head_sha)) = merged.split_once(LEGACY_VERIFIED_HEAD_SUFFIX) {
        return is_sha1_commit_id(head_sha).then_some((body, LegacySettlementForm::OutsideOrbit));
    }
    if let Some(body) = merged.strip_suffix(" outside Orbit") {
        return Some((body, LegacySettlementForm::OutsideOrbit));
    }
    merged
        .strip_suffix(" by owner decision")
        .map(|body| (body, LegacySettlementForm::OwnerDecision))
}

fn parse_legacy_base_branch(branch_part: &str, form: LegacySettlementForm) -> Option<&str> {
    let branch = match form {
        LegacySettlementForm::OutsideOrbit => match branch_part.rsplit_once(" at ") {
            Some((branch, timestamp)) => {
                if timestamp.trim().is_empty() {
                    return None;
                }
                branch.trim()
            }
            None => branch_part.trim(),
        },
        LegacySettlementForm::OwnerDecision => branch_part.trim(),
    };
    (!branch.is_empty() && !branch.chars().any(char::is_whitespace)).then_some(branch)
}

/// The landing repair requeues that count against a task's budget, from its
/// history event names in order: those after its last exhaustion, which an
/// operator answered by unblocking the task.
pub fn landing_repairs_spent<'a>(events: impl IntoIterator<Item = &'a str>) -> usize {
    events.into_iter().fold(0, |spent, event| match event {
        LANDING_REPAIR_REQUEUED_EVENT => spent + 1,
        LANDING_REPAIR_EXHAUSTED_EVENT => 0,
        _ => spent,
    })
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes the field by reference"
)]
fn is_zero(count: &u32) -> bool {
    *count == 0
}
