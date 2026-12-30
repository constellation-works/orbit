//! Resident orchestrator mandates: the authority grant and the mandate reads.
//!
//! `orbit.resident.grant` is governed. Who the caller is decides what it
//! does, in core and never from input: an operator's widening applies at
//! once; anyone else's widening writes nothing to the authority and raises
//! one `resident_authority` decision request quoting the relayed words
//! verbatim, which only a human answer applies. Narrowing (removing a right,
//! dropping a workspace, shortening the deadline) is open to any caller that
//! can write the assignment task. Show and list are reads. Relay carries a
//! human's words to a resident verbatim and can never change its authority;
//! control pauses, resumes, stops, wakes, takes over or releases it, which
//! only ever narrows or restores firing under the existing authority.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use crate::governance::operation::{
    CliArgKind, CliHelp, Effect, EnumValue, NounSpec, OperationSpec, ParamSpec, ParamType,
    Redaction, ToolOnlyRegistration, UnknownFields, both, free_text, mcp_only, operation_registry,
    required,
};

/// The resident noun's shared declaration.
pub const RESIDENT: NounSpec<ResidentVerb> = NounSpec {
    cli_name: "resident",
    tool_prefix: "orbit.resident",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "Grant, relay to, control and inspect resident orchestrator mandates",
    audit_target_type: "task",
    audit_target_param: "task_id",
    cli_groups: &[],
    operations: RESIDENT_OPERATIONS,
};

pub(crate) const RIGHTS: &[EnumValue] = &[
    EnumValue::plain("dispatch"),
    EnumValue::plain("promote"),
    EnumValue::plain("merge"),
    EnumValue::plain("plugin_upgrade"),
    EnumValue::plain("refresh"),
    EnumValue::plain("recover"),
    EnumValue::plain("promote_held"),
    EnumValue::plain("answer_triage"),
    EnumValue::plain("jobs"),
    EnumValue::plain("config"),
    EnumValue::plain("auto_task"),
    EnumValue::plain("accept_shortfall"),
    EnumValue::plain("archive_superseded"),
];

const ATTRIBUTION: &[ParamSpec] = &[mcp_only(
    "orchestrator",
    ParamType::String,
    "Orchestrator crew for this unmanaged session. Defaults to the session's configured orchestrator. Attribution only: it is recorded on a grant request as the relaying session and never grants authority.",
    Redaction::None,
)];

const TASK_ID: ParamSpec = required(both(
    "task_id",
    ParamType::String,
    "The mandate's assignment task: a task tagged `resident` carrying a resident/mandate.json artifact.",
    CliArgKind::Positional,
    "The mandate's assignment task",
    Redaction::None,
));

/// `show` accepts a mandate task or a configured standing seat name.
const SHOW_TARGET: ParamSpec = required(both(
    "task_id",
    ParamType::String,
    "A mandate assignment task, or a configured standing seat name. A seat with no live mandate returns that empty-seat state (between_shifts, paused, stopped or fill_failed) and a null task_id.",
    CliArgKind::Positional,
    "Mandate task or configured seat name",
    Redaction::None,
));

/// `pause` and `resume` accept a seat name; the other actions need a mandate.
const CONTROL_TARGET: ParamSpec = required(both(
    "task_id",
    ParamType::String,
    "A mandate assignment task. Pause and resume also accept a configured standing seat name; stop, wake, takeover and release need the mandate task.",
    CliArgKind::Positional,
    "Mandate task, or a seat name for pause and resume",
    Redaction::None,
));

const GRANT_PARAMS: &[ParamSpec] = &[
    TASK_ID,
    both(
        "add",
        ParamType::EnumList(RIGHTS),
        "Rights to add.",
        CliArgKind::flag("add"),
        "Right to add (repeatable)",
        Redaction::None,
    ),
    both(
        "workspaces",
        ParamType::StringList,
        "Workspaces to add to the authority's scope; each must be one the mandate lists. Widening.",
        CliArgKind::flag("add-workspace"),
        "Workspace to add to the authority scope, repeatable",
        Redaction::None,
    ),
    both(
        "remove",
        ParamType::EnumList(RIGHTS),
        "Rights to remove. Narrowing: open to any caller that can write the assignment.",
        CliArgKind::flag("remove"),
        "Right to remove (repeatable)",
        Redaction::None,
    ),
    both(
        "drop_workspaces",
        ParamType::StringList,
        "Workspaces to drop from the authority's scope. Narrowing.",
        CliArgKind::flag("drop-workspace"),
        "Workspace to drop from the scope, repeatable",
        Redaction::None,
    ),
    both(
        "deadline",
        ParamType::String,
        "A new RFC 3339 mandate deadline, earlier than the current one (or the first one). Narrowing: it rewrites the mandate's deadline. A later deadline is an ordinary mandate edit.",
        CliArgKind::flag("deadline"),
        "Shorten the mandate deadline to this RFC 3339 instant",
        Redaction::None,
    ),
    free_text(both(
        "quote",
        ParamType::String,
        "The human's words authorizing a widening, verbatim (at most 2000 characters). Required when a caller without operator authority asks to widen: the grant request carries it to the human unchanged.",
        CliArgKind::flag("quote"),
        "The human's words authorizing the widening, verbatim",
        Redaction::None,
    )),
];

const GRANT: OperationSpec<ResidentVerb> = OperationSpec {
    verb: ResidentVerb::Grant,
    cli_path: &["grant"],
    tool_name: "orbit.resident.grant",
    tool_description: "Change a resident mandate's rights and covered workspaces. Narrowing applies immediately. Widening requires human approval. See the Orbit skill's `references/tool-surface-registry.md` under Resident tools.",
    cli_about: "Widen or narrow a resident mandate's authority",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[GRANT_PARAMS, ATTRIBUTION],
    at_least_one_of: &["add", "workspaces", "remove", "drop_workspaces", "deadline"],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const SHOW: OperationSpec<ResidentVerb> = OperationSpec {
    verb: ResidentVerb::Show,
    cli_path: &["show"],
    tool_name: "orbit.resident.show",
    tool_description: concat!(
        "Show one mandate task or configured seat with authority, checkpoint and state. ",
        "An empty seat reports between_shifts, paused, stopped or fill_failed with task_id null. ",
        "A live mandate is returned with its task_id and seat_status, which may be fill_failed ",
        "while its opening is unfinished. Read-only.",
    ),
    cli_about: "Show a resident mandate or standing seat, with its authority and state",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[&[SHOW_TARGET], ATTRIBUTION],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const LIST_PARAMS: &[ParamSpec] = &[both(
    "include_ended",
    ParamType::Switch,
    "Include mandates whose assignment is done, archived or rejected.",
    CliArgKind::flag("all"),
    "Include ended mandates",
    Redaction::None,
)];

const LIST: OperationSpec<ResidentVerb> = OperationSpec {
    verb: ResidentVerb::List,
    cli_path: &["list"],
    tool_name: "orbit.resident.list",
    tool_description: concat!(
        "List resident mandate tasks and configured standing seats. Rows include ",
        "state, seat, goal, deadline, effective rights, workspaces, authority revision ",
        "and open grant count. Empty seats report between_shifts, paused, stopped or ",
        "fill_failed. Pass include_ended for ended mandates. Read-only.",
    ),
    cli_about: "List resident mandates and standing seats",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[LIST_PARAMS, ATTRIBUTION],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CHECKPOINT_PARAMS: &[ParamSpec] = &[
    TASK_ID,
    required(both(
        "record",
        ParamType::Object,
        "Complete resident.checkpoint v1 JSON object (kind, schema=1, mandate, cycle, run_id, crew, recovery_of, wake, authority, actions, decisions, requests, notes, next_wake, continuity, outcome, probe). At most 64 KiB, 50 actions, 20 decisions and 600 note characters, where notes describe only this cycle's delta. Action keys are resident:<mandate>:<cycle>:<positive integer>.",
        CliArgKind::flag("record"),
        "Complete resident.checkpoint v1 JSON object",
        Redaction::None,
    )),
];

const METRICS_PARAMS: &[ParamSpec] = &[
    both(
        "mandate",
        ParamType::String,
        "One mandate's assignment task. Without it, every resident mandate in the workspace is reported, with workspace totals.",
        CliArgKind::flag("mandate"),
        "Report only this mandate's assignment task",
        Redaction::None,
    ),
    both(
        "since",
        ParamType::String,
        "Window start: a span such as 7d, 24h or 2w, or an RFC 3339 instant. Defaults to 30d.",
        CliArgKind::flag("since"),
        "Window: a span (7d, 24h, 2w) or an RFC 3339 instant (default 30d)",
        Redaction::None,
    ),
    both(
        "baseline",
        ParamType::String,
        "An interactive orchestration assignment task for computing the same measures. Measures that cannot be derived from its history report not_derivable, never zero. Tasks in other workspaces are read via their owner; unreachable ones are listed in references.unreachable.",
        CliArgKind::flag("baseline"),
        "Compute the same measures for this interactive assignment task",
        Redaction::None,
    ),
];

const METRICS: OperationSpec<ResidentVerb> = OperationSpec {
    verb: ResidentVerb::Metrics,
    cli_path: &["metrics"],
    tool_name: "orbit.resident.metrics",
    tool_description: concat!(
        "Report resident widening measures over a window (interventions, escalation load, ",
        "reversals, crash-recovery cost, and cycle token usage and priced cost). Read-only. ",
        "Measure definitions: the orbit skill's tool-surface-registry.md reference, ",
        "section `Resident tools`."
    ),
    cli_about: "Report resident interventions, escalation load, reversals, recovery and usage",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[METRICS_PARAMS, ATTRIBUTION],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CHECKPOINT: OperationSpec<ResidentVerb> = OperationSpec {
    verb: ResidentVerb::Checkpoint,
    cli_path: &["checkpoint"],
    tool_name: "orbit.resident.checkpoint",
    tool_description: concat!(
        "Append one validated resident.checkpoint v1 JSON comment to the mandate's ",
        "assignment task. Rules, cycle checks and output: the orbit skill's ",
        "resident-cycle-checkpoint.md reference, section `Checkpoint`.",
    ),
    cli_about: "Append the live cycle's structured checkpoint",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[CHECKPOINT_PARAMS, ATTRIBUTION],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const DIGEST: OperationSpec<ResidentVerb> = OperationSpec {
    verb: ResidentVerb::Digest,
    cli_path: &["digest"],
    tool_name: "orbit.resident.digest",
    tool_description: "Read the manager digest in the bound workspace (default window: 14d). \
        Read-only. Included sections: the orbit skill's manager-oversight.md reference, \
        section `Read checkpoints and the digest`.",
    cli_about: "Show resident state, escalations, vetoes and metrics",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[
        &[both(
            "since",
            ParamType::String,
            "Window start as a span (7d, 24h, 2w) or RFC 3339 instant; defaults to 14d.",
            CliArgKind::flag("since"),
            "Window start (default: 14d)",
            Redaction::None,
        )],
        ATTRIBUTION,
    ],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const RELAY_PARAMS: &[ParamSpec] = &[
    TASK_ID,
    // Not free text: the quote must arrive unchanged, so core refuses text
    // that would need redaction instead of rewriting it.
    required(both(
        "quote",
        ParamType::RawString,
        "The human's words, verbatim (1-4000 characters). They reach the resident unchanged as a resident.answer comment; text that would need redaction (a secret or home path) is refused, never rewritten.",
        CliArgKind::flag("quote"),
        "The human's words, verbatim",
        Redaction::None,
    )),
    required(both(
        "source",
        ParamType::Object,
        "Where the words came from: {human, via, session?, said_at}. human names who said it, via the channel (chat, email, call), session the conversation it came from, said_at an RFC 3339 instant. No other fields.",
        CliArgKind::flag("source"),
        "Provenance JSON: {\"human\", \"via\", \"session\"?, \"said_at\"}",
        Redaction::None,
    )),
    both(
        "request_id",
        ParamType::String,
        "The resident request or decision request this answers. A relayed answer is a direction: the human still answers the decision request itself.",
        CliArgKind::flag("request-id"),
        "Resident request or decision request this answers",
        Redaction::None,
    ),
    both(
        "reverses",
        ParamType::String,
        "The resident decision id this direction reverses.",
        CliArgKind::flag("reverses"),
        "Resident decision id this direction reverses",
        Redaction::None,
    ),
];

const RELAY: OperationSpec<ResidentVerb> = OperationSpec {
    verb: ResidentVerb::Relay,
    cli_path: &["relay"],
    tool_name: "orbit.resident.relay",
    tool_description: concat!(
        "Relay a human's direction or answer verbatim to a resident mandate and wake it. ",
        "Provenance, refusals and output shape: the orbit skill's ",
        "manager-cadence-relays.md reference, section `Relay directions verbatim`.",
    ),
    cli_about: "Relay a human's words to a resident, verbatim",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[RELAY_PARAMS, ATTRIBUTION],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

pub(crate) const CONTROL_ACTIONS: &[EnumValue] = &[
    EnumValue::plain("pause"),
    EnumValue::plain("resume"),
    EnumValue::plain("stop"),
    EnumValue::plain("wake"),
    EnumValue::plain("takeover"),
    EnumValue::plain("release"),
];

const CONTROL_PARAMS: &[ParamSpec] = &[
    CONTROL_TARGET,
    required(both(
        "action",
        ParamType::Enum(CONTROL_ACTIONS),
        "Mandate or seat control action (state rules: Orbit skill `references/manager-oversight.md`).",
        CliArgKind::Positional,
        "What to do",
        Redaction::None,
    )),
    required(free_text(both(
        "reason",
        ParamType::String,
        "Why. On a mandate, recorded in the assignment's history with the caller. When pause or resume names a seat and moves no live mandate, stored on the seat with the caller; the reply includes seat and the live task_id, or null when the seat is empty.",
        CliArgKind::flag("reason"),
        "Why; an empty-seat pause or resume stores this on the seat",
        Redaction::None,
    ))),
    both(
        "status_request",
        ParamType::Switch,
        "With wake: the cycle writes a checkpoint even when it has nothing else to do.",
        CliArgKind::flag("status-request"),
        "With wake: the cycle checkpoints even when idle",
        Redaction::None,
    ),
    both(
        "by_session",
        ParamType::String,
        "The session taking over or acting, recorded with the action.",
        CliArgKind::flag("by-session"),
        "Session taking over or acting",
        Redaction::None,
    ),
];

const CONTROL: OperationSpec<ResidentVerb> = OperationSpec {
    verb: ResidentVerb::Control,
    cli_path: &["control"],
    tool_name: "orbit.resident.control",
    tool_description: concat!(
        "Control a mandate: pause, resume, stop, wake, takeover or release. Pause and ",
        "resume also accept configured seat names. Empty-seat pause or resume saves ",
        "its reason on the seat and returns seat with task_id null. State rules: ",
        "installed Orbit skill `references/manager-oversight.md`.",
    ),
    cli_about: "Pause or resume a mandate or seat; stop, wake, take over or release a mandate",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[CONTROL_PARAMS, ATTRIBUTION],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

operation_registry! {
    noun: RESIDENT;
    /// The resident mandate verbs.
    pub enum ResidentVerb;
    /// Resident operations in surface order.
    pub const RESIDENT_OPERATIONS;
    {
        /// Widen or narrow a mandate's authority.
        Grant => GRANT,
        /// Relay a human's direction or answer to a resident, verbatim.
        Relay => RELAY,
        /// Pause, resume, stop, wake, take over or release a resident.
        Control => CONTROL,
        /// Append the live cycle's structured checkpoint.
        Checkpoint => CHECKPOINT,
        /// One mandate with its authority, grant history and state.
        Show => SHOW,
        /// Every mandate in the workspace.
        List => LIST,
        /// The four widening measures, per mandate and across mandates.
        Metrics => METRICS,
        /// The manager's resident state, escalations, vetoes and costly pains.
        Digest => DIGEST,
    }
}
