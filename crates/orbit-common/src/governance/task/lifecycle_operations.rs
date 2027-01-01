//! The task review and lifecycle verbs: `reconcile_review`, `review_reset`,
//! `requeue`, `block_triage`, `retry_handoff`, `reject` and `delete`.
//!
//! The two review verbs and `requeue` are operator commands on MCP and on the CLI, and
//! refuse an undeclared field, as their hand-written tools did. A managed
//! run is refused before any field check by `orbit-tools`' surface table.
//! `reconcile_review` multiplexes four actions behind `action`; on the CLI
//! each action is a subcommand of `orbit task reconcile-review` with its own
//! arguments. `reject` and `delete` have no CLI and no MCP placement.
//!
//! **Every string below is shipped contract.**

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use super::aliased_task_id;
use super::operations::{TASK_HOST_HELP, TaskOperation, TaskVerb};
use super::write_operations::WRITE_PROJECTION_PARAMS;
use crate::governance::operation::{
    CliAction, CliArgKind, CliHelp, Effect, EnumValue, ParamSpec, ParamType, RETIRED_AGENT_FIELD,
    Redaction, UnknownFields, both, cli_actions, cli_only, free_text, mcp_only, required,
};
use crate::governance::tool_schema::WORKSPACE_SELECTOR_DESCRIPTION;

/// `--host`, inherited by every reconcile-review action.
const HOST_PARAM: ParamSpec = host_param(TASK_HOST_HELP);

/// `--host` for `retry-handoff`, whose owner selector is `--owner-workspace`.
const RETRY_HANDOFF_HOST_PARAM: ParamSpec =
    host_param("Host that `--owner-workspace` names: a host name or `machine_id`");

/// The optional selector of the review verbs, which resolve an id without it.
const WORKSPACE_PARAM: ParamSpec = mcp_only(
    "workspace",
    ParamType::String,
    WORKSPACE_SELECTOR_DESCRIPTION,
    Redaction::None,
);

const RECONCILE_ACTION_VALUES: &[EnumValue] = &[
    EnumValue::plain("inspect"),
    EnumValue::plain("submit"),
    EnumValue::plain("status"),
    EnumValue::plain("accept_baseline"),
];

const RECONCILE_ID_HELP: &str = "Task in review whose foreign delivery merged";

/// `orbit task reconcile-review`'s subcommands, one per action.
const RECONCILE_CLI_ACTIONS: &[CliAction] = &[
    CliAction {
        name: "inspect",
        value: "inspect",
        cli_about: "Show whether the task's merged delivery can be reconciled, and why not",
        params: &[action_id(RECONCILE_ID_HELP)],
    },
    CliAction {
        name: "submit",
        value: "submit",
        cli_about: "Admit a reconciliation run; resubmitting the same key replays it",
        params: &[
            action_id(RECONCILE_ID_HELP),
            required(cli_only(
                "request_key",
                ParamType::String,
                flag_named("request", "REQUEST"),
                "Request key you choose; resubmitting it replays the reconciliation",
                Redaction::None,
            )),
        ],
    },
    CliAction {
        name: "status",
        value: "status",
        cli_about: "Show reconciliation outcomes, their runs and the next step",
        params: &[
            action_id("Task whose reconciliations to show"),
            cli_only(
                "reconciliation_id",
                ParamType::String,
                flag_named("reconciliation", "RECONCILIATION"),
                "Show only this reconciliation",
                Redaction::None,
            ),
        ],
    },
    CliAction {
        name: "accept-baseline",
        value: "accept_baseline",
        cli_about: "Record an audited disposition of a failure the base already had",
        params: &[
            action_id("Task the reconciliation belongs to"),
            required(cli_only(
                "reconciliation_id",
                ParamType::String,
                flag_named("reconciliation", "RECONCILIATION"),
                "Reconciliation waiting for a baseline disposition",
                Redaction::None,
            )),
            required(cli_only(
                "command",
                ParamType::String,
                CliArgKind::flag("command"),
                "Required command whose failure reproduced at the base",
                Redaction::None,
            )),
            required(cli_only(
                "remediation_commit",
                ParamType::String,
                flag_named("remediation", "REMEDIATION"),
                "Landing-branch commit after the delivery that fixes the failure",
                Redaction::None,
            )),
            required(cli_only(
                "reason",
                ParamType::String,
                CliArgKind::flag("reason"),
                "Why the baseline failure is accepted; recorded with the disposition",
                Redaction::None,
            )),
        ],
    },
];

pub(super) const RECONCILE_REVIEW: TaskOperation = TaskOperation {
    verb: TaskVerb::ReconcileReview,
    cli_path: &["reconcile-review"],
    tool_name: "orbit.task.reconcile_review",
    tool_description: "Validate and independently review the already-merged head of a recovered follower delivery (operator only). Actions and rules: the orbit skill's setup/distributed-drain-recovery.md reference.",
    cli_about: "Validate and review the merged head of a recovered follower delivery",
    cli_help: CliHelp {
        long_about: Some(
            "Validate and independently review the already-merged head of a recovered follower delivery so its task can complete from review",
        ),
        ..CliHelp::NONE
    },
    // `inspect` and `status` only read, but every action keeps the
    // read-write runtime the command always opened.
    effect: Effect::Write,
    params: &[&[
        HOST_PARAM,
        WORKSPACE_PARAM,
        required(cli_actions(
            mcp_only(
                "action",
                ParamType::Enum(RECONCILE_ACTION_VALUES),
                "inspect, submit, status, or accept_baseline.",
                Redaction::None,
            ),
            RECONCILE_CLI_ACTIONS,
        )),
        required(aliased_task_id(mcp_only(
            "id",
            ParamType::String,
            "Task ID.",
            Redaction::None,
        ))),
        mcp_only(
            "request_key",
            ParamType::String,
            "submit: Replay key.",
            Redaction::None,
        ),
        mcp_only(
            "reconciliation_id",
            ParamType::String,
            "status, accept_baseline: Reconciliation ID.",
            Redaction::None,
        ),
        // Selects an already-authorized stored command, so it is kept
        // byte-for-byte for exact evidence matching.
        mcp_only(
            "command",
            ParamType::String,
            "accept_baseline: Failing command.",
            Redaction::None,
        ),
        mcp_only(
            "remediation_commit",
            ParamType::String,
            "accept_baseline: Fix commit on landing branch.",
            Redaction::None,
        ),
        free_text(mcp_only(
            "reason",
            ParamType::String,
            "accept_baseline: Why baseline failure is accepted.",
            Redaction::None,
        )),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

pub(super) const REVIEW_RESET: TaskOperation = TaskOperation {
    verb: TaskVerb::ReviewReset,
    cli_path: &["review-reset"],
    tool_name: "orbit.task.review_reset",
    tool_description: "Record an operator decision closing the open review attempt and renewing one explicitly selected lineage budget while preserving every attempt. Requires trusted operator authority; unavailable to managed runs. Inspect the returned ledger after a lost reply before retrying.",
    cli_about: "Reset a review lineage budget with an audited operator reason",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        HOST_PARAM,
        WORKSPACE_PARAM,
        required(aliased_task_id(both(
            "id",
            ParamType::String,
            "Task ID.",
            CliArgKind::Positional,
            "Task belonging to the selected lineage",
            Redaction::None,
        ))),
        required(both(
            "lineage_key",
            ParamType::String,
            "Lineage key from refusal or manifest.",
            flag_named("lineage", "LINEAGE"),
            "Exact lineage key from the refusal or review manifest",
            Redaction::None,
        )),
        required(free_text(both(
            "reason",
            ParamType::String,
            "Audited operator reason.",
            CliArgKind::flag("reason"),
            "Explanation recorded with the operator decision",
            Redaction::None,
        ))),
        both(
            "adopt_configured_budget",
            ParamType::Switch,
            "Adopt current review limits (default retains captured).",
            CliArgKind::flag("adopt-configured-budget"),
            "Adopt the current configured budget instead of the captured budget",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

/// Requeue a blocked task onto the candidate its stopped run published, or
/// the latest candidate a claim of the task kept, or discard a stopped
/// candidate on any open task (operator only).
pub(super) const REQUEUE: TaskOperation = TaskOperation {
    verb: TaskVerb::Requeue,
    cli_path: &["requeue"],
    tool_name: "orbit.task.requeue",
    tool_description: concat!(
        "Return a blocked task to the backlog onto its published or kept candidate (operator or ",
        "eligible resident cycle), or discard a stopped candidate on any open task (operator ",
        "only). Rules: the orbit skill's tool-surface-capability-operations.md reference, row ",
        "`Blocked-task requeue`."
    ),
    cli_about: "Requeue a blocked task onto its published candidate",
    cli_help: CliHelp {
        long_about: Some(concat!(
            "Requeue a blocked task onto its published or kept candidate, or discard a stopped ",
            "candidate on any open task (operator only) and return it to backlog."
        )),
        ..CliHelp::NONE
    },
    effect: Effect::Write,
    params: &[&[
        HOST_PARAM,
        WORKSPACE_PARAM,
        required(aliased_task_id(both(
            "id",
            ParamType::String,
            "Task ID.",
            CliArgKind::Positional,
            "Task to requeue (blocked, or any open task with --discard-candidate)",
            Redaction::None,
        ))),
        required(free_text(both(
            "reason",
            ParamType::String,
            "Audited reason for the requeue (operator or resident cycle).",
            CliArgKind::flag("reason"),
            "Explanation recorded with the operator decision",
            Redaction::None,
        ))),
        both(
            "discard_candidate",
            ParamType::Switch,
            "Operator only: discard stopped candidate/PRs (any open task) and implement fresh.",
            CliArgKind::flag("discard-candidate"),
            "Operator only: discard a stopped candidate and rerun from scratch",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

/// Start recovery of a stopped delivery, from a resident cycle or an operator.
pub(super) const RESUME_DELIVERY: TaskOperation = TaskOperation {
    verb: TaskVerb::ResumeDelivery,
    cli_path: &[],
    tool_name: "orbit.task.resume_delivery",
    tool_description: concat!(
        "Start a recovery leaf for a blocked task's preserved delivery, or for a review task ",
        "whose stopped published PR conflicts with its base on the recorded head, via a cycle ",
        "with the `recover` right; the leaf may edit the candidate, targets review, and ",
        "validates per normal gates. An operator holding the override can call it without a ",
        "cycle, for a held or failed run. A resident call uses quota continuation when the exact ",
        "run has a quota hold; a standalone operator call uses source-repair admission even for ",
        "that run. Use `orbit job resume <run_id>` to continue held completion checkpoints; an ",
        "operator call to this tool requests a separate source-repair leaf. Rules: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section ",
        "`Artifact and recovery tools`."
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        WORKSPACE_PARAM,
        required(mcp_only(
            "id",
            ParamType::String,
            "task ID",
            Redaction::None,
        )),
        required(mcp_only(
            "run_id",
            ParamType::String,
            "Stopped recovery run",
            Redaction::None,
        )),
        required(free_text(mcp_only(
            "diagnosis",
            ParamType::String,
            "Cause and remaining work",
            Redaction::None,
        ))),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

/// Explicit operator or resident-cycle request for one task-pilot assessment.
pub(super) const REPILOT: TaskOperation = TaskOperation {
    verb: TaskVerb::Repilot,
    cli_path: &["repilot"],
    tool_name: "orbit.task.repilot",
    tool_description: "Request a new pilot assessment for a proposed or backlog task (operator on \
        the owner, or live resident cycle with `dispatch` in its mandate's workspace). A task \
        tagged `no-pilot` is refused unless `force` is set (`no-diff-expected` and its alias \
        `no-diff-needed` only skip the `task_pilot` routine). Rules and `full` fallback: the \
        orbit skill's tool-surface-registry-drain.md reference, section `Artifact and recovery tools`.",
    cli_about: "Explicitly request one new pilot assessment",
    cli_help: CliHelp {
        long_about: Some(
            "Request a new pilot assessment for a proposed or backlog task. Editing the description or acceptance criteria can also trigger a re-pilot. Only `no-pilot` requires --force. The `task_pilot` routine skips `no-diff-expected` and its alias `no-diff-needed`.",
        ),
        ..CliHelp::NONE
    },
    effect: Effect::Write,
    params: &[&[
        HOST_PARAM,
        WORKSPACE_PARAM,
        required(aliased_task_id(both(
            "id",
            ParamType::String,
            "Task ID.",
            CliArgKind::Positional,
            "Task to assess again",
            Redaction::None,
        ))),
        both(
            "full",
            ParamType::Switch,
            "Force full assessment.",
            CliArgKind::flag("full"),
            "Run a full assessment instead of re-checking the held one",
            Redaction::None,
        ),
        both(
            "force",
            ParamType::Switch,
            "Pilot a task tagged no-pilot (or, in routine runs, no-diff-expected/no-diff-needed).",
            CliArgKind::flag("force"),
            "Pilot a task tagged no-pilot (or, in routine runs, no-diff-expected/no-diff-needed)",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

const BLOCK_TRIAGE_SUBJECT_VALUES: &[EnumValue] = &[EnumValue::plain("pilot_warning")];

const BLOCK_TRIAGE_ACTION_VALUES: &[EnumValue] = &[
    EnumValue::plain("candidates"),
    EnumValue::plain("propose"),
    EnumValue::plain("report"),
];

/// Read the pilot warning holds awaiting triage, or record one triage
/// decision on one: the agent surface of the pilot-warning escalation triage.
/// The tool keeps its name; blocked tasks are decided by final recovery.
pub(super) const BLOCK_TRIAGE: TaskOperation = TaskOperation {
    verb: TaskVerb::BlockTriage,
    cli_path: &[],
    tool_name: "orbit.task.block_triage",
    tool_description: "Triage proposed tasks a task-pilot warning holds. `candidates` lists held tasks; `propose` opens an operator decision; `report` records a human action. Policy and the proof recipe: the orbit skill's references/tool-surface-pilot.md, section `Pilot-warning triage`.",
    cli_about: "",
    cli_help: CliHelp::NONE,
    // `candidates` only reads, but the decisions write.
    effect: Effect::Write,
    params: &[&[
        WORKSPACE_PARAM,
        required(mcp_only(
            "action",
            ParamType::Enum(BLOCK_TRIAGE_ACTION_VALUES),
            "candidates, propose, or report.",
            Redaction::None,
        )),
        mcp_only(
            "subject",
            ParamType::Enum(BLOCK_TRIAGE_SUBJECT_VALUES),
            "Triage subject (only `pilot_warning`).",
            Redaction::None,
        ),
        aliased_task_id(mcp_only(
            "id",
            ParamType::String,
            "Held task ID (propose, report).",
            Redaction::None,
        )),
        free_text(mcp_only(
            "summary",
            ParamType::String,
            "Decision summary in 1-2 sentences (propose, report).",
            Redaction::None,
        )),
        free_text(mcp_only(
            "reason",
            ParamType::String,
            "Human-only action needed (report).",
            Redaction::None,
        )),
        mcp_only(
            "options",
            ParamType::Array,
            "propose: 2-3 {summary, consequence, rewrite?, action?}; each option needs a rewrite, an action or both. rewrite: {description?, acceptance_criteria?} with at least one field, each the field's complete new value. action: a tagged object such as {kind: requeue}; kind is requeue, re_pilot, change_crew, split, reject or archive. change_crew adds crew; split adds title, description and acceptance_criteria; reject and archive take no rewrite.",
            Redaction::None,
        ),
        mcp_only(
            "recommended",
            ParamType::Integer,
            "1-based recommended index (propose).",
            Redaction::None,
        ),
        mcp_only(
            "source_revision",
            ParamType::String,
            "Inspected commit or null; pair with `observed_*`.",
            Redaction::None,
        ),
        mcp_only(
            "observed_revision",
            ParamType::String,
            "Inspection `git rev-parse HEAD`.",
            Redaction::None,
        ),
        mcp_only(
            "observed_tree",
            ParamType::String,
            "Inspection `git rev-parse 'HEAD^{tree}'`.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[RETIRED_AGENT_FIELD],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

/// The task a lifecycle tool acts on.
const TASK_ID_PARAM: ParamSpec = required(aliased_task_id(mcp_only(
    "id",
    ParamType::String,
    "task ID",
    Redaction::None,
)));

// Task rejection is a human/operator decision: CLI and dashboard only.
pub(super) const REJECT: TaskOperation = TaskOperation {
    verb: TaskVerb::Reject,
    cli_path: &[],
    tool_name: "orbit.task.reject",
    tool_description: "Reject an Orbit task and return the updated task JSON",
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[
        &[
            TASK_ID_PARAM,
            required(free_text(mcp_only(
                "note",
                ParamType::String,
                "Required rejection note",
                Redaction::None,
            ))),
            free_text(mcp_only(
                "comment",
                ParamType::String,
                "Optional task comment to append",
                Redaction::None,
            )),
        ],
        WRITE_PROJECTION_PARAMS,
    ],
    at_least_one_of: &[],
    retired_fields: &[RETIRED_AGENT_FIELD],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Task,
};

pub(super) const DELETE: TaskOperation = TaskOperation {
    verb: TaskVerb::Delete,
    cli_path: &[],
    tool_name: "orbit.task.delete",
    tool_description: "Permanently delete an Orbit task and return confirmation JSON",
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        TASK_ID_PARAM,
        mcp_only(
            "force",
            ParamType::Boolean,
            "When true, allow permanent deletion outside proposed or rejected status",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Task,
};

/// Statuses a claim recovery may choose; the owner narrows them to what the
/// task lifecycle allows from the task's current status.
const RECOVER_STATUS_VALUES: &[EnumValue] = &[
    EnumValue::plain("blocked"),
    EnumValue::plain("backlog"),
    EnumValue::plain("review"),
    EnumValue::plain("done"),
    EnumValue::plain("archived"),
    EnumValue::plain("rejected"),
    EnumValue::plain("someday"),
];

/// Recover a follower claim to a lifecycle-valid status, fencing its attempt.
pub(super) const RECOVER_CLAIM: TaskOperation = TaskOperation {
    verb: TaskVerb::RecoverClaim,
    cli_path: &["recover-claim"],
    tool_name: "orbit.task.recover_claim",
    tool_description: "Recover a live execution claim on its owner workspace to a lifecycle-valid status (operator only). Replay and rules: the orbit skill's setup/distributed-drain-recovery.md reference.",
    cli_about: "Recover a live claim to a lifecycle-valid status with an audited reason",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        HOST_PARAM,
        WORKSPACE_PARAM,
        required(both(
            "claim_id",
            ParamType::String,
            "Claim ID.",
            CliArgKind::Positional,
            "Claim to recover",
            Redaction::None,
        )),
        required(both(
            "expected_phase",
            ParamType::String,
            "Observed claim phase.",
            flag_named("phase", "PHASE"),
            "Expected claim phase you observed",
            Redaction::None,
        )),
        required(both(
            "status",
            ParamType::Enum(RECOVER_STATUS_VALUES),
            "Lifecycle-valid target (done needs completion evidence).",
            flag_named("status", "STATUS"),
            "Lifecycle-valid status to move the task to",
            Redaction::None,
        )),
        required(free_text(both(
            "reason",
            ParamType::String,
            "Audited operator reason.",
            flag_named("reason", "REASON"),
            "Operator reason recorded with the recovery",
            Redaction::None,
        ))),
        required(both(
            "request_key",
            ParamType::String,
            "Durable replay key.",
            flag_named("request", "KEY"),
            "Durable replay key; reuse after a lost reply",
            Redaction::None,
        )),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

/// Revoke a handoff's completion authority.
pub(super) const REVOKE_HANDOFF: TaskOperation = TaskOperation {
    verb: TaskVerb::RevokeHandoff,
    cli_path: &["revoke-handoff"],
    tool_name: "orbit.task.revoke_handoff",
    tool_description: "Revoke a handoff's completion authority on its owner workspace, keeping the task in review (operator only). Rules: the orbit skill's setup/distributed-drain-recovery.md reference.",
    cli_about: "Revoke a handoff's completion authority with an audited reason",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        HOST_PARAM,
        WORKSPACE_PARAM,
        required(both(
            "handoff_id",
            ParamType::String,
            "Accepted handoff ID.",
            CliArgKind::Positional,
            "Accepted handoff identity",
            Redaction::None,
        )),
        required(both(
            "expected_candidate_commit",
            ParamType::String,
            "Expected candidate commit.",
            flag_named("candidate", "COMMIT"),
            "Expected accepted candidate commit",
            Redaction::None,
        )),
        required(both(
            "expected_base_commit",
            ParamType::String,
            "Expected base commit.",
            flag_named("base", "COMMIT"),
            "Expected accepted base commit",
            Redaction::None,
        )),
        required(free_text(both(
            "reason",
            ParamType::String,
            "Audited operator reason.",
            flag_named("reason", "REASON"),
            "Operator reason recorded with the revocation",
            Redaction::None,
        ))),
        required(both(
            "request_key",
            ParamType::String,
            "Durable replay key.",
            flag_named("request", "KEY"),
            "Durable replay key; reuse after a lost reply",
            Redaction::None,
        )),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

/// Retry an existing authorized handoff, preserving its immutable foreign binding.
pub(super) const RETRY_HANDOFF: TaskOperation = TaskOperation {
    verb: TaskVerb::RetryHandoff,
    cli_path: &["retry-handoff"],
    tool_name: "orbit.task.retry_handoff",
    tool_description: concat!(
        "Retry a stopped or uncertain authorized handoff on its explicit owner workspace ",
        "(operator only). Replay and rules: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Artifact and recovery tools`.",
    ),
    cli_about: "Retry a stopped authorized handoff through normal owner landing",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        RETRY_HANDOFF_HOST_PARAM,
        required(cli_only(
            "owner_workspace",
            ParamType::String,
            flag_named("owner-workspace", "WORKSPACE"),
            "Owner ID/path, host-listed name, or `<machine_id>/<ws_id>`",
            Redaction::None,
        )),
        required(mcp_only(
            "workspace",
            ParamType::String,
            WORKSPACE_SELECTOR_DESCRIPTION,
            Redaction::None,
        )),
        required(both(
            "handoff_id",
            ParamType::String,
            "Accepted handoff ID.",
            CliArgKind::Positional,
            "Accepted handoff identity",
            Redaction::None,
        )),
        required(both(
            "expected_candidate_commit",
            ParamType::String,
            "Expected candidate commit.",
            flag_named("candidate", "COMMIT"),
            "Expected accepted candidate commit",
            Redaction::None,
        )),
        required(both(
            "expected_base_commit",
            ParamType::String,
            "Expected base commit.",
            flag_named("base", "COMMIT"),
            "Expected accepted base commit",
            Redaction::None,
        )),
        required(both(
            "expected_latest_attempt",
            ParamType::Integer,
            "Expected latest attempt.",
            flag_named("attempt", "NUMBER"),
            "Expected latest landing attempt number",
            Redaction::None,
        )),
        required(both(
            "expected_latest_state",
            ParamType::Enum(&[EnumValue::plain("stopped"), EnumValue::plain("dispatched")]),
            "stopped, or dispatched with unresolved intent.",
            flag_named("state", "STATE"),
            "Expected latest state of the handoff",
            Redaction::None,
        )),
        required(free_text(both(
            "reason",
            ParamType::String,
            "Audited operator reason.",
            flag_named("reason", "REASON"),
            "Operator reason recorded with the retry",
            Redaction::None,
        ))),
        required(both(
            "request_key",
            ParamType::String,
            "Durable replay key.",
            flag_named("request", "KEY"),
            "Durable replay key; reuse after a lost reply",
            Redaction::None,
        )),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const fn host_param(help: &'static str) -> ParamSpec {
    cli_only(
        "host",
        ParamType::String,
        CliArgKind::Flag {
            long: "host",
            delimiter: None,
            aliases: &[],
            visible_aliases: &[],
            value_name: Some("HOST"),
            multiple: false,
        },
        help,
        Redaction::None,
    )
}

const fn flag_named(long: &'static str, value_name: &'static str) -> CliArgKind {
    CliArgKind::Flag {
        long,
        delimiter: None,
        aliases: &[],
        visible_aliases: &[],
        value_name: Some(value_name),
        multiple: false,
    }
}

/// An action's task id positional.
const fn action_id(help: &'static str) -> ParamSpec {
    required(cli_only(
        "id",
        ParamType::String,
        CliArgKind::Positional,
        help,
        Redaction::None,
    ))
}
