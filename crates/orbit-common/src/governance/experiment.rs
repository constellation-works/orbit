//! Experiments: operator-defined randomized comparisons of agent treatments.
//!
//! An experiment is defined in `draft`, started, and from then on changes
//! only through events (pause, resume, reweight or arm retirement, conclude,
//! abandon); `clone` copies a definition into a new draft. Showing and
//! listing are reads any caller may make. Every write is the operator's: each
//! write tool is a governed operation that refuses agent sessions, and the
//! CLI reaches the same tools, so an agent envelope is refused there too.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use crate::governance::operation::{
    CliArgKind, CliHelp, Effect, EnumValue, NounSpec, OperationSpec, ParamSpec, ParamType,
    Redaction, ToolOnlyRegistration, UnknownFields, both, free_text, operation_registry,
    preserve_empty, required,
};

/// The experiment noun's shared declaration.
pub const EXPERIMENT: NounSpec<ExperimentVerb> = NounSpec {
    cli_name: "experiment",
    tool_prefix: "orbit.experiment",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "Define, run and conclude experiments over agent treatments",
    audit_target_type: "experiment",
    audit_target_param: "id",
    cli_groups: &[],
    operations: EXPERIMENT_OPERATIONS,
};

const MODES: &[EnumValue] = &[
    EnumValue::helped("shadow", "Assign and record arms but apply no overlay"),
    EnumValue::helped(
        "live",
        "Start and resume are supported; overlays apply on matching dispatches. Skill replacement supports Claude on Unix only",
    ),
];

const STATUSES: &[EnumValue] = &[
    EnumValue::plain("draft"),
    EnumValue::plain("running"),
    EnumValue::plain("paused"),
    EnumValue::plain("concluded"),
    EnumValue::plain("abandoned"),
];

const ID: &[ParamSpec] = &[required(both(
    "id",
    ParamType::String,
    "The experiment's id or name, as `orbit.experiment.list` prints it.",
    CliArgKind::Positional,
    "The experiment's id or name",
    Redaction::None,
))];

const ARMS_DESCRIPTION: &str = concat!(
    "The arms as a JSON array, each {\"name\", \"control\", \"weight\", ",
    "\"overlay\"}. Exactly one arm is the control; weights are positive integers ",
    "(default 1). An overlay is an object with any of: instructions (role ",
    "implement, review or recovery to a repository file path, or false to suppress ",
    "the shipped default), skills ({\"replace\": {skill name: bundle directory}, ",
    "\"roles\"}), tools ({\"add\", \"remove\", \"roles\"}), crew ({\"pool\": ",
    "[{\"crew\", \"weight\"}]}) and config ({\"values\": {key: value}, \"roles\"}). ",
    "Roles default to implement. Unknown fields are refused.",
);

const POPULATION_DESCRIPTION: &str = "Which tasks the experiment enrolls, as a JSON object with any of: complexity, task_type, tags_include, tags_exclude and origin, each a list of strings. Empty enrolls every task.";

const GUARDRAILS_DESCRIPTION: &str = "Guardrail metrics as a JSON object from metric name to the threshold its difference from control may not pass, such as {\"delivery_done_rate\": \"-5pt\", \"escaped_regressions\": \"+0\"}.";

/// Whole-task metrics allowed as an experiment's `primary_metric`.
///
/// Mirrors the non-step-local entries of `METRIC_SPECS` in `orbit-core`.
pub const PRIMARY_METRICS: &[EnumValue] = &[
    EnumValue::plain("total_tokens"),
    EnumValue::plain("cost_usd"),
    EnumValue::plain("lead_time"),
    EnumValue::plain("first_pass_acceptance"),
    EnumValue::plain("review_repairs"),
    EnumValue::plain("step_recoveries"),
    EnumValue::plain("final_recoveries"),
    EnumValue::plain("failed_checks"),
    EnumValue::plain("merge_conflicts"),
    EnumValue::plain("delivery_done_rate"),
    EnumValue::plain("escaped_regressions"),
    EnumValue::plain("lines_changed"),
    EnumValue::plain("cost_per_line"),
    EnumValue::plain("lead_time_per_line"),
];

const METRIC_DESCRIPTION: &str = concat!(
    "Whole-task verdict metric (rules: Orbit skill ",
    "`references/tool-surface-registry.md`). `cost_per_line` and ",
    "`lead_time_per_line` divide arm totals by reviewable lines and require ",
    "a `lines_changed` guardrail. Step-local metrics are exploratory and may ",
    "be used as guardrails.",
);

/// The definition fields `create` and `update` share, after the name.
const DEFINITION: &[ParamSpec] = &[
    free_text(both(
        "hypothesis",
        ParamType::String,
        "What the experiment expects the treatment arms to change, and why.",
        CliArgKind::flag("hypothesis"),
        "What the treatment arms are expected to change, and why",
        Redaction::None,
    )),
    both(
        "arms",
        ParamType::Array,
        ARMS_DESCRIPTION,
        CliArgKind::flag("arms"),
        "The arms as a JSON array of {name, control, weight, overlay}",
        Redaction::None,
    ),
    both(
        "population",
        ParamType::Object,
        POPULATION_DESCRIPTION,
        CliArgKind::flag("population"),
        "Tasks to enroll, as a JSON object of task filters",
        Redaction::None,
    ),
    both(
        "primary_metric",
        ParamType::Enum(PRIMARY_METRICS),
        METRIC_DESCRIPTION,
        CliArgKind::flag("primary-metric"),
        "Metric the verdict reads",
        Redaction::None,
    ),
    both(
        "guardrails",
        ParamType::Object,
        GUARDRAILS_DESCRIPTION,
        CliArgKind::flag("guardrails"),
        "Guardrail metrics and thresholds, as a JSON object",
        Redaction::None,
    ),
    both(
        "min_sample",
        ParamType::Integer,
        "Tasks every arm needs before a verdict is given.",
        CliArgKind::flag("min-sample"),
        "Tasks every arm needs before a verdict",
        Redaction::None,
    ),
    both(
        "max_days",
        ParamType::Integer,
        "Days after start at which a verdict is given whatever the sample.",
        CliArgKind::flag("max-days"),
        "Days after start at which a verdict is given",
        Redaction::None,
    ),
    both(
        "mode",
        ParamType::Enum(MODES),
        "shadow (default) records assignments without applying overlays; live experiments can start and resume, applying overlays on matching dispatches. Start requires base-admissible instruction files and skill bundles, registered enabled agent-facing added tools, and preservation of handoff tools; skill replacement currently supports Claude on Unix.",
        CliArgKind::flag("mode"),
        "Whether overlays are applied",
        Redaction::None,
    ),
];

const OPTIONAL_REASON: &[ParamSpec] = &[free_text(both(
    "reason",
    ParamType::String,
    "Why, recorded on the experiment's event.",
    CliArgKind::flag("reason"),
    "Why, recorded on the event",
    Redaction::None,
))];

const REQUIRED_REASON: &[ParamSpec] = &[required(free_text(both(
    "reason",
    ParamType::String,
    "Why, recorded on the experiment's event.",
    CliArgKind::flag("reason"),
    "Why, recorded on the event",
    Redaction::None,
)))];

const CREATE_NAME: &[ParamSpec] = &[required(both(
    "name",
    ParamType::String,
    "A name unique among this workspace's experiments.",
    CliArgKind::Positional,
    "A name unique in this workspace",
    Redaction::None,
))];

const CREATE: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Create,
    cli_path: &["add"],
    tool_name: "orbit.experiment.create",
    tool_description: "Define a new draft experiment (arms, population, primary metric, guardrails, sample rules). Rules and validation: the orbit skill's tool-surface-registry.md reference, section `Experiment tools`.",
    cli_about: "Define a new draft experiment",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[CREATE_NAME, DEFINITION, OPTIONAL_REASON],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const RENAME: &[ParamSpec] = &[both(
    "name",
    ParamType::String,
    "A new name, unique among this workspace's experiments.",
    CliArgKind::flag("name"),
    "A new name, unique in this workspace",
    Redaction::None,
)];

const UPDATE: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Update,
    cli_path: &["update"],
    tool_name: "orbit.experiment.update",
    tool_description: "Edit a draft experiment's definition (only drafts can be edited; operator only). Rules: the orbit skill's tool-surface-registry.md reference, section `Experiment tools`.",
    cli_about: "Edit a draft experiment's definition",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, RENAME, DEFINITION, OPTIONAL_REASON],
    at_least_one_of: &[
        "name",
        "hypothesis",
        "arms",
        "population",
        "primary_metric",
        "guardrails",
        "min_sample",
        "max_days",
        "mode",
    ],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const CLONE_NAME: &[ParamSpec] = &[required(both(
    "name",
    ParamType::String,
    "The new draft's name, unique among this workspace's experiments.",
    CliArgKind::flag("name"),
    "The new draft's name",
    Redaction::None,
))];

const CLONE: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Clone,
    cli_path: &["clone"],
    tool_name: "orbit.experiment.clone",
    tool_description: "Copy an experiment's definition (hypothesis, arms with their current weights and overlays, population, metrics, sample rules, mode) into a new draft under a new name and a fresh assignment salt. Retired arms are not copied. The source is unchanged. Operator only: an agent session is refused.",
    cli_about: "Copy an experiment's definition into a new draft",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, CLONE_NAME, OPTIONAL_REASON],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const START: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Start,
    cli_path: &["start"],
    tool_name: "orbit.experiment.start",
    tool_description: "Start a draft experiment (operator only). Requirements and limits: the orbit skill's tool-surface-registry.md reference, section `Experiment tools`.",
    cli_about: "Start a draft experiment",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, OPTIONAL_REASON],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const PAUSE: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Pause,
    cli_path: &["pause"],
    tool_name: "orbit.experiment.pause",
    tool_description: "Pause a running experiment: it enrolls no new tasks until resumed. Tasks already assigned keep their arm. Operator only: an agent session is refused.",
    cli_about: "Pause a running experiment",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, REQUIRED_REASON],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const RESUME: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Resume,
    cli_path: &["resume"],
    tool_name: "orbit.experiment.resume",
    tool_description: "Resume a paused experiment. Refused while 3 other experiments are already running. Operator only: an agent session is refused.",
    cli_about: "Resume a paused experiment",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, OPTIONAL_REASON],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const REWEIGHT_PARAMS: &[ParamSpec] = &[
    both(
        "weights",
        ParamType::Object,
        "New weights as a JSON object from arm name to a positive integer. Arms not named keep their weight.",
        CliArgKind::flag("weights"),
        "New weights as a JSON object from arm name to a positive integer",
        Redaction::None,
    ),
    both(
        "retire",
        ParamType::StringList,
        "Arms to retire: they take no new tasks. The control cannot be retired, and at least one treatment must remain.",
        CliArgKind::flag("retire"),
        "An arm to retire (repeatable)",
        Redaction::None,
    ),
];

const REWEIGHT: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Reweight,
    cli_path: &["reweight"],
    tool_name: "orbit.experiment.reweight",
    tool_description: "Change arm weights or retire arms on a running or paused experiment. Segment rules: the orbit skill's tool-surface-registry.md reference, section `Experiment tools`.",
    cli_about: "Change arm weights or retire arms, opening a new segment",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, REWEIGHT_PARAMS, REQUIRED_REASON],
    at_least_one_of: &["weights", "retire"],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const CONCLUDE_ARM: &[ParamSpec] = &[preserve_empty(both(
    "arm",
    ParamType::String,
    "The arm chosen as the winner. Omit to conclude with no winner.",
    CliArgKind::flag("arm"),
    "The arm chosen as the winner (omit for none)",
    Redaction::None,
))];

const CONCLUDE: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Conclude,
    cli_path: &["conclude"],
    tool_name: "orbit.experiment.conclude",
    tool_description: "Conclude a running or paused experiment. Effects, promotion and operator rules: the orbit skill's tool-surface-registry.md reference, section `Experiment tools`.",
    cli_about: "Conclude an experiment with the chosen arm, or none",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, CONCLUDE_ARM, REQUIRED_REASON],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const ABANDON: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Abandon,
    cli_path: &["abandon"],
    tool_name: "orbit.experiment.abandon",
    tool_description: concat!(
        "Abandon a draft, running or paused experiment. Enrollment ends. ",
        "Fresh admissions get no overlay from this experiment; other running experiments can still apply their overlays. ",
        "Runs and claims keep treatment where supported. ",
        "Operators only.",
    ),
    cli_about: "Abandon an experiment without a conclusion",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, REQUIRED_REASON],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const DELETE: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Delete,
    cli_path: &["remove"],
    tool_name: "orbit.experiment.delete",
    tool_description: "Delete a draft, concluded or abandoned experiment (operator CLI only). Refusals and rules: the orbit skill's tool-surface-registry.md reference, section `Experiment tools`.",
    cli_about: "Remove an eligible draft, concluded or abandoned experiment",
    cli_help: CliHelp {
        long_about: Some(
            "Remove an eligible draft, concluded or abandoned experiment with its arms, event log and assignments. Refused if it ran live and assigned tasks, or concluded with an arm (even shadow). Details: the installed orbit skill reference `tool-surface-registry.md`, section `Experiment tools`.",
        ),
        after_help: None,
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Write,
    params: &[ID, REQUIRED_REASON],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const SHOW: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Show,
    cli_path: &["show"],
    tool_name: "orbit.experiment.show",
    tool_description: "Show one experiment: its definition, status and current segment, each arm with its weight, overlay and overlay digest, and every event in order with its actor, time and reason. Read-only.",
    cli_about: "Show one experiment with its arms and event log",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[ID],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const LIST_FILTER: &[ParamSpec] = &[both(
    "status",
    ParamType::Enum(STATUSES),
    "Only experiments in this status.",
    CliArgKind::flag("status"),
    "Only this status",
    Redaction::None,
)];

const LIST: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::List,
    cli_path: &["list"],
    tool_name: "orbit.experiment.list",
    tool_description: "List the workspace's experiments, oldest first, with status, mode, current segment and arms. Filter by status. Read-only.",
    cli_about: "List the workspace's experiments",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[LIST_FILTER],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const ASSIGN_PARAMS: &[ParamSpec] = &[
    required(both(
        "task_id",
        ParamType::String,
        "The task to assign.",
        CliArgKind::flag("task"),
        "The task to assign",
        Redaction::None,
    )),
    required(both(
        "arm",
        ParamType::String,
        "The active arm to assign.",
        CliArgKind::flag("arm"),
        "The active arm to assign",
        Redaction::None,
    )),
];

const ASSIGN: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Assign,
    cli_path: &["assign"],
    tool_name: "orbit.experiment.assign",
    tool_description: "Force an unassigned task into an active arm of a running experiment (operator only). Exclusions and rules: the orbit skill's tool-surface-registry.md reference, section `Experiment tools`.",
    cli_about: "Force a task into an active arm of a running experiment (shadow or live)",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[ID, ASSIGN_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

const READOUT_PARAMS: &[ParamSpec] = &[both(
    "metric",
    ParamType::String,
    "Report only this metric; the verdict is still read on the primary metric and guardrails. One of implement_tokens, total_tokens, cost_usd, lead_time, implement_duration, turns_before_first_edit, result_bytes_before_first_edit, first_pass_acceptance, review_repairs, step_recoveries, final_recoveries, failed_checks, merge_conflicts, delivery_done_rate, escaped_regressions, lines_changed, cost_per_line or lead_time_per_line.",
    CliArgKind::flag("metric"),
    "Report only this metric",
    Redaction::None,
)];

const READOUT: OperationSpec<ExperimentVerb> = OperationSpec {
    verb: ExperimentVerb::Readout,
    cli_path: &["readout"],
    tool_name: "orbit.experiment.readout",
    tool_description: "Compare experiment arms read-only: outcomes, intervals, differences, verdict. Details: the orbit skill's tool-surface-registry.md reference, section `Experiment tools`.",
    cli_about: "Show an experiment's per-arm outcomes, intervals and verdict",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[ID, READOUT_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "an experiment id is workspace-local and carries no host prefix",
    ),
};

operation_registry! {
    noun: EXPERIMENT;
    /// The experiment verbs.
    pub enum ExperimentVerb;
    /// Experiment operations in declaration order.
    pub const EXPERIMENT_OPERATIONS;
    {
        /// Define a new draft experiment.
        Create => CREATE,
        /// Edit a draft experiment's definition.
        Update => UPDATE,
        /// Copy an experiment's definition into a new draft.
        Clone => CLONE,
        /// Start a draft experiment.
        Start => START,
        /// Pause a running experiment.
        Pause => PAUSE,
        /// Resume a paused experiment.
        Resume => RESUME,
        /// Change arm weights or retire arms, opening a new segment.
        Reweight => REWEIGHT,
        /// Force a task with no arm assignment, or an explicit_crew exclusion for the experiment, into an active arm.
        Assign => ASSIGN,
        /// Conclude an experiment with the chosen arm, or none.
        Conclude => CONCLUDE,
        /// Abandon an experiment without a conclusion.
        Abandon => ABANDON,
        /// Remove an eligible draft, concluded or abandoned experiment.
        Delete => DELETE,
        /// One experiment with its arms and event log.
        Show => SHOW,
        /// The workspace's experiments.
        List => LIST,
        /// An experiment's per-arm outcomes, intervals, health checks and verdict.
        Readout => READOUT,
    }
}
