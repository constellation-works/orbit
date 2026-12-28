//! The automation operations behind `orbit automation` and the
//! `orbit.automation.*` tools: explaining a condition trigger over live state,
//! or a job's auto-task steps as checked at load, and the operator's audited
//! clear of a stalled condition.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use crate::governance::operation::{
    CliArgKind, CliHelp, Effect, NounSpec, OperationSpec, ParamSpec, ParamType, Redaction,
    ToolOnlyRegistration, UnknownFields, both, operation_registry, required,
};

/// The automation noun's shared declaration.
pub const AUTOMATION: NounSpec<AutomationVerb> = NounSpec {
    cli_name: "automation",
    tool_prefix: "orbit.automation",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "Explain condition-triggered routines and auto-tasks and jobs' auto-task steps, and clear their stalls",
    audit_target_type: "automation",
    audit_target_param: "definition",
    cli_groups: &[],
    operations: AUTOMATION_OPERATIONS,
};

/// Refusal for `orbit.automation.explain` calls that omit `definition`:
/// the accepted forms, plus how to discover auto-task names [ORB-39660].
pub const EXPLAIN_DEFINITION_MISSING_HINT: &str = "missing `definition`: expected \
    `routine:<name>`, `auto-task:<name>`, a bare routine or auto-task name, or \
    `job:<name>`; discover auto-tasks with `orbit.auto_task` (`action: \"list\"`)";

const EXPLAIN_PARAMS: &[ParamSpec] = &[
    required(both(
        "definition",
        ParamType::String,
        "`routine:<name>`, `auto-task:<name>`, a bare routine or auto-task name, or \
         `job:<name>`. List auto-tasks with `orbit.auto_task` (`action: \"list\"`).",
        CliArgKind::Positional,
        "Routine or auto-task name, or job:<name> for a job's auto-task steps",
        Redaction::None,
    )),
    both(
        "subject",
        ParamType::String,
        "Task ID or `workspace`.",
        CliArgKind::flag("subject"),
        "Subject whose clause tree to show (a task ID, or workspace)",
        Redaction::None,
    ),
];

const EXPLAIN: OperationSpec<AutomationVerb> = OperationSpec {
    verb: AutomationVerb::Explain,
    cli_path: &["explain"],
    tool_name: "orbit.automation.explain",
    tool_description: concat!(
        "Explain a routine or auto-task condition, or `job:<name>` steps, against live ",
        "workspace state (read-only). Details: installed Orbit skill ",
        "`references/tool-surface-capability-operations.md`, row `Condition explain`.",
    ),
    cli_about: "Show a condition's matches, closest misses and clause tree over live state, or a job's auto-task steps",
    cli_help: CliHelp {
        long_about: Some(
            "Show a condition's matches, closest misses and clause tree over live state, or a job's auto-task steps.\n\nExplain reads live state without writing. `--subject` evaluates one task separately; `job:<name>` shows resolved auto-task steps without evaluating a wait.\n\nDetails: the installed orbit skill reference `cli-command-details.md`.",
        ),
        after_help: Some(
            "Read-only; job:<name> evaluates no wait.\n\nExamples:\n  orbit automation explain release-prep\n  orbit automation explain routine:release-on-prep-done --subject <task-id> --json\n  orbit automation explain job:release-readiness",
        ),
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Read,
    params: &[EXPLAIN_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CLEAR_STALL_PARAMS: &[ParamSpec] = &[
    required(both(
        "definition",
        ParamType::String,
        "The stalled routine or auto-task: its name, or `routine:<name>` / `auto-task:<name>` when a routine and an auto-task share the name.",
        CliArgKind::Positional,
        "Routine or auto-task name; `routine:` or `auto-task:` prefix when both exist",
        Redaction::None,
    )),
    required(both(
        "reason",
        ParamType::String,
        "Operator explanation, kept in the audit record. Required.",
        CliArgKind::flag("reason"),
        "Why the stall is cleared; kept in the audit record",
        Redaction::None,
    )),
];

const CLEAR_STALL: OperationSpec<AutomationVerb> = OperationSpec {
    verb: AutomationVerb::ClearStall,
    cli_path: &["clear-stall"],
    tool_name: "orbit.automation.clear_stall",
    tool_description: "Clear a condition definition's stall (match_storm, too_many_matches, loop_suspected or oscillating) on the workspace owner, recording the operator, reason and cleared stall in the condition audit. The next clock pass evaluates the condition again; a cause that persists stalls it again.",
    cli_about: "Clear a stalled condition on the workspace owner, audited",
    cli_help: CliHelp {
        long_about: None,
        after_help: Some(
            "Operator only. The stall is cleared under the condition state's generation fence and the audit record is written in the same transaction. Nothing fires here: the next clock pass evaluates the condition, and a cause that persists stalls it again.\n\nExamples:\n  orbit automation clear-stall release-prep --reason \"storm was a bulk import\"",
        ),
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Write,
    params: &[CLEAR_STALL_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

operation_registry! {
    noun: AUTOMATION;
    /// The automation verbs.
    pub enum AutomationVerb;
    /// Automation operations in declaration order.
    pub const AUTOMATION_OPERATIONS;
    {
        /// One condition definition's matches, closest misses and clause tree,
        /// or one job's auto-task steps.
        Explain => EXPLAIN,
        /// Clear a stalled condition, audited.
        ClearStall => CLEAR_STALL,
    }
}
