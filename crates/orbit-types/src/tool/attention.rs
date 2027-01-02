//! Public records of the read-only operator attention feed.

mod empty_as_null {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
        if value.is_empty() {
            serializer.serialize_none()
        } else {
            serializer.serialize_str(value)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
    }
}

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum character length of [`AttentionItem::reason`].
pub const ATTENTION_REASON_MAX_CHARS: usize = 240;

/// Maximum character length of [`AttentionItem::reason_full`].
pub const ATTENTION_REASON_FULL_MAX_CHARS: usize = 2000;

/// Closed vocabulary of attention source conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// The `pilot_warning` source condition.
    PilotWarning,
    /// The `pilot_hold` source condition.
    PilotHold,
    /// The `blocked` source condition.
    Blocked,
    /// The `decision_open` source condition.
    DecisionOpen,
    /// The `review_waiting` source condition.
    ReviewWaiting,
    /// A review task whose delivery PR has stalled.
    ReviewDeliveryStalled,
    /// A review task whose delivery PR merged, but settlement was refused.
    MergeSettlementRefused,
    /// The `run_failed` source condition.
    RunFailed,
    /// The `run_stuck` source condition.
    RunStuck,
    /// The `claim_stale` source condition.
    ClaimStale,
    /// Deliveries are held because the local base is stale or diverged.
    DeliveryStaleBase,
    /// The `ci_red` source condition.
    CiRed,
    /// The `friction_untriaged` source condition.
    FrictionUntriaged,
    /// The `host_unhealthy` source condition.
    HostUnhealthy,
    /// The `notice_open` source condition: an effective-open fleet notice.
    NoticeOpen,
    /// The `resident_stalled` source condition: an active resident mandate
    /// with no checkpoint for twice its heartbeat, or three `incomplete`
    /// cycles in a row.
    ResidentStalled,
    /// The `routine_tripped` source condition: a routine whose circuit
    /// breaker opened on this host after repeated identical failures.
    RoutineTripped,
    /// The `drain_paused` source condition: with the standing-drain keeper
    /// enabled, the workspace's drain intent has been paused for over 12
    /// hours while work waits.
    DrainPaused,
    /// The `drain_breaker_open` source condition: with the standing-drain
    /// keeper enabled, its crash breaker is open and it submits no drain until
    /// a person starts one.
    DrainBreakerOpen,
    /// The `held_ready` source condition: a `backlog` task that only its
    /// `no-drain` tag has kept out of every drain for two hours.
    HeldReady,
    /// The `provider_limit_wait` source condition: a `backlog` task no live
    /// executor takes because its crew is over a provider usage limit, once
    /// it has waited an hour and the limit resets more than an hour later.
    ProviderLimitWait,
    /// A conditional final-recovery requeue in the backlog.
    FinalRecoveryWait,
    /// The `parked_lock` source condition: a task parked in `review` or
    /// `in-progress` under `no-drain` for two hours whose footprint locks
    /// keep an eligible `backlog` task out of every drain.
    ParkedLock,
    /// The `act_open` source condition: an open act request awaiting approval.
    ActOpen,
    /// The `act_failed` source condition: an act request a pre-approved line
    /// settled with no press, whose run failed or ended with no outcome.
    ActFailed,
}

impl AttentionKind {
    /// Stable wire names, including kinds implemented by later source slices.
    pub const NAMES: &'static [&'static str] = &[
        "pilot_warning",
        "pilot_hold",
        "blocked",
        "decision_open",
        "review_waiting",
        "review_delivery_stalled",
        "merge_settlement_refused",
        "run_failed",
        "run_stuck",
        "claim_stale",
        "delivery_stale_base",
        "ci_red",
        "friction_untriaged",
        "host_unhealthy",
        "notice_open",
        "resident_stalled",
        "routine_tripped",
        "drain_paused",
        "drain_breaker_open",
        "held_ready",
        "provider_limit_wait",
        "final_recovery_wait",
        "parked_lock",
        "act_open",
        "act_failed",
    ];

    /// Kinds read when a call names none: the kinds this build derives.
    /// The others are accepted by name and report `degraded` until their
    /// sources land.
    pub const DEFAULT_NAMES: &'static [&'static str] = &[
        "pilot_warning",
        "pilot_hold",
        "blocked",
        "decision_open",
        "review_waiting",
        "review_delivery_stalled",
        "merge_settlement_refused",
        "run_failed",
        "run_stuck",
        "claim_stale",
        "delivery_stale_base",
        "ci_red",
        "friction_untriaged",
        "host_unhealthy",
        "notice_open",
        "resident_stalled",
        "routine_tripped",
        "drain_paused",
        "drain_breaker_open",
        "held_ready",
        "provider_limit_wait",
        "final_recovery_wait",
        "parked_lock",
        "act_open",
        "act_failed",
    ];

    /// Task conditions reported by the workspace's owner host.
    pub const TASK_LEVEL_NAMES: &'static [&'static str] = &[
        "pilot_warning",
        "pilot_hold",
        "blocked",
        "decision_open",
        "review_waiting",
        "review_delivery_stalled",
        "merge_settlement_refused",
        "held_ready",
        "provider_limit_wait",
        "final_recovery_wait",
        "parked_lock",
        "act_open",
        "act_failed",
    ];

    /// Stable wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PilotWarning => "pilot_warning",
            Self::PilotHold => "pilot_hold",
            Self::Blocked => "blocked",
            Self::DecisionOpen => "decision_open",
            Self::ReviewWaiting => "review_waiting",
            Self::ReviewDeliveryStalled => "review_delivery_stalled",
            Self::MergeSettlementRefused => "merge_settlement_refused",
            Self::RunFailed => "run_failed",
            Self::RunStuck => "run_stuck",
            Self::ClaimStale => "claim_stale",
            Self::DeliveryStaleBase => "delivery_stale_base",
            Self::CiRed => "ci_red",
            Self::FrictionUntriaged => "friction_untriaged",
            Self::HostUnhealthy => "host_unhealthy",
            Self::NoticeOpen => "notice_open",
            Self::ResidentStalled => "resident_stalled",
            Self::RoutineTripped => "routine_tripped",
            Self::DrainPaused => "drain_paused",
            Self::DrainBreakerOpen => "drain_breaker_open",
            Self::HeldReady => "held_ready",
            Self::ProviderLimitWait => "provider_limit_wait",
            Self::FinalRecoveryWait => "final_recovery_wait",
            Self::ParkedLock => "parked_lock",
            Self::ActOpen => "act_open",
            Self::ActFailed => "act_failed",
        }
    }
}

/// Who the act that settles an item is waited from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionAwaits {
    /// Settling it needs operator authority, a decision for the operator is
    /// open on it, or a person must act outside Orbit. Also an item Orbit
    /// cannot classify, and one from a host that does not say.
    #[default]
    Operator,
    /// An agent or Orbit itself settles it.
    Agent,
    /// Someone holds it on purpose.
    Held,
}

/// Severity in increasing order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionSeverity {
    /// Informational operator wait.
    Low,
    /// A condition worth addressing.
    Medium,
    /// Work is held or the condition has aged.
    High,
    /// A condition stops other work.
    Critical,
}

/// Identity of an in-scope workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionWorkspace {
    /// Logical workspace id; empty (`null` on the wire) for an item about a
    /// host with no workspace, such as an unreachable destination.
    #[serde(with = "empty_as_null")]
    pub id: String,
    /// Registered name; empty (`null` on the wire) like `id`.
    #[serde(with = "empty_as_null")]
    pub name: String,
    /// Host-qualified selector, attached by the federated aggregator from the
    /// destination's live workspace list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
}

impl AttentionWorkspace {
    /// A workspace identity without a federated selector.
    pub fn local(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            selector: None,
        }
    }

    /// The `{id: null, name: null}` workspace of a host-level item.
    pub fn none() -> Self {
        Self::local("", "")
    }
}

/// Reachability of one host in a federated response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionHostStatus {
    /// Pinned machine id.
    pub machine_id: String,
    /// Configured display name.
    pub name: String,
    /// `reachable`, `unreachable_destination` or `tool_not_on_this_host`.
    pub reachability: String,
}

/// One failing or warning `orbit doctor` workspace check the attention read runs, the local
/// `host_unhealthy` source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionHealthCheck {
    /// Stable doctor check name.
    pub check: String,
    /// `warning` or `error`.
    pub status: String,
    /// The check's own message.
    pub message: String,
    /// The check's fix hint, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Host whose authoritative state produced the item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionHost {
    /// Stable machine id.
    pub machine_id: String,
    /// Configured display name.
    pub name: String,
}

/// A suggested action; reading a feed never executes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionNext {
    /// Imperative description.
    pub summary: String,
    /// Tool when the action has an MCP surface.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// Complete known input; arguments needing operator judgment are omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// Copyable CLI invocation, with placeholders for required operator input.
    pub command: String,
    /// Arguments the operator must provide; `a.b` names field `b` of input
    /// object `a`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    /// Alternative actions or inspection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<AttentionNext>,
}

impl AttentionNext {
    /// A copyable command with no tool call and nothing left for the operator
    /// to fill in. Set `needs` or `also` with struct update syntax.
    #[must_use]
    pub fn command(summary: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            tool: None,
            input: None,
            command: command.into(),
            needs: Vec::new(),
            also: Vec::new(),
        }
    }

    /// A tool call whose input is already known, with the copyable command for
    /// the same action. Set `needs` or `also` with struct update syntax.
    #[must_use]
    pub fn tool_call(
        summary: impl Into<String>,
        tool: impl Into<String>,
        input: Value,
        command: impl Into<String>,
    ) -> Self {
        Self {
            summary: summary.into(),
            tool: Some(tool.into()),
            input: Some(input),
            command: command.into(),
            needs: Vec::new(),
            also: Vec::new(),
        }
    }

    /// Name a suggestion whose tool is a family operation by the family tool
    /// a caller invokes, with the operation's `action` in its input, here and
    /// in every alternative.
    pub fn name_tool_family(&mut self) {
        if let Some(tool) = self.tool.take() {
            let input = self
                .input
                .take()
                .unwrap_or_else(|| Value::Object(Default::default()));
            let (tool, input) = super::family::tool_family_call(&tool, input);
            self.tool = Some(tool);
            self.input = Some(input)
                .filter(|input| input.as_object().is_none_or(|object| !object.is_empty()));
        }
        for also in &mut self.also {
            also.name_tool_family();
        }
    }
}

/// Subject task metadata used by task-scoped filters.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionTask {
    /// Current lifecycle state.
    pub status: crate::task::TaskStatus,
    /// Task tags.
    pub tags: Vec<String>,
    /// Assigned crew, omitted when unassigned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crew: Option<String>,
    /// Attributed orchestrator, omitted when unattributed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<String>,
    /// Task title.
    pub title: String,
}

/// A task named as part of what an item waits for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionCauseTask {
    /// The task's id.
    pub task_id: String,
    /// Its title, when the task is still open and its record can be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The workspace that holds it, when that is another workspace of the
    /// item's host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// What a stopped task waits for, as its records say. A part with no record is
/// absent, and no part comes from the words of a reason.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AttentionCause {
    /// The kind of the blocker the implementer declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker_kind: Option<String>,
    /// The task's unfinished dependencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<AttentionCauseTask>,
    /// The task the pilot found this one to duplicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<AttentionCauseTask>,
    /// The open decision request on the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
}

impl AttentionCause {
    /// `None` when no part is recorded.
    pub fn recorded(self) -> Option<Self> {
        let Self {
            blocker_kind,
            dependencies,
            duplicate_of,
            decision_id,
        } = &self;
        (blocker_kind.is_some()
            || !dependencies.is_empty()
            || duplicate_of.is_some()
            || decision_id.is_some())
        .then_some(self)
    }
}

/// One answer of the decision request an item carries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionAnswer {
    /// The answer's id, as `orbit.decision.answer` takes it.
    pub option_id: String,
    /// Whether choosing it changes anything beyond recording the answer.
    pub changes: bool,
}

/// One currently actionable source condition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionItem {
    /// Stable identity independent of material state.
    pub id: String,
    /// Source condition.
    pub kind: AttentionKind,
    /// Who it waits for.
    #[serde(default)]
    pub awaits: AttentionAwaits,
    /// Derived urgency.
    pub severity: AttentionSeverity,
    /// Authoritative workspace.
    pub workspace: AttentionWorkspace,
    /// Authoritative host.
    pub host: AttentionHost,
    /// Subject references.
    pub refs: Value,
    /// Subject metadata, absent for non-task items.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<AttentionTask>,
    /// Condition onset.
    pub since: Option<chrono::DateTime<chrono::Utc>>,
    /// Age at generation, absent when onset is unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<u64>,
    /// Attached decision expiration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Bounded one-line quotation of the source (at most
    /// [`ATTENTION_REASON_MAX_CHARS`] characters).
    pub reason: String,
    /// Full bounded quotation of the source (at most
    /// [`ATTENTION_REASON_FULL_MAX_CHARS`] characters) when the source exceeds
    /// [`Self::reason`]'s limit; omitted when [`Self::reason`] already holds
    /// the complete text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_full: Option<String>,
    /// Bounded kind-specific context.
    pub detail: Value,
    /// What a `blocked` or `pilot_hold` task waits for, where recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<AttentionCause>,
    /// The answers of the item's open request, recommended first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers: Vec<AttentionAnswer>,
    /// Suggested resolution.
    pub next: AttentionNext,
    /// Material-state digest, excluding elapsed time.
    pub fingerprint: String,
}

impl AttentionItem {
    /// A medium-severity item whose optional fields are empty.
    ///
    /// Callers name only what they set, through struct update syntax, and pass
    /// a reason a source has already shortened. `workspace_and_host` is that
    /// pair. [`Self::with_age`] sets onset and age together; a host item leaves
    /// both unset. Compute [`Self::fingerprint`] after severity is final: the
    /// digest covers it.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        kind: AttentionKind,
        workspace_and_host: (AttentionWorkspace, AttentionHost),
        refs: Value,
        reason: impl Into<String>,
        detail: Value,
        next: AttentionNext,
    ) -> Self {
        let (workspace, host) = workspace_and_host;
        Self {
            id: id.into(),
            kind,
            awaits: AttentionAwaits::default(),
            severity: AttentionSeverity::Medium,
            workspace,
            host,
            refs,
            task: None,
            since: None,
            age_seconds: None,
            expires_at: None,
            reason: reason.into(),
            reason_full: None,
            detail,
            cause: None,
            answers: Vec::new(),
            next,
            fingerprint: String::new(),
        }
    }

    /// Set onset and the age at `now` together.
    ///
    /// A `since` after `now` records an age of zero.
    #[must_use]
    pub fn with_age(
        mut self,
        since: chrono::DateTime<chrono::Utc>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        self.since = Some(since);
        self.age_seconds = Some((now - since).num_seconds().max(0) as u64);
        self
    }
}

/// Why a source could not supply complete candidates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionDegraded {
    /// Workspace or host scope.
    pub scope: String,
    /// Affected kind.
    pub kind: String,
    /// Stable degradation code.
    pub code: String,
    /// Whose items could be missing from the read.
    #[serde(default)]
    pub awaits: AttentionAwaits,
    /// Source error or capability explanation.
    pub message: String,
    /// Stable subject identity within `(scope, kind, code)` when a source
    /// degrades per workflow or item rather than for the whole workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

/// Delta cursor disposition; unusable tokens always restart the full list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionCursorStatus {
    /// No token supplied.
    None,
    /// A valid token selected a delta.
    Accepted,
    /// Token exceeded its TTL.
    Expired,
    /// Malformed or future token.
    Invalid,
    /// Unknown format version.
    Unsupported,
}

/// Counts for the public page after source caps and delta selection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionCounts {
    /// Matching delta items before the public page limit.
    pub matching: usize,
    /// Items in this public page.
    pub returned: usize,
    /// Whether the public page limit omitted unseen items.
    pub truncated: bool,
    /// Returned items by kind.
    pub by_kind: std::collections::BTreeMap<AttentionKind, usize>,
    /// Returned items by severity.
    pub by_severity: std::collections::BTreeMap<AttentionSeverity, usize>,
    /// Matching items already seen; present only in accepted delta mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unchanged: Option<usize>,
    /// The workspaces, or hosts, of items the public page limit omitted;
    /// named only on a read that selects `awaits`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut_places: Vec<String>,
}

/// What a read that selects `awaits` left to the other parties.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AttentionOthers {
    /// Items that pass every other filter, by kind.
    pub by_kind: std::collections::BTreeMap<AttentionKind, usize>,
    /// The open incident notices among them, whole: a reader that asked for
    /// its own items still shows that an incident is open.
    pub incidents: Vec<AttentionItem>,
}

/// A stateless continuation token and its disposition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionCursor {
    /// Opaque token for the next read.
    pub next: String,
    /// Disposition of the supplied token.
    pub status: AttentionCursorStatus,
    /// Present when the seen set exceeded the protocol cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
}

/// Public response of the local attention operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttentionEnvelope {
    /// Wire schema version.
    pub schema_version: u32,
    /// Shared evaluation time for this response.
    pub generated_at: chrono::DateTime<chrono::Utc>,
    /// `true` only on the federated aggregator's candidate read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_read: Option<bool>,
    /// Echoed input filters with resolved workspace identities.
    pub filters: Value,
    /// The ordered public page.
    pub items: Vec<AttentionItem>,
    /// What the `awaits` filter left out; absent on a read without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub others: Option<AttentionOthers>,
    /// Page and delta counts.
    pub counts: AttentionCounts,
    /// Stateless delta continuation.
    pub cursor: AttentionCursor,
    /// Per-host reachability; present when more than the local host was in scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<AttentionHostStatus>,
    /// Registered peers skipped because an operator marked them offline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acknowledged: Vec<crate::identity::AcknowledgedHost>,
    /// Incomplete or unreadable sources.
    pub degraded: Vec<AttentionDegraded>,
    /// Explicit human-readable result, including empty and quiet states.
    pub message: String,
}
