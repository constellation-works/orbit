//! The task write verbs, `add` and `update`.
//!
//! Both refuse an undeclared field, as their hand-written tools did, and keep
//! their shipped refusals as [`RetiredField`]s. Their CLI and MCP shapes
//! differ the most of any task verb:
//!
//! - MCP-only parameters: guarded writes (`request_id`, `expected_revision`,
//!   `verdict`, `complete`), typed `relations`, a resident cycle's
//!   `accept_shortfall` and `archive_superseded`, and response projections. The
//!   JSON Schema conditionals guarded writes need live in `orbit-tools`'
//!   schema-extension table.
//! - CLI-only flags with no tool field: `add`'s `--parent`,
//!   `--plan`, `--ref` and `--status`, and `update`'s `--approve`, `--force`,
//!   `--discard-candidate` and `--artifact`. The CLI surface table carries
//!   them in [`TASK_CLI_OPTIONS_PARAM`], which only the task command itself
//!   may send. `add`'s `--source-task` keeps its CLI-only binding but shares
//!   its semantics with the `source_task_id` tool field, which the CLI sends
//!   through the same options object.
//!
//! **Every string below is shipped contract.**

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use super::aliased_task_id;
use super::operations::{
    TASK_COMPLEXITY_VALUES, TASK_HOST_HELP, TASK_ORIGIN_VALUES, TASK_PRIORITY_VALUES,
    TASK_TYPE_VALUES, TaskOperation, TaskVerb,
};
use crate::governance::operation::{
    CliArgKind, CliHelp, Effect, EnumValue, ParamSpec, ParamType, RETIRED_AGENT_FIELD, Redaction,
    RetiredField, UnknownFields, both, cli_only, cli_required, defaulted, free_text, mcp_only,
    preserve_empty, required,
};
use crate::governance::tool_schema::WORKSPACE_SELECTOR_DESCRIPTION;

/// The hidden wire field that carries `orbit task add` and `orbit task update`
/// options no tool field expresses. The tool entry admits it only from those
/// commands; every other caller that sends it is refused.
pub const TASK_CLI_OPTIONS_PARAM: &str = "cli_options";

/// The statuses `orbit task add --status` offers.
const TASK_CREATE_STATUS_VALUES: &[EnumValue] = &[
    EnumValue::helped(
        "proposed",
        "Awaiting human approval before entering the backlog",
    ),
    EnumValue::helped("backlog", "Approved and queued for work; not yet started"),
    EnumValue::helped("someday", "Future-scoped — wanted but not yet actionable"),
];

/// The statuses `orbit task update --status` offers.
pub(crate) const TASK_UPDATE_STATUS_VALUES: &[EnumValue] = &[
    EnumValue::plain("proposed"),
    EnumValue::plain("backlog"),
    EnumValue::plain("someday"),
    EnumValue {
        name: "in-progress",
        help: None,
        aliases: &["in_progress"],
        wire_name: None,
    },
    EnumValue::plain("review"),
    EnumValue::plain("done"),
    EnumValue::plain("blocked"),
    EnumValue::plain("archived"),
    EnumValue::plain("rejected"),
];

/// CLI `--model` on the write tools. The MCP schema does not advertise it;
/// the tool boundary still reads the key when the session asserts no model.
const WRITE_MODEL_PARAM: ParamSpec = cli_only(
    "model",
    ParamType::String,
    CliArgKind::flag("model"),
    "Explicit agent model to persist on the task artifact",
    Redaction::None,
);

/// `orbit task add --model`: a create also keeps a full model string, as
/// `created_by_model`. Not an MCP parameter.
const ADD_MODEL_PARAM: ParamSpec = cli_only(
    "model",
    ParamType::String,
    CliArgKind::flag("model"),
    "Creator's agent family or full model id (e.g. claude-opus-5-5)",
    Redaction::None,
);

/// The response projection a write takes.
pub(super) const WRITE_PROJECTION_PARAMS: &[ParamSpec] = &[
    mcp_only(
        "fields",
        ParamType::StringList,
        "Keyed response fields.",
        Redaction::None,
    ),
    mcp_only(
        "field",
        ParamType::String,
        "Single response field.",
        Redaction::None,
    ),
];

const HOLD_REASON_FLAG: ParamSpec = preserve_empty(cli_only(
    "hold_reason",
    ParamType::String,
    flag_named("hold-reason", "REASON"),
    "Why automatic drains must skip the task. Use with --hold-until",
    Redaction::None,
));

const HOLD_UNTIL_FLAG: ParamSpec = preserve_empty(cli_only(
    "hold_until",
    ParamType::String,
    flag_named("hold-until", "CONDITION"),
    "Condition for releasing the hold. Use with --hold-reason",
    Redaction::None,
));

/// The CLI-only options, carried as one object.
const CLI_OPTIONS_PARAM: ParamSpec = ParamSpec {
    name: TASK_CLI_OPTIONS_PARAM,
    aliases: &[],
    param_type: ParamType::Object,
    required: false,
    preserve_empty: false,
    default: None,
    // Its free text is the redaction table's nested-object policy.
    redact: Redaction::None,
    mcp_description: None,
    cli: None,
};

/// `not_before` on `orbit.task.add`.
const NOT_BEFORE_MCP_HELP: &str = "Earliest start (RFC 3339).";

/// `--not-before` on `orbit task add|update`.
const NOT_BEFORE_CLI_HELP: &str = "Earliest start: RFC 3339, or local `YYYY-MM-DDTHH:MM`";

const ADD_RETIRED_FIELDS: &[RetiredField] = &[
    RETIRED_AGENT_FIELD,
    RetiredField::unknown_field("plan", "set it with orbit.task.update"),
    RetiredField::unknown_field("status", "set it with orbit.task.update"),
    RetiredField::unknown_field("parent_id", "set it with orbit.task.update"),
    RetiredField::unknown_field("external_refs", "set it with orbit.task.update"),
    RetiredField::unknown_field("context", "use `context_files`"),
    RetiredField::unknown_field("comment", "set it with orbit.task.update"),
];

pub(super) const ADD: TaskOperation = TaskOperation {
    verb: TaskVerb::Add,
    cli_path: &["add"],
    tool_name: "orbit.task.add",
    tool_description: concat!(
        "Create a task and return its JSON; rules: installed Orbit skill ",
        "`references/task-fields-*.md`.",
    ),
    cli_about: "Create a new task",
    cli_help: CliHelp {
        long_about: None,
        after_help: Some(
            "Status, grant, selector and scheduling rules for these flags: installed Orbit skill `references/task-fields-*.md` references.\n\nWithout a terminal, name the caller with `--model <model>`, `ORBIT_AGENT_MODEL=<model>`, `ORBIT_ACTOR=program:<name>`, or `ORBIT_ACTOR=<name>`.",
        ),
        flag_order: &[
            "parent_id",
            "title",
            "description",
            "acceptance_criteria",
            "dependencies",
            "tags",
            "hold_reason",
            "hold_until",
            "required_tools",
            "granted_tools",
            "requires_labels",
            "not_before",
            "plan",
            "external_refs",
            "context_files",
            "allow_missing_context",
            "priority",
            "complexity",
            "type",
            "status",
            "source_task",
            "crew",
            "orchestrator",
            "orchestrator_model",
            "origin",
            "model",
        ],
        constraints: &[],
    },
    effect: Effect::Write,
    params: &[
        &[
            free_text(required(both(
                "title",
                ParamType::String,
                "Title.",
                CliArgKind::flag("title"),
                "Task title",
                Redaction::None,
            ))),
            // Not wire-required: the operator command defaults it to empty, so
            // the MCP tool's `description` requirement lives in the schema
            // extension and `shape_input`. Complexity separately requires its
            // CLI flag without changing its conditional wire requirement.
            free_text(defaulted(
                both(
                    "description",
                    ParamType::String,
                    "Markdown body.",
                    CliArgKind::flag("description"),
                    "Task description",
                    Redaction::None,
                ),
                "",
            )),
            // The binding key for the task store; an MCP session's own
            // workspace may supply it, and process cwd never does.
            mcp_only(
                "workspace",
                ParamType::String,
                WORKSPACE_SELECTOR_DESCRIPTION,
                Redaction::None,
            ),
            free_text(both(
                "acceptance_criteria",
                ParamType::StringList,
                "Criteria.",
                CliArgKind::flag_with_aliases("acceptance-criteria", &["criterion"], None),
                "Acceptance criterion (repeatable)",
                Redaction::None,
            )),
            both(
                "dependencies",
                ParamType::StringList,
                "Prerequisite task IDs.",
                flag_with_delimiter("dependencies", &["dependency"], None),
                "Dependency task IDs (repeat or comma-separate)",
                Redaction::None,
            ),
            both(
                "tags",
                ParamType::StringList,
                "Tags.",
                flag_with_delimiter("tag", &[], None),
                "Task tags; repeat or comma-separate for multiple tags",
                Redaction::None,
            ),
            mcp_only(
                "hold",
                ParamType::Object,
                "Set a hold and add no-drain.",
                Redaction::None,
            ),
            HOLD_REASON_FLAG,
            HOLD_UNTIL_FLAG,
            both(
                "required_tools",
                ParamType::StringList,
                "Added baseline tool names.",
                flag_with_delimiter("required-tools", &["required-tool"], None),
                "Exact tool names to add to the agent's activity baseline",
                Redaction::None,
            ),
            both(
                "granted_tools",
                ParamType::StringList,
                "Operator-granted tools.",
                flag_with_delimiter("granted-tools", &["granted-tool"], None),
                "Tools an operator grants over the deny list (operator only)",
                Redaction::None,
            ),
            both(
                "requires_labels",
                ParamType::StringList,
                "Required host capability labels.",
                flag_with_delimiter("requires-labels", &["requires-label"], Some("LABEL")),
                "Labels a host must carry to run the task (repeatable)",
                Redaction::None,
            ),
            both(
                "not_before",
                ParamType::String,
                NOT_BEFORE_MCP_HELP,
                flag_named("not-before", "TIME"),
                NOT_BEFORE_CLI_HELP,
                Redaction::None,
            ),
            path(both(
                "context_files",
                ParamType::StringList,
                "Target `file:`/`dir:`/`symbol:` selectors.",
                flag_with_delimiter("context", &[], Some("CONTEXT")),
                "Selectors: `file:`, `dir:`, `symbol:path#name:kind` (repeatable)",
                Redaction::None,
            )),
            both(
                "allow_missing_context",
                ParamType::Switch,
                "Allow selectors for new files.",
                CliArgKind::flag("allow-missing-context"),
                "Accept context selectors for files this task will create",
                Redaction::None,
            ),
            defaulted(
                both(
                    "priority",
                    ParamType::Enum(TASK_PRIORITY_VALUES),
                    "Priority (default: medium).",
                    CliArgKind::flag("priority"),
                    "Priority",
                    Redaction::None,
                ),
                "medium",
            ),
            cli_required(both(
                "complexity",
                ParamType::Enum(TASK_COMPLEXITY_VALUES),
                "Required unless request_id: low|medium|hard|xhard.",
                flag_named("complexity", "low|medium|hard|xhard"),
                "Task complexity (required)",
                Redaction::None,
            )),
            both(
                "type",
                ParamType::Enum(TASK_TYPE_VALUES),
                "Kind.",
                flag_named("type", "TASK_TYPE"),
                "Task type (default: chore)",
                Redaction::None,
            ),
            mcp_only(
                "relations",
                ParamType::Array,
                "Typed relations.",
                Redaction::None,
            ),
            mcp_only(
                "source_task_id",
                ParamType::String,
                "Introducing bug source task ID.",
                Redaction::None,
            ),
            both(
                "crew",
                ParamType::String,
                "Execution crew.",
                CliArgKind::flag("crew"),
                "Crew for the task (default: complexity pool, else default crew)",
                Redaction::None,
            ),
            both(
                "orchestrator",
                ParamType::String,
                "Orchestrator crew.",
                CliArgKind::flag("orchestrator"),
                "Named crew responsible for orchestration attribution",
                Redaction::None,
            ),
            both(
                "orchestrator_model",
                ParamType::String,
                "Orchestrator model override.",
                CliArgKind::flag("orchestrator-model"),
                "Orchestrator's model (default: its crew's model)",
                Redaction::None,
            ),
            both(
                "origin",
                ParamType::Enum(TASK_ORIGIN_VALUES),
                "Origin.",
                CliArgKind::flag("origin"),
                "Who asked for the work (default: unset)",
                Redaction::None,
            ),
        ],
        WRITE_PROJECTION_PARAMS,
        &[
            mcp_only(
                "request_id",
                ParamType::String,
                "Retry-safe creation identity; selects guarded creation, which accepts only 'title', 'description', 'acceptance_criteria', 'priority', 'crew'.",
                Redaction::None,
            ),
            ADD_MODEL_PARAM,
            cli_only(
                "parent_id",
                ParamType::String,
                CliArgKind::flag("parent"),
                "Parent task ID for hierarchical decomposition",
                Redaction::None,
            ),
            defaulted(
                cli_only(
                    "plan",
                    ParamType::String,
                    CliArgKind::flag("plan"),
                    "Task plan; leave blank for the agent to write later",
                    Redaction::None,
                ),
                "",
            ),
            cli_only(
                "external_refs",
                ParamType::StringList,
                CliArgKind::flag("ref"),
                "External tracker reference as `system:id` (repeatable)",
                Redaction::None,
            ),
            cli_only(
                "status",
                ParamType::Enum(TASK_CREATE_STATUS_VALUES),
                CliArgKind::flag("status"),
                "Initial task status",
                Redaction::None,
            ),
            cli_only(
                "source_task",
                ParamType::String,
                CliArgKind::flag("source-task"),
                "For bugs: the task whose implementation introduced the defect",
                Redaction::None,
            ),
            CLI_OPTIONS_PARAM,
        ],
    ],
    at_least_one_of: &[],
    retired_fields: ADD_RETIRED_FIELDS,
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const UPDATE_RETIRED_FIELDS: &[RetiredField] = &[
    RETIRED_AGENT_FIELD,
    RetiredField::verbatim("required_tools", REQUIRED_TOOLS_REFUSAL),
    RetiredField::verbatim("requiredTools", REQUIRED_TOOLS_REFUSAL),
    RetiredField::verbatim("required-tool", REQUIRED_TOOLS_REFUSAL),
    RetiredField::verbatim(
        "force",
        "orbit.task.update does not accept `force`; lifecycle transitions are enforced for agents, and the override is a human CLI action",
    ),
    RetiredField::verbatim(
        "artifacts",
        "orbit.task.update does not accept inline artifacts; use orbit.task.artifact with action put",
    ),
    RetiredField::unknown_field("context", "use `context_files`"),
];

const REQUIRED_TOOLS_REFUSAL: &str = "orbit.task.update does not accept `required_tools`; task tool requirements are immutable after creation";

pub(super) const UPDATE: TaskOperation = TaskOperation {
    verb: TaskVerb::Update,
    cli_path: &["update"],
    tool_name: "orbit.task.update",
    tool_description: "Update a task; rules: Orbit skill `references/task-fields-*.md`.",
    cli_about: "Update task fields, or take the next approval step with `--approve` (proposed -> backlog, review -> done)",
    cli_help: CliHelp {
        long_about: None,
        after_help: Some(
            "Lifecycle, override, selector and scheduling rules for these flags: installed Orbit skill `references/task-fields-projections.md` (Human CLI task update).\n\nWithout a terminal, name the caller with `--model <model>`, `ORBIT_AGENT_MODEL=<model>`, `ORBIT_ACTOR=program:<name>`, or `ORBIT_ACTOR=<name>`.",
        ),
        flag_order: &[
            "host",
            "id",
            "title",
            "description",
            "acceptance_criteria",
            "dependencies",
            "tags",
            "hold_reason",
            "hold_until",
            "release_hold",
            "granted_tools",
            "requires_labels",
            "not_before",
            "clear_not_before",
            "plan",
            "execution_summary",
            "comment",
            "status",
            "type",
            "priority",
            "complexity",
            "planned_by",
            "implemented_by",
            "pr_status",
            "job_run_id",
            "crew",
            "orchestrator",
            "origin",
            "context_files",
            "allow_missing_context",
            "artifacts",
            "model",
            "approve",
            "note",
            "discard_candidate",
            "delivery_pr",
            "delivery_head",
            "delivery_reading",
            "lands_nothing",
            "force",
            "allow_drop_system_tags",
            "repilot",
        ],
        constraints: &[],
    },
    effect: Effect::Write,
    params: &[
        &[
            both(
                "repilot",
                ParamType::Switch,
                "Request one new pilot after the update (operator only).",
                CliArgKind::flag("repilot"),
                "Request one new pilot after updating (operator only)",
                Redaction::None,
            ),
            required(aliased_task_id(both(
                "id",
                ParamType::String,
                "Task ID.",
                CliArgKind::Positional,
                "Task ID",
                Redaction::None,
            ))),
            free_text(both(
                "title",
                ParamType::String,
                "Title.",
                CliArgKind::flag("title"),
                "New title",
                Redaction::None,
            )),
            free_text(preserve_empty(both(
                "description",
                ParamType::String,
                "Body (empty clears).",
                CliArgKind::flag("description"),
                "New description (empty string clears)",
                Redaction::None,
            ))),
            free_text(both(
                "acceptance_criteria",
                ParamType::StringList,
                "Criteria.",
                CliArgKind::flag_with_aliases("acceptance-criteria", &["criterion"], None),
                "Replace the acceptance criteria (repeatable)",
                Redaction::None,
            )),
            preserve_empty(both(
                "dependencies",
                ParamType::StringList,
                "Dependencies (empty clears).",
                flag_with_delimiter("dependencies", &["dependency"], None),
                "Replace the dependency task IDs (empty clears)",
                Redaction::None,
            )),
            mcp_only("relations", ParamType::Array, "Relations.", Redaction::None),
            mcp_only(
                "accept_shortfall",
                ParamType::Array,
                "Resident only: accept held partial criteria as [{criterion, reason, follow_up (task ID or none), follow_up_reason}].",
                Redaction::None,
            ),
            mcp_only(
                "archive_superseded",
                ParamType::String,
                "Resident: superseding SHA/task.",
                Redaction::None,
            ),
            both(
                "tags",
                ParamType::StringList,
                "Tags.",
                flag_with_delimiter("tag", &[], None),
                "Replace the task tags; `os:linux|macos|windows` limits the host OS",
                Redaction::None,
            ),
            mcp_only(
                "hold",
                ParamType::Object,
                "Hold; {} releases/removes no-drain.",
                Redaction::None,
            ),
            HOLD_REASON_FLAG,
            HOLD_UNTIL_FLAG,
            cli_only(
                "release_hold",
                ParamType::Switch,
                CliArgKind::flag("release-hold"),
                "Release the hold and remove the no-drain tag",
                Redaction::None,
            ),
            preserve_empty(both(
                "granted_tools",
                ParamType::StringList,
                "Granted tools (empty clears).",
                flag_with_delimiter("granted-tools", &["granted-tool"], None),
                "Replace granted tools (operator only; empty clears)",
                Redaction::None,
            )),
            preserve_empty(both(
                "requires_labels",
                ParamType::StringList,
                "Host labels (empty clears).",
                flag_with_delimiter("requires-labels", &["requires-label"], Some("LABEL")),
                "Replace the labels a host must carry (empty clears)",
                Redaction::None,
            )),
            preserve_empty(both(
                "not_before",
                ParamType::String,
                "Start RFC 3339 (empty clears).",
                flag_named("not-before", "TIME"),
                NOT_BEFORE_CLI_HELP,
                Redaction::None,
            )),
            both(
                "allow_drop_system_tags",
                ParamType::Switch,
                "Drop system tags.",
                CliArgKind::Flag {
                    long: "allow-drop-system-tags",
                    delimiter: None,
                    aliases: &["allow-drop-system-tag", "allow-dropping-system-tags"],
                    visible_aliases: &[],
                    value_name: None,
                    multiple: false,
                },
                "Let a tag replacement drop a system tag (`ci-failure:*`)",
                Redaction::None,
            ),
            free_text(preserve_empty(both(
                "plan",
                ParamType::String,
                "Plan (empty clears).",
                CliArgKind::Flag {
                    long: "plan",
                    delimiter: None,
                    aliases: &["instructions"],
                    visible_aliases: &[],
                    value_name: None,
                    multiple: false,
                },
                "New task plan (empty string clears)",
                Redaction::None,
            ))),
            both(
                "status",
                ParamType::Enum(TASK_UPDATE_STATUS_VALUES),
                "Status.",
                CliArgKind::flag("status"),
                "New status; human-crew tasks accept any",
                Redaction::None,
            ),
            free_text(both(
                "note",
                ParamType::String,
                "Status-change note; requires `status`. Otherwise use `comment`.",
                CliArgKind::flag("note"),
                "Note for the status history entry (with `--status` or `--approve`)",
                Redaction::None,
            )),
            both(
                "priority",
                ParamType::Enum(TASK_PRIORITY_VALUES),
                "Priority.",
                CliArgKind::flag("priority"),
                "New dispatch priority",
                Redaction::None,
            ),
            both(
                "complexity",
                ParamType::Enum(TASK_COMPLEXITY_VALUES),
                "Complexity.",
                CliArgKind::flag("complexity"),
                "Task complexity",
                Redaction::None,
            ),
            both(
                "type",
                ParamType::Enum(TASK_TYPE_VALUES),
                "Kind.",
                flag_named("type", "TASK_TYPE"),
                "New task type",
                Redaction::None,
            ),
            mcp_only(
                "source_task_id",
                ParamType::String,
                "Source ID.",
                Redaction::None,
            ),
            preserve_empty(both(
                "planned_by",
                ParamType::String,
                "Planner.",
                CliArgKind::flag("planned-by"),
                "Explicit planning attribution label (empty string clears)",
                Redaction::None,
            )),
            preserve_empty(both(
                "implemented_by",
                ParamType::String,
                "Implementer.",
                CliArgKind::flag("implemented-by"),
                "Implementation attribution label (empty clears)",
                Redaction::None,
            )),
            free_text(preserve_empty(both(
                "execution_summary",
                ParamType::String,
                "Summary.",
                CliArgKind::flag("execution-summary"),
                "New execution summary (empty string clears)",
                Redaction::None,
            ))),
            free_text(both(
                "comment",
                ParamType::String,
                "Comment.",
                CliArgKind::flag("comment"),
                "Append a task comment",
                Redaction::None,
            )),
            preserve_empty(both(
                "pr_status",
                ParamType::String,
                "PR status.",
                CliArgKind::flag("pr-status"),
                "PR review status: `approve` or `request-changes` (empty clears)",
                Redaction::None,
            )),
            preserve_empty(both(
                "job_run_id",
                ParamType::String,
                "Run ID.",
                CliArgKind::flag("job-run-id"),
                "Job run ID to associate with the task (empty string clears)",
                Redaction::None,
            )),
            preserve_empty(both(
                "crew",
                ParamType::String,
                "Crew (empty redraws).",
                CliArgKind::flag("crew"),
                "Named crew to run this task (empty string draws a fresh one)",
                Redaction::None,
            )),
            preserve_empty(both(
                "orchestrator",
                ParamType::String,
                "Orchestrator.",
                CliArgKind::flag("orchestrator"),
                "Crew credited with orchestration (empty clears)",
                Redaction::None,
            )),
            both(
                "origin",
                ParamType::Enum(TASK_ORIGIN_VALUES),
                "Origin.",
                CliArgKind::flag("origin"),
                "Replace the recorded origin of the work",
                Redaction::None,
            ),
            path(preserve_empty(both(
                "context_files",
                ParamType::StringList,
                "Replaces the list; resend to keep. Empty clears.",
                flag_with_delimiter("context", &["context-files"], None),
                "Replace the whole selector list; resend existing ones to extend it",
                Redaction::None,
            ))),
            both(
                "allow_missing_context",
                ParamType::Switch,
                "Allow new-file selectors.",
                CliArgKind::flag("allow-missing-context"),
                "Accept context selectors for files this task will create",
                Redaction::None,
            ),
        ],
        WRITE_PROJECTION_PARAMS,
        &[
            mcp_only(
                "request_id",
                ParamType::String,
                "Retry id for guarded update ('verdict', 'complete', 'comment', 'status'); needs expected_revision. Omit for ordinary update.",
                Redaction::None,
            ),
            mcp_only(
                "expected_revision",
                ParamType::String,
                "Revision.",
                Redaction::None,
            ),
            // The schema-extension table replaces the advertised shape.
            mcp_only(
                "verdict",
                ParamType::Object,
                "Review verdict.",
                Redaction::None,
            ),
            mcp_only(
                "complete",
                ParamType::Boolean,
                "Complete review.",
                Redaction::None,
            ),
            WRITE_MODEL_PARAM,
            cli_only(
                "host",
                ParamType::String,
                flag_named("host", "HOST"),
                TASK_HOST_HELP,
                Redaction::None,
            ),
            cli_only(
                "clear_not_before",
                ParamType::Switch,
                CliArgKind::flag("clear-not-before"),
                "Clear the scheduled start; the task may start at the next pass",
                Redaction::None,
            ),
            cli_only(
                "artifacts",
                ParamType::StringList,
                CliArgKind::flag("artifact"),
                "Artifact to write, as `path=content` (repeatable)",
                Redaction::None,
            ),
            cli_only(
                "approve",
                ParamType::Switch,
                CliArgKind::flag("approve"),
                "Take the next approval step (proposed -> backlog, review -> done)",
                Redaction::None,
            ),
            cli_only(
                "discard_candidate",
                ParamType::Switch,
                CliArgKind::flag("discard-candidate"),
                "Drop a failed candidate (operator only); with `--status backlog`",
                Redaction::None,
            ),
            both(
                "delivery_pr",
                ParamType::Integer,
                "Link a manual PR (operator, or a host-admitted agent session); needs delivery_head, no contract, run or artifact edit.",
                flag_named("delivery-pr", "NUMBER"),
                "Link the task's hand-opened pull request; needs `--delivery-head`",
                Redaction::None,
            ),
            both(
                "delivery_head",
                ParamType::String,
                "Full PR head SHA.",
                flag_named("delivery-head", "COMMIT"),
                "Full commit ID of the delivered head; only its merge settles",
                Redaction::None,
            ),
            both(
                "delivery_reading",
                ParamType::String,
                "With delivery_pr: where the reading of that head stands.",
                flag_named("delivery-reading", "REFERENCE"),
                "Where the reading of that head stands; recorded, not verified",
                Redaction::None,
            ),
            both(
                "lands_nothing",
                ParamType::String,
                "Why done lands nothing.",
                flag_named("lands-nothing", "REASON"),
                "Reason to close a task in review when nothing landed",
                Redaction::None,
            ),
            cli_only(
                "force",
                ParamType::Switch,
                CliArgKind::flag("force"),
                "Apply a refused `--status` (operator only; recorded as `forced`)",
                Redaction::None,
            ),
            CLI_OPTIONS_PARAM,
        ],
    ],
    at_least_one_of: &[],
    retired_fields: UPDATE_RETIRED_FIELDS,
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

const fn flag_with_delimiter(
    long: &'static str,
    aliases: &'static [&'static str],
    value_name: Option<&'static str>,
) -> CliArgKind {
    CliArgKind::Flag {
        long,
        delimiter: Some(','),
        aliases,
        visible_aliases: &[],
        value_name,
        multiple: false,
    }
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

const fn path(mut param: ParamSpec) -> ParamSpec {
    param.redact = Redaction::Path;
    param
}
