use chrono::{DateTime, Utc};
use orbit_types::plugin::{PluginProvenance, PluginSecretUpdateStatus};
use orbit_types::telemetry::{AuditAttribution, AuditEventStatus, AuditOwnerFinding};
use orbit_types::tool::{McpCapability, McpTransport};
use std::collections::{BTreeMap, BTreeSet};

/// The [`AuditReservationParams::target`] of a call whose input names no
/// identifier.
pub const AUDIT_RESERVATION_NO_TARGET: &str = "(no identifier)";

/// The origin of a key a run's plugin broker authenticated.
pub const AUDIT_CALL_KEY_ORIGIN_BROKER: &str = "broker";

/// The origin of a key a claimed worker's call carried to its owner, under
/// the worker's claim binding.
pub const AUDIT_CALL_KEY_ORIGIN_CLAIM: &str = "claim";

#[derive(Debug, Clone)]
pub struct AuditEventInsertParams {
    pub execution_id: String,
    pub command: String,
    pub subcommand: Option<String>,
    pub tool_name: Option<String>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub role: String,
    pub status: AuditEventStatus,
    pub exit_code: i32,
    pub duration_ms: i64,
    pub working_directory: String,
    pub arguments_json: Option<String>,
    pub stdout_truncated: Option<String>,
    pub stderr_truncated: Option<String>,
    pub error_message: Option<String>,
    pub host: Option<String>,
    pub pid: u32,
    pub session_id: Option<String>,
    pub workspace_id: Option<String>,
    pub caller_machine_id: Option<String>,
    pub caller_machine_name: Option<String>,
    pub process_machine_id: Option<String>,
    pub process_machine_name: Option<String>,
    pub transport: Option<McpTransport>,
    pub effective_capabilities: BTreeSet<McpCapability>,
    pub origin_session_id: Option<String>,
    pub mcp_call_id: Option<String>,
    pub lease_id: Option<String>,
    pub task_id: Option<String>,
    pub job_run_id: Option<String>,
    pub activity_id: Option<String>,
    pub step_index: Option<i64>,
}

impl AuditEventInsertParams {
    /// A row for `command` as its writer finds it: this process, a failure
    /// that has not run, and no attribution. A writer fills the rest by struct
    /// update, and states its own role, status, exit code, duration and
    /// working directory. Nothing here is redacted.
    pub fn unattributed(execution_id: String, command: &str) -> Self {
        Self {
            execution_id,
            command: command.to_string(),
            subcommand: None,
            tool_name: None,
            target_type: None,
            target_id: None,
            role: String::new(),
            status: AuditEventStatus::Failure,
            exit_code: -1,
            duration_ms: 0,
            working_directory: String::new(),
            arguments_json: None,
            stdout_truncated: None,
            stderr_truncated: None,
            error_message: None,
            host: None,
            pid: std::process::id(),
            session_id: None,
            workspace_id: None,
            caller_machine_id: None,
            caller_machine_name: None,
            process_machine_id: None,
            process_machine_name: None,
            transport: None,
            effective_capabilities: Default::default(),
            origin_session_id: None,
            mcp_call_id: None,
            lease_id: None,
            task_id: None,
            job_run_id: None,
            activity_id: None,
            step_index: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AuditEventFilter {
    pub since: Option<DateTime<Utc>>,
    pub tool_name: Option<String>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub status: Option<AuditEventStatus>,
    pub role: Option<String>,
    pub workspace_id: Option<String>,
    pub caller_machine_id: Option<String>,
    pub process_machine_id: Option<String>,
    pub transport: Option<McpTransport>,
    pub capability: Option<McpCapability>,
    pub origin_session_id: Option<String>,
    pub mcp_call_id: Option<String>,
    pub job_run_id: Option<String>,
    pub lease_id: Option<String>,
    /// Keyset cursor: only rows with `id` below this value. Stable while newer
    /// rows are appended, unlike `offset`.
    pub before_id: Option<i64>,
    /// Drop successful rows recorded by the `unverified` caller. Failures and
    /// denials from that caller stay listed.
    pub exclude_unverified_success: bool,
    pub limit: usize,
    /// Rows to skip after ordering (newest first). Pushed into SQL so a
    /// caller can page past the first `limit` rows without prefetching the
    /// entire history in front of the page it wants.
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuditToolAggregate {
    pub tool_name: String,
    pub total: i64,
    pub successes: i64,
    pub failures: i64,
    pub denials: i64,
    pub mcp_total: i64,
    pub cli_total: i64,
    pub mcp_failures: i64,
    pub cli_failures: i64,
    /// Denied tool invocations (`command = tool`, `run` or `run-mcp`).
    /// These are excluded from the raw call-rate denominator.
    pub callable_denials: i64,
    /// Raw failed tool invocations classified as unexpected by the shared
    /// incident classifier. Includes every matching row, without a scan cap.
    pub callable_unexpected_failures: i64,
    pub avg_duration_ms: f64,
}

/// One callable tool (`run` or `run-mcp`) grouped by its server-derived model.
///
/// `model` prefers `session_model`, then the role-derived `actor_model` and
/// `actor_family`, so rows written before the session column still group.
/// `unknown` is the bucket when none of those is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditToolModelAggregate {
    pub tool_name: String,
    pub model: String,
    pub successes: i64,
    pub failures: i64,
    pub denials: i64,
    pub unexpected_failures: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRoleAggregate {
    pub role: String,
    /// All audit events in the window, regardless of subcommand. Equal to
    /// `mcp + cli + other + no_subcommand`.
    pub total: i64,
    /// Tool invocations via MCP (`subcommand = 'run-mcp'`).
    pub mcp: i64,
    /// Tool invocations via CLI (`subcommand = 'run'`).
    pub cli: i64,
    /// Non-tool CLI subcommands (e.g. `show`, `list`) — present and not `run`/`run-mcp`.
    pub other: i64,
    /// Internal/system events with no subcommand at all (e.g. lock reservations).
    pub no_subcommand: i64,
}

/// Per-canonical-actor aggregate of audit events (ORB-10888).
///
/// The grouping key is `(kind, actor)`, so every granularity of one agent —
/// `claude`, `opus`, `claude-opus-5` — lands in a single row. `model` is
/// deliberately absent from the key: it is the finer grain that the raw
/// `role`-grouped aggregate already splits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditActorAggregate {
    /// [`orbit_types::telemetry::ActorKind`] as its wire string.
    pub kind: String,
    /// Canonical grouping key within `kind`: the agent family for agents, the
    /// canonical label otherwise.
    pub actor: String,
    pub vendor: Option<String>,
    pub family: Option<String>,
    pub total: i64,
    pub mcp: i64,
    pub cli: i64,
}

/// Transport-neutral invocation facts a tool session contributes to its audit
/// row, alongside the legacy [`AuditEventInsertParams`] DTO.
///
/// These stay off the DTO so the ~two dozen non-tool audit producers do not
/// have to name a field that can only ever be `None` for them.
#[derive(Debug, Clone, Copy, Default)]
pub struct AuditInvocationFields<'a> {
    /// Per-invocation correlation ID minted by the accepting process.
    pub trace_id: Option<&'a str>,
    /// Caller network address observed by the accepting process. Audit
    /// metadata, not caller identity.
    pub caller_ip: Option<&'a str>,
    /// Identity the caller claimed for itself, already normalized by
    /// [`orbit_types::telemetry::normalize_self_reported_actor`] [ORB-10890].
    ///
    /// Written to its own column and nothing else. It never contributes to
    /// [`AuditEventInsertParams::role`] or to the `actor_*` projection derived
    /// from it, so no query that reads trusted identity can pick it up.
    pub self_reported_actor: Option<&'a str>,
    /// The plugin behind this tool call: name, version, and manifest digest
    /// (design `docs/design/plugins/2_design.md` §4.4). `None` for every
    /// built-in and legacy external tool.
    pub plugin: Option<&'a PluginProvenance>,
    /// The names of the declared secrets the plugin call's request carried
    /// (design `docs/design/plugins/2_design.md` §3, "Plugin secrets"). Names
    /// only: no value reaches an audit row. Empty for every other call.
    pub plugin_secrets: &'a [String],
    /// Each secret the plugin's backend asked to rotate, by name, and whether
    /// the update was applied or refused (design
    /// `docs/design/plugins/2_design.md` §3, "Plugin secrets"). `None`, or an
    /// empty map, for every call that rotated nothing.
    pub plugin_secret_updates: Option<&'a BTreeMap<String, PluginSecretUpdateStatus>>,
    /// Set when a run's plugin broker executed the call for a sandboxed
    /// agent (design `docs/design/plugins/specs/agent-call-broker.md` §4.4): the
    /// authenticated peer's PID. The row is then written `brokered`. `None`
    /// for every in-process call.
    pub brokered_peer_pid: Option<u32>,
    /// Server-derived model for this MCP tool call. `None` for every
    /// non-MCP producer and for an MCP call with no job, crew, or client name.
    pub session_model: Option<&'a str>,
    /// The human answer a plugin decision request's apply call runs under,
    /// on that call's row and on each callback it makes. `None` otherwise.
    pub decision: Option<&'a orbit_types::task::DecisionApplyProvenance>,
    /// The id and revision of the run binding a plugin call served under
    /// (design `docs/design/plugins/2_design.md` §4.2, "Run bindings"), on a
    /// bound run's call to the binding's plugin, served or refused. `None`
    /// otherwise.
    pub plugin_binding: Option<&'a orbit_types::workflow::PluginCallBinding>,
}

/// Per-(actor, attribution) aggregate of audited tool calls [ORB-10890].
///
/// Every tool-call row in the window lands in exactly one bucket, so the
/// caller can read authenticated-only, self-reported-only, and combined
/// denominators off the same result set without inferring one from another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditAttributionAggregate {
    /// How this row's identity was established.
    pub attribution: AuditAttribution,
    /// The actor label for this bucket: the canonical actor for
    /// [`AuditAttribution::Authenticated`], the caller's own claim for
    /// [`AuditAttribution::SelfReported`], and
    /// [`orbit_types::telemetry::ANONYMOUS_ACTOR_LABEL`] otherwise.
    ///
    /// Two rows may carry the same `actor` under different `attribution`
    /// values. That is not a duplicate to be merged: it is one agent whose
    /// traffic Orbit could authenticate some of the time.
    pub actor: String,
    pub total: u64,
    /// Non-`success` rows (`failure` + `denied`).
    pub failed: u64,
    /// Tool invocations via MCP (`subcommand = 'run-mcp'`).
    pub mcp: u64,
    /// Tool invocations via CLI (`subcommand = 'run'`).
    pub cli: u64,
}

/// The record a mutating tool call reserves in the audit database before it
/// runs, under the execution id its final `audit_events` row will carry.
///
/// It holds only identity and correlation: no output and no free text. Of
/// the input it keeps only [`target`](Self::target), the identifiers the
/// call names. Completion writes the final row and deletes the reservation in one
/// transaction. A reservation that outlives its process is kept and marked
/// unresolved: whether the call's change was made is not known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditReservationParams {
    pub execution_id: String,
    pub tool_name: String,
    /// The audit `subcommand` of the entry point: `run` or `run-mcp`.
    pub entry_point: String,
    pub role: String,
    pub workspace_id: Option<String>,
    pub task_id: Option<String>,
    pub job_run_id: Option<String>,
    pub activity_id: Option<String>,
    /// The process that runs the tool.
    pub pid: u32,
    /// That process's start-identity token, which tells it apart from a
    /// later process given the same pid.
    pub pid_start_time: Option<String>,
    /// The brokered caller's pid, for a call a run's plugin broker made.
    pub peer_pid: Option<u32>,
    pub host: Option<String>,
    /// What the call was aimed at: the identifier fields of its input, as
    /// space-separated `field=value` pairs, or [`AUDIT_RESERVATION_NO_TARGET`]
    /// for a call whose input names none. Read only by people investigating
    /// an unresolved call; never used to decide an outcome or match a row.
    pub target: Option<String>,
    /// The workspace a write that may reach another workspace than the
    /// caller's was resolved to before it ran; `None` for every other call,
    /// which runs in `workspace_id`.
    pub destination_workspace_id: Option<String>,
}

/// One stored audit reservation, when it was made, and when this host found
/// its process ended without completing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditReservation {
    pub reservation: AuditReservationParams,
    pub created_at: DateTime<Utc>,
    pub unresolved_at: Option<DateTime<Utc>>,
    /// Whether the binary that made it records the call's commits as
    /// [`AuditStep`]s. Without it, a reservation made before steps existed
    /// has no evidence of what its call committed, and the absence of steps
    /// proves nothing.
    pub records_steps: bool,
}

/// One commit a reserved tool call made, or began.
///
/// A write transaction to the host store, the task registry or the recovery
/// authority records its step in its own transaction, in that database, so
/// that step is always committed; each database numbers the steps it keeps.
/// A task bundle write records its step as prepared before it changes a
/// file, and its receipt later sets the outcome; a step still prepared has
/// no receipt, and its outcome is unknown. An effect outside Orbit's
/// databases (an [`AuditEffect`]) is recorded the same way, in the host
/// store, before it is attempted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditStep {
    pub execution_id: String,
    /// The step's place among the call's steps in its database, from 1.
    pub step: i64,
    pub recorded_at: DateTime<Utc>,
    /// What committed: `store_commit` for a host-store write transaction,
    /// `task_bundle` for a write to a task's bundle, `registry_commit` and
    /// `authority_commit` for write transactions to the task registry and
    /// the recovery authority, or an [`AuditEffect`]'s name.
    pub kind: String,
    /// The writer, as `file:line`. A step from an incidental write, such as
    /// expiring an old lease, names that writer and is not by itself the
    /// change the call was made for.
    pub code_path: String,
    /// The task a `task_bundle` step wrote, or what an effect acted on;
    /// `None` for a store commit.
    pub target: Option<String>,
    /// The write's generation among the task bundle's writes; `None` for
    /// any other step.
    pub generation: Option<i64>,
    pub outcome: AuditStepOutcome,
    /// What settled an effect: the far side's answer, or why the effect was
    /// not made. `None` while it is prepared, and for every other step.
    pub receipt: Option<String>,
}

/// What a step's evidence says about its commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditStepOutcome {
    /// Begun, with no receipt yet: whether it committed is unknown.
    Prepared,
    Committed,
    /// Begun and rolled back: nothing it wrote remains.
    Aborted,
}

impl AuditStepOutcome {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "prepared" => Some(Self::Prepared),
            "committed" => Some(Self::Committed),
            "aborted" => Some(Self::Aborted),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Committed => "committed",
            Self::Aborted => "aborted",
        }
    }
}

/// What the host store gave a task bundle write before it changed a file:
/// the bundle's next generation, and the step it holds in the reserved call
/// running on this thread, if one is and its reservation is in this store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedBundleWrite {
    pub generation: i64,
    pub step: Option<AuditStepRef>,
}

/// One step of one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditStepRef {
    pub execution_id: String,
    pub step: i64,
}

/// The verdict on a prepared task bundle write, taken under its bundle's
/// write lock: `outcome` is [`AuditStepOutcome::Committed`] or
/// [`AuditStepOutcome::Aborted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleWriteReceipt<'a> {
    pub step: &'a AuditStepRef,
    pub target: &'a str,
    pub generation: i64,
    pub outcome: AuditStepOutcome,
}

/// An effect a reserved call makes outside Orbit's databases, recorded as a
/// step before it is attempted: a forge request, a call to a remote owner, a
/// worker run, a child process or a push. Its receipt, when one comes back,
/// says whether it was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditEffect {
    /// Merging a pull request at a pinned head.
    PullRequestMerge,
    /// Bringing a pull request's branch up to its base at a pinned head.
    PullRequestRefresh,
    /// Closing a pull request.
    PullRequestClose,
    /// Re-requesting a pull request's failed checks at a pinned head.
    CheckRerun,
    /// A tool call delivered to a remote owner.
    RemoteOwnerCall,
    /// Starting a worker run. The worker is another process: its own
    /// commits are recorded under the run, not under this call.
    WorkerRun,
    /// A child process a command runs. Its exit is the only receipt; what
    /// it changed is not known.
    ChildProcess,
    /// A plugin tool's call to its backend, with any secret it rotated. The
    /// backend's answer is the receipt.
    PluginCall,
    /// Pushing a ref to a remote.
    BranchPush,
}

impl AuditEffect {
    /// The step `kind` this effect records.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PullRequestMerge => "pull_request_merge",
            Self::PullRequestRefresh => "pull_request_refresh",
            Self::PullRequestClose => "pull_request_close",
            Self::CheckRerun => "check_rerun",
            Self::RemoteOwnerCall => "remote_owner_call",
            Self::WorkerRun => "worker_run",
            Self::ChildProcess => "child_process",
            Self::PluginCall => "plugin_call",
            Self::BranchPush => "branch_push",
        }
    }
}

/// What an effect's attempt proved, read from its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditEffectReceipt {
    /// The effect was made, as the receipt says.
    Made(String),
    /// The effect was not made: not sent, refused by the far side, or never
    /// started.
    NotMade(String),
    /// No receipt: whether it was made is unknown. The step stays prepared.
    Unknown,
}

impl AuditEffectReceipt {
    /// A child process that ran: its exit is the only receipt, since what it
    /// changed is not known. `exit_code` is `None` when a signal ended it.
    pub fn child_exit(exit_code: Option<i32>, timed_out: bool) -> Self {
        Self::Made(match (timed_out, exit_code) {
            (true, _) => "killed at its timeout".to_owned(),
            (false, Some(code)) => format!("exited with code {code}"),
            (false, None) => "ended by a signal".to_owned(),
        })
    }
}

/// What an owner's resolution of a call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditOwnerResolved {
    /// The final row was written and the reservation removed, or, for a
    /// recorded call that began an effect with no receipt, the finding was
    /// marked on its row.
    Resolved,
    /// The call was already resolved with the same finding; nothing changed.
    AlreadyResolved,
}

/// Who a call key belongs to: what authenticated its caller (`origin`), the
/// run it was authenticated for, and that run's workspace (empty when the run
/// names none). A key is claimed once per scope; no other scope reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditCallScope {
    pub origin: String,
    pub run_id: String,
    pub workspace_id: String,
}

/// The key a caller gave one call, and what it binds: the call's tool and the
/// digest of the request it came with. Claimed with the call's audit
/// reservation, in the same transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditCallKey {
    pub scope: AuditCallScope,
    pub key: String,
    pub tool_name: String,
    /// The sha256 of the canonical request, lowercase hex.
    pub input_digest: String,
}

/// What is known of a keyed call, read from its reservation and final row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditCallState {
    /// Reserved and not completed: still running, or its process ended and
    /// this host has not yet found that.
    Pending,
    /// Reserved, and this host found its process ended without completing
    /// it: whether its change was made is not known.
    Unresolved,
    /// Its final row is recorded. `owner_finding` is set when an owner wrote
    /// or marked that row with what they found the call did.
    Completed {
        status: AuditEventStatus,
        owner_finding: Option<AuditOwnerFinding>,
    },
    /// Its final row is recorded, but a step it began has no receipt: a task
    /// write still being settled, or an effect outside Orbit's stores (a
    /// remote owner's call, a forge request, a child process) whose answer
    /// was lost. Whether that step was made is not known until its receipt or
    /// an owner's finding settles it.
    Unsettled { status: AuditEventStatus },
    /// Neither its reservation nor its row is held.
    Unknown,
}

impl AuditCallState {
    /// The state's name in machine output.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Unresolved => "unresolved",
            Self::Completed { .. } => "completed",
            Self::Unsettled { .. } => "unsettled",
            Self::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for AuditCallState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Completed {
                status,
                owner_finding: Some(finding),
            } => write!(f, "completed ({status}), resolved by an owner as {finding}"),
            Self::Completed { status, .. } => write!(f, "completed ({status})"),
            Self::Unsettled { status } => write!(
                f,
                "completed ({status}), with a step whose outcome is unknown"
            ),
            other => f.write_str(other.as_str()),
        }
    }
}

/// One claimed key, the call it names and what is known of that call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditCallKeyClaim {
    pub key: AuditCallKey,
    pub execution_id: String,
    pub claimed_at: DateTime<Utc>,
    pub state: AuditCallState,
}

/// What a run's caller said about one invocation that ran in the caller, as
/// the run's host stores it in `caller_reports`. Everything that identifies
/// the caller is the host's stamp: the run it authenticated the report under
/// (`report_scope`), the run's identity and the authenticated peer. Only
/// `report_key` and the outcome fields come from the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerReportParams {
    pub execution_id: String,
    /// The run the host authenticated the report under.
    pub report_scope: String,
    /// The caller's key for the invocation, the same from every writer that
    /// may report it. One report is kept per scope and key.
    pub report_key: String,
    pub command: String,
    pub subcommand: Option<String>,
    pub tool_name: Option<String>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub role: String,
    pub status: AuditEventStatus,
    pub exit_code: i32,
    pub duration_ms: i64,
    pub working_directory: String,
    pub arguments_json: Option<String>,
    pub error_message: Option<String>,
    /// The host that stored the report, and its own pid.
    pub host: Option<String>,
    pub pid: u32,
    /// The authenticated caller's pid.
    pub peer_pid: Option<u32>,
    pub workspace_id: Option<String>,
    pub task_id: Option<String>,
    pub job_run_id: Option<String>,
    pub activity_id: Option<String>,
}

/// Whether storing a caller report added it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerReportStored {
    /// The report is new and is now stored.
    Stored,
    /// A report under the same scope and key was already stored; nothing
    /// changed.
    AlreadyStored,
}

/// One stored caller report and when the host stored it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerReport {
    pub id: i64,
    pub timestamp: DateTime<Utc>,
    pub report: CallerReportParams,
}

/// Which caller reports a listing returns, newest first.
#[derive(Debug, Clone, Default)]
pub struct CallerReportFilter {
    pub since: Option<DateTime<Utc>>,
    pub tool_name: Option<String>,
    /// Keyset cursor: only reports with `id` below this value.
    pub before_id: Option<i64>,
    pub limit: usize,
}
