//! The task operation registry — every task tool, declared once.
//!
//! The read verbs (`list`, `eligible`, `show`, `lint`) are declared here, the
//! write verbs (`add`, `update`) in `write_operations.rs`, the artifact and
//! lock verbs in `nested_operations.rs`, and the review and lifecycle verbs
//! in `lifecycle_operations.rs`. Every task tool is declared; the CLI's
//! `orbit task` mixes them with subcommands that have no tool.
//!
//! The CLI and MCP shapes of a verb may differ. `show` takes `--host`, which
//! the CLI resolves before any runtime opens, and `list` takes the CLI-only
//! `--all`, `--ops` and `--full`. MCP-only parameters (bounded views,
//! snapshots, projections) have no binding. Where `--help` lists flags in an
//! order the MCP schema does not, [`CliHelp::flag_order`] keeps both.
//!
//! **Every string below is shipped contract.** Tool names and parameter names
//! are the MCP wire; CLI flag spellings and help text are the argv surface.

use orbit_types::task::TASK_SHOW_DELIVERY_FIELD;
use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};
use serde_json::{Map, Value};

use super::lifecycle_operations::{
    BLOCK_TRIAGE, DELETE, RECONCILE_REVIEW, RECOVER_CLAIM, REJECT, REPILOT, REQUEUE,
    RESUME_DELIVERY, RETRY_HANDOFF, REVIEW_RESET, REVOKE_HANDOFF,
};
use super::nested_operations::{
    ARTIFACT_GET, ARTIFACT_PUT, LOCKS_LIST, LOCKS_RELEASE, LOCKS_RESERVE,
};
use super::write_operations::{ADD, UPDATE};
use crate::OrbitError;
use crate::governance::operation::{
    CliArgKind, CliBinding, CliGroup, CliHelp, Description, Effect, EnumValue, NounSpec,
    OperationSpec, ParamSpec, ParamType, RETIRED_AGENT_FIELD, Redaction, RetiredField,
    ToolOnlyRegistration, UnknownFields, aliased, both, cli_only, defaulted, mcp_only,
    operation_registry, preserve_empty,
};
use crate::protocol::tool_input::required_string;

/// The task noun.
pub const TASK: NounSpec<TaskVerb> = NounSpec {
    cli_name: "task",
    tool_prefix: "orbit.task",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "Create, update, and manage tasks",
    audit_target_type: "task",
    audit_target_param: "id",
    cli_groups: &[
        CliGroup {
            name: "artifact",
            cli_about: "Manage task artifact files",
            params: &[cli_only(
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
                TASK_HOST_HELP,
                Redaction::None,
            )],
        },
        CliGroup {
            name: "locks",
            cli_about: "Inspect, reserve, and release task file locks",
            params: &[],
        },
    ],
    operations: TASK_OPERATIONS,
};

/// `TaskType` as the CLI offers it.
pub const TASK_TYPE_VALUES: &[EnumValue] = &[
    EnumValue::plain("feature"),
    EnumValue::helped(
        "bug",
        "An attributable defect; lineage is recorded through typed task relations",
    ),
    EnumValue::plain("refactor"),
    EnumValue::plain("chore"),
];

/// `TaskOrigin` as the CLI offers it.
pub const TASK_ORIGIN_VALUES: &[EnumValue] = &[
    EnumValue::helped("operator_request", "A human operator asked for the work"),
    EnumValue::helped(
        "orchestrator_initiative",
        "An orchestrator decided the work was needed on its own",
    ),
    EnumValue::helped(
        "automation",
        "Filed by automation: an auto-task, routine, sweep or other system filer",
    ),
];

/// `TaskPriority` as the CLI offers it.
pub const TASK_PRIORITY_VALUES: &[EnumValue] = &[
    EnumValue::plain("low"),
    EnumValue::plain("medium"),
    EnumValue::plain("high"),
    EnumValue::plain("critical"),
];

/// The assessable `TaskComplexity` values, as the CLI offers them.
pub const TASK_COMPLEXITY_VALUES: &[EnumValue] = &[
    EnumValue::plain("low"),
    EnumValue::plain("medium"),
    EnumValue::plain("hard"),
    EnumValue::helped(
        "xhard",
        "Reserved top tier for the most capable (and most expensive) crews",
    ),
];

/// `TaskStatus` as the CLI offers it.
pub const TASK_STATUS_VALUES: &[EnumValue] = &[
    EnumValue::helped(
        "proposed",
        "Awaiting human approval before entering the backlog",
    ),
    EnumValue::helped("backlog", "Approved and queued for work; not yet started"),
    EnumValue {
        name: "in-progress",
        help: Some("Actively being worked on"),
        aliases: &["in_progress"],
        wire_name: None,
    },
    EnumValue::helped("review", "Implementation complete; awaiting review/merge"),
    EnumValue::helped("done", "Accepted and closed (terminal)"),
    EnumValue::helped(
        "blocked",
        "Temporarily paused (waiting on a dependency or decision)",
    ),
    EnumValue::helped("archived", "Soft-deleted (terminal)"),
    EnumValue::helped("rejected", "Declined"),
    EnumValue::helped("someday", "Future-scoped — wanted but not yet actionable"),
];

/// The statuses a task can be eligible from: work nobody has taken yet.
pub(crate) const ELIGIBLE_STATUS_VALUES: &[EnumValue] =
    &[EnumValue::plain("backlog"), EnumValue::plain("proposed")];

/// `--help` for the `--host` flag every id-routed task command takes.
pub const TASK_HOST_HELP: &str = "Host that `--workspace` names: a host name or `machine_id`";

/// The `view: "bounded"` selector of `orbit.task.show`.
const BOUNDED_VIEW_PARAM: ParamSpec = mcp_only(
    "view",
    ParamType::String,
    "Requires `workspace`, rejects `fields`, `field`, `run_id`, `snapshot`. The only accepted value is `bounded`.",
    Redaction::None,
);

/// The route for a text filter `orbit.task.list` does not take: `query` and its
/// `q` shorthand are the `orbit.search` names.
const LIST_TEXT_SEARCH_HINT: &str = concat!(
    "use `view: \"bounded\"` with `workspace` and `search` for key or title filtering, ",
    "or `orbit.search` with `query` for full-text search",
);

const LIST: TaskOperation = TaskOperation {
    verb: TaskVerb::List,
    cli_path: &["list"],
    tool_name: "orbit.task.list",
    tool_description: "List tasks as {tasks, total, truncated}; rules: installed Orbit skill `references/task-fields-projections.md`.",
    cli_about: "List tasks with optional filters",
    cli_help: CliHelp {
        long_about: None,
        after_help: Some(
            "Status meanings, lifecycle and listing-order rules: installed Orbit skill `references/task-fields-projections.md`.\n\nExamples:\n  orbit task list\n  orbit task list --limit 100\n  orbit task list --status backlog\n  orbit task list --status in-progress,review\n  orbit task list --type feature\n  orbit task list --origin operator_request\n  orbit task list --priority high\n  orbit task list --parent T12345678-123456\n  orbit task list --ref jira:ENG-1234\n  orbit task list --has-ref jira\n  orbit task list --tag perf --tag bench\n  orbit task list --path src/auth/login.rs\n  orbit task list --json",
        ),
        flag_order: &[
            "status",
            "scheduled",
            "not_before_from",
            "not_before_until",
            "all",
            "limit",
            "priority",
            "type",
            "origin",
            "parent_id",
            "job_run_id",
            "tag",
            "external_ref",
            "has_ref",
            "ready",
            "runs_on",
            "path",
            "ops",
            "full",
        ],
        constraints: &[],
    },
    effect: Effect::Read,
    params: &[&[
        both(
            "status",
            ParamType::EnumList(TASK_STATUS_VALUES),
            "Statuses.",
            CliArgKind::Flag {
                long: "status",
                delimiter: Some(','),
                aliases: &[],
                visible_aliases: &[],
                value_name: None,
                multiple: false,
            },
            "Filter by one or more statuses (comma-separated)",
            Redaction::None,
        ),
        aliased(
            both(
                "parent_id",
                ParamType::String,
                "Parent ID.",
                CliArgKind::flag("parent"),
                "Filter to subtasks belonging to a parent task",
                Redaction::None,
            ),
            &["parent", "parentId"],
        ),
        aliased(
            both(
                "type",
                ParamType::Enum(TASK_TYPE_VALUES),
                "Task type.",
                CliArgKind::Flag {
                    long: "type",
                    delimiter: None,
                    aliases: &[],
                    visible_aliases: &[],
                    value_name: Some("TASK_TYPE"),
                    multiple: false,
                },
                "Filter by task type",
                Redaction::None,
            ),
            &["task_type", "taskType"],
        ),
        both(
            "scheduled",
            ParamType::Switch,
            "Future schedules, soonest first.",
            CliArgKind::flag("scheduled"),
            "List future-scheduled tasks soonest first, proposed ones included",
            Redaction::None,
        ),
        preserve_empty(both(
            "not_before_from",
            ParamType::String,
            "Min `not_before` (RFC 3339).",
            CliArgKind::flag("not-before-from"),
            "Inclusive lower schedule bound (RFC 3339 with an offset)",
            Redaction::None,
        )),
        preserve_empty(both(
            "not_before_until",
            ParamType::String,
            "Max `not_before` (RFC 3339).",
            CliArgKind::flag("not-before-until"),
            "Latest scheduled start (RFC 3339 with an offset)",
            Redaction::None,
        )),
        both(
            "origin",
            ParamType::Enum(TASK_ORIGIN_VALUES),
            "Origin.",
            CliArgKind::flag("origin"),
            "Filter by origin; tasks without one never match",
            Redaction::None,
        ),
        both(
            "job_run_id",
            ParamType::String,
            "Job run ID.",
            CliArgKind::flag("job-run-id"),
            "Filter by job run ID",
            Redaction::None,
        ),
        aliased(
            both(
                "tag",
                ParamType::StringList,
                "All tags must match.",
                CliArgKind::Flag {
                    long: "tag",
                    delimiter: Some(','),
                    aliases: &[],
                    visible_aliases: &[],
                    value_name: Some("TAGS"),
                    multiple: false,
                },
                "Filter by tag. Repeat for AND semantics",
                Redaction::None,
            ),
            &["tags"],
        ),
        both(
            "runs_on",
            ParamType::Enum(&[
                EnumValue::helped("linux", "Linux hosts"),
                EnumValue::helped("macos", "macOS hosts"),
                EnumValue::helped("windows", "Windows hosts"),
            ]),
            "Host OS.",
            CliArgKind::flag("runs-on"),
            "Filter by host OS; unrestricted tasks match",
            Redaction::None,
        ),
        both(
            "pilot_warnings",
            ParamType::Switch,
            "Only pilot-warned proposed.",
            CliArgKind::flag("pilot-warnings"),
            "Keep proposed tasks held by pilot warning findings",
            Redaction::None,
        ),
        both(
            "ready",
            ParamType::Switch,
            "Only satisfied dependencies.",
            CliArgKind::flag("ready"),
            "Keep only tasks whose dependencies are already satisfied",
            Redaction::None,
        ),
        both(
            "path",
            ParamType::String,
            "Matching context path.",
            CliArgKind::flag("path"),
            "Filter to tasks whose `context_files` selectors apply to this path",
            Redaction::None,
        ),
        defaulted(
            both(
                "limit",
                ParamType::Integer,
                "Max tasks (default 50).",
                CliArgKind::flag("limit"),
                "Maximum tasks to return, at least 1",
                Redaction::None,
            ),
            "50",
        ),
        mcp_only(
            "fields",
            ParamType::StringList,
            "Name fields, or fetch one task with `orbit.task.show`; rows match `orbit tool run orbit.task.list`.",
            Redaction::None,
        ),
        mcp_only(
            "view",
            ParamType::String,
            "Bounded view; requires `workspace`; rejects `fields` and filters beyond status, priority, search, offset, limit. Only value: `bounded`.",
            Redaction::None,
        ),
        mcp_only(
            "offset",
            ParamType::Integer,
            "Bounded offset.",
            Redaction::None,
        ),
        mcp_only(
            "search",
            ParamType::String,
            "Bounded key/title filter.",
            Redaction::None,
        ),
        both(
            "priority",
            ParamType::Enum(TASK_PRIORITY_VALUES),
            "Priority.",
            CliArgKind::flag("priority"),
            "Filter by priority level",
            Redaction::None,
        ),
        both(
            "external_ref",
            ParamType::String,
            "External ref (`system:id`).",
            CliArgKind::flag("ref"),
            "Filter by exact external reference in `system:id` form",
            Redaction::None,
        ),
        both(
            "has_ref",
            ParamType::String,
            "Has ref in system.",
            CliArgKind::flag("has-ref"),
            "Filter by external reference system",
            Redaction::None,
        ),
        cli_only(
            "all",
            ParamType::Switch,
            CliArgKind::flag("all"),
            "Deprecated no-op; accepted and ignored",
            Redaction::None,
        ),
        cli_only(
            "ops",
            ParamType::Switch,
            CliArgKind::flag("ops"),
            "Compact JSON: id, parent_id, title, type, status, priority, complexity",
            Redaction::None,
        ),
        cli_only(
            "full",
            ParamType::Switch,
            CliArgKind::flag("full"),
            "Show all table columns in text output",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[
        RETIRED_AGENT_FIELD,
        RetiredField::unknown_field(
            "all",
            "omit `status` to list every status, or use `orbit.search` with `all: true`",
        ),
        RetiredField::unknown_field("query", LIST_TEXT_SEARCH_HINT),
        RetiredField::unknown_field("q", LIST_TEXT_SEARCH_HINT),
    ],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const ELIGIBLE: TaskOperation = TaskOperation {
    verb: TaskVerb::Eligible,
    cli_path: &["eligible"],
    tool_name: "orbit.task.eligible",
    tool_description: "List backlog and proposed tasks with no lock conflict against work in flight (read-only). Rules and fields: the orbit skill's task-fields-projections.md reference, section `Task lifecycle and listing`.",
    cli_about: "List backlog/proposed tasks you can pick up without colliding with work in flight",
    cli_help: CliHelp {
        long_about: Some(
            "List backlog/proposed tasks you can pick up without colliding with work in flight\n\nA task is eligible when its context-file lock surface overlaps no in-progress or review task's surface — the same lock test automatic dispatch applies. Nothing else is checked: not dependencies, complexity, groups or crew, and candidates are not checked against each other. Read-only: nothing is reserved, reconciled or changed.",
        ),
        after_help: Some(
            "Examples:\n  orbit task eligible\n  orbit task eligible --status proposed\n  orbit task eligible --path crates/orbit-cli\n  orbit task eligible --explain\n  orbit task eligible --json",
        ),
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Read,
    params: &[&[
        both(
            "status",
            ParamType::EnumList(ELIGIBLE_STATUS_VALUES),
            "Statuses (default: both).",
            CliArgKind::Flag {
                long: "status",
                delimiter: Some(','),
                aliases: &[],
                visible_aliases: &[],
                value_name: None,
                multiple: false,
            },
            "Candidate statuses (default: both)",
            Redaction::None,
        ),
        both(
            "path",
            ParamType::String,
            "Match `context_files` path.",
            CliArgKind::flag("path"),
            "Only candidates whose `context_files` apply to this path",
            Redaction::None,
        ),
        defaulted(
            both(
                "limit",
                ParamType::Integer,
                "Max tasks (default 50, >=1).",
                CliArgKind::flag("limit"),
                "Maximum eligible tasks to list, at least 1",
                Redaction::None,
            ),
            "50",
        ),
        both(
            "explain",
            ParamType::Switch,
            "Also return `conflicting`.",
            CliArgKind::flag("explain"),
            "Also list held-back candidates with the overlapping file and its holder",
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

const SHOW: TaskOperation = TaskOperation {
    verb: TaskVerb::Show,
    cli_path: &["show"],
    tool_name: "orbit.task.show",
    tool_description: "Fetch a task as JSON by globally unique `id`; optional `workspace` filters \
        fail-closed. Use `fields` (`field`) for projections or `field: \
        \"delivery\"` for commit/landing evidence. Projection, routing and \
        delivery details: installed Orbit skill \
        `references/task-fields-delivery.md`.",
    cli_about: "Show detailed information about a task, found by ID with an optional workspace filter",
    cli_help: CliHelp {
        long_about: Some(
            "Show a task by ID. The `Runs on` readout summarizes the task's effective OS requirement by intersecting its OS tags with the stored crew executor's `host_os`. It identifies the source of the requirement or any unresolved or conflicting constraint. This readout is derived and never stored. Without a crew, automatic routing remains undecided.",
        ),
        ..CliHelp::NONE
    },
    effect: Effect::Read,
    params: &[
        &[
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
                TASK_HOST_HELP,
                Redaction::None,
            ),
            TASK_ID_PARAM,
            mcp_only(
                "snapshot",
                ParamType::Boolean,
                "Bounded versioned snapshot; requires `workspace`, rejects `run_id`, `view`, offsets; snapshot grants no authority.",
                Redaction::None,
            ),
        ],
        &[
            ParamSpec {
                name: "fields",
                aliases: &[],
                param_type: ParamType::StringList,
                required: false,
                preserve_empty: false,
                default: None,
                redact: Redaction::None,
                mcp_description: Some(Description::Static(
                    "`delivery` alone (`field: \"delivery\"`). Ordinary: task fields; omit = task, `history` capped. `snapshot: true`: snapshot fields (`revision`, `task`); omit = envelope. Rejects `view`, claimed pagination.",
                )),
                cli: Some(CliBinding {
                    kind: CliArgKind::Flag {
                        long: "fields",
                        delimiter: Some(','),
                        aliases: &["field"],
                        visible_aliases: &[],
                        value_name: None,
                        multiple: true,
                    },
                    help: Description::Static(
                        "Print only the named fields, e.g. `--fields title,status`",
                    ),
                    required: false,
                }),
            },
            mcp_only(
                "field",
                ParamType::String,
                "Single-field alias for `fields` (e.g. `\"artifacts\"`). Rejects `view`, claimed pagination.",
                Redaction::None,
            ),
            ParamSpec {
                mcp_description: Some(Description::Computed(show_run_id_description)),
                ..mcp_only("run_id", ParamType::String, "", Redaction::None)
            },
            mcp_only(
                "workspace",
                ParamType::String,
                "Optional workspace filter by registered name, ID or path; task `id` is resolved globally by default.",
                Redaction::None,
            ),
            BOUNDED_VIEW_PARAM,
            mcp_only(
                "limit",
                ParamType::Integer,
                "Claimed/bounded page size; no projections, except `snapshot` (ignores it, noted).",
                Redaction::None,
            ),
            mcp_only(
                "comments_offset",
                ParamType::Integer,
                "Comment page offset; not with `snapshot` or projections.",
                Redaction::None,
            ),
            mcp_only(
                "history_offset",
                ParamType::Integer,
                "History page offset; not with `snapshot` or projections.",
                Redaction::None,
            ),
            mcp_only(
                "artifacts_offset",
                ParamType::Integer,
                "Artifact page offset; not with `snapshot` or projections.",
                Redaction::None,
            ),
        ],
    ],
    at_least_one_of: &[],
    retired_fields: &[RETIRED_AGENT_FIELD],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

const LINT: TaskOperation = TaskOperation {
    verb: TaskVerb::Lint,
    cli_path: &["lint"],
    tool_name: "orbit.task.lint",
    tool_description: "Lint tasks for stale paths, vague acceptance criteria and stale repository names (`restore_pruned` re-declares pruned selectors). Details: the orbit skill's task-fields-projections.md reference, section `Task lifecycle and listing`.",
    cli_about: "Lint tasks for context-file and acceptance-criteria problems; `--restore-pruned` re-declares recorded selectors",
    cli_help: CliHelp {
        long_about: None,
        after_help: Some(
            "Status meanings and lifecycle rules: installed Orbit skill `references/task-fields-projections.md`.\n\nExamples:\n  orbit task lint <TASK_ID>                   # findings for one task\n  orbit task lint                             # sweep active tasks for context that needs repair\n  orbit task lint <TASK_ID> --restore-pruned  # re-declare selectors an old prune recorded\n  orbit task lint --restore-pruned            # apply the restoration across the sweep\n  orbit task lint --status review",
        ),
        flag_order: &[],
        constraints: &[],
    },
    // Writes only with `restore_pruned`; the CLI opens the read-only runtime
    // without it.
    effect: Effect::Write,
    params: &[&[
        aliased_task_id(both(
            "id",
            ParamType::String,
            "Task ID. Omit to sweep the active tasks for `context_files` that need repair.",
            CliArgKind::Positional,
            "Task ID. Omit to sweep all active tasks for `context_files` that need repair",
            Redaction::None,
        )),
        both(
            "restore_pruned",
            ParamType::Switch,
            "When true, re-declare `context_files` entries that an earlier prune recorded in task history.",
            CliArgKind::flag("restore-pruned"),
            "Re-declare `context_files` entries that an earlier prune recorded",
            Redaction::None,
        ),
        both(
            "status",
            ParamType::EnumList(TASK_STATUS_VALUES),
            "Sweep only tasks in these statuses (sweep mode only; refused with `id`). Pass a comma-separated string or an array.",
            CliArgKind::Flag {
                long: "status",
                delimiter: None,
                aliases: &[],
                visible_aliases: &[],
                value_name: Some("STATUSES"),
                multiple: false,
            },
            "Only tasks in this status (repeatable)",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[RETIRED_AGENT_FIELD],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

/// Unadvertised wire alias for `id` on id-keyed task tools.
///
/// ORB-26989: `#8734` removed deprecated aliases deliberately, and Daniel made
/// this one an exception because `task_id` without `id` caused 34% of
/// task-tool refusals while costing 0 schema tokens (`ParamSpec::aliases` is
/// omitted from every advertised schema).
pub const TASK_ID_WIRE_ALIAS: &str = "task_id";

const TASK_ID_ALIASES: &[&str] = &[TASK_ID_WIRE_ALIAS];

/// The globally unique task id `show` addresses.
const TASK_ID_PARAM: ParamSpec = ParamSpec {
    required: true,
    ..aliased_task_id(both(
        "id",
        ParamType::String,
        "Globally unique task ID.",
        CliArgKind::Positional,
        "Task ID",
        Redaction::None,
    ))
};

operation_registry! {
    noun: TASK;
    /// Every verb of the task noun: one per task tool.
    ///
    /// The join between the spec table here and the handler table in
    /// `orbit-core`: a new variant fails to compile in every exhaustive
    /// surface table until the verb is wired.
    pub enum TaskVerb;
    /// The task operations. `orbit task --help` lists every task
    /// command from its own template, so this order is not `--help` order.
    /// Within a spec, parameter order is the MCP tool schema order.
    pub const TASK_OPERATIONS;
    {
        /// Create a task.
        Add => ADD,
        /// Update a task's fields, or move it through its lifecycle.
        Update => UPDATE,
        /// List tasks.
        List => LIST,
        /// List the backlog and proposed tasks no in-flight work blocks.
        Eligible => ELIGIBLE,
        /// Show one task.
        Show => SHOW,
        /// Lint one task, or sweep active tasks for context needing repair.
        Lint => LINT,
        /// Store an artifact.
        ArtifactPut => ARTIFACT_PUT,
        /// Read an artifact.
        ArtifactGet => ARTIFACT_GET,
        /// List active locks.
        LocksList => LOCKS_LIST,
        /// Reserve a lock surface.
        LocksReserve => LOCKS_RESERVE,
        /// Release a reservation.
        LocksRelease => LOCKS_RELEASE,
        /// Renew one review lineage's budget, as an operator decision.
        ReviewReset => REVIEW_RESET,
        /// Validate and review a recovered delivery's changed merged head.
        ReconcileReview => RECONCILE_REVIEW,
        /// Requeue a blocked task onto its published candidate, as an
        /// operator decision.
        Requeue => REQUEUE,
        /// Continue a blocked delivery in a bounded recovery leaf.
        ResumeDelivery => RESUME_DELIVERY,
        /// Explicitly request one new task-pilot assessment.
        Repilot => REPILOT,
        /// Read escalated blocks awaiting triage, or record one triage
        /// decision within the shared final-recovery requeue bound.
        BlockTriage => BLOCK_TRIAGE,
        /// Retry a stopped or uncertain authorized owner handoff.
        RetryHandoff => RETRY_HANDOFF,
        /// Recover a live claim to a lifecycle-valid status, as an operator decision.
        RecoverClaim => RECOVER_CLAIM,
        /// Revoke a handoff's completion authority, as an operator decision.
        RevokeHandoff => REVOKE_HANDOFF,
        /// Reject a task.
        Reject => REJECT,
        /// Permanently delete a task.
        Delete => DELETE,
    }
}

/// A task operation specification.
pub type TaskOperation = OperationSpec<TaskVerb>;

/// Attach the unadvertised `task_id` wire alias to a task operation's `id`
/// parameter (ORB-26989 exception to `#8734`).
pub(crate) const fn aliased_task_id(param: ParamSpec) -> ParamSpec {
    aliased(param, TASK_ID_ALIASES)
}

/// Refusal when a caller sets both `id` and its `task_id` alias.
pub fn task_id_alias_conflict_error() -> OrbitError {
    OrbitError::InvalidInput(format!(
        "`{TASK_ID_WIRE_ALIAS}` is an alias of `id`; set one or the other, not both"
    ))
}

/// Rename `task_id` to `id` on a JSON object when `id` is absent, refusing
/// when both keys are set.
///
/// Used by pre-spec handlers (guarded writes, preloaded artifact puts) that
/// run before `OperationSpec::parse_input_fields`. See [`TASK_ID_WIRE_ALIAS`]
/// for why this ORB-26989 exception exists after `#8734`.
pub fn normalize_task_id_alias(object: &mut Map<String, Value>) -> Result<(), OrbitError> {
    let Some(task_id) = object.remove(TASK_ID_WIRE_ALIAS) else {
        return Ok(());
    };
    if object.contains_key("id") {
        return Err(task_id_alias_conflict_error());
    }
    object.insert("id".to_string(), task_id);
    Ok(())
}

/// Read `id` from `input`, falling back to the unadvertised `task_id` alias
/// when `id` is absent, and refusing when both are set.
///
/// See [`TASK_ID_WIRE_ALIAS`] for why this ORB-26989 exception exists after
/// `#8734`.
pub fn resolve_task_id_alias(input: &Value) -> Result<String, OrbitError> {
    if input.get("id").is_some() && input.get(TASK_ID_WIRE_ALIAS).is_some() {
        return Err(task_id_alias_conflict_error());
    }
    required_string(input, &["id", TASK_ID_WIRE_ALIAS], "id")
}

/// Borrow `id`, or `task_id` when `id` is absent, as a non-empty trimmed string
/// for pre-dispatch routing; returns `None` when both are set or neither is a
/// non-empty string.
///
/// See [`TASK_ID_WIRE_ALIAS`] for why this ORB-26989 exception exists after
/// `#8734`.
pub fn task_id_alias_str(input: &Value) -> Option<&str> {
    if input.get("id").is_some() && input.get(TASK_ID_WIRE_ALIAS).is_some() {
        return None;
    }
    input
        .get("id")
        .or_else(|| input.get(TASK_ID_WIRE_ALIAS))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

fn show_run_id_description() -> String {
    format!(
        "Delivery run for `field: \"{TASK_SHOW_DELIVERY_FIELD}\"` (default: newest). Rejects `snapshot`, `view`, pagination."
    )
}
