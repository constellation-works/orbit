//! The auto-task operation registry — every auto-task verb, declared once.
//!
//! Adding a verb is one entry in the `operation_registry!` list below plus its
//! spec const; the compiler then names every surface table that owes a
//! decision about it. Consumer surfaces iterate [`AUTO_TASK`].
//!
//! The CLI and MCP shapes of `add` and `update` differ: MCP takes structured
//! `schedule` and `template` objects, while the CLI takes one flag per field.
//! Those flags are CLI-only parameters (a binding and no MCP description); the
//! CLI surface table composes them into the structured fields before the call.
//!
//! **Every string below is shipped contract.** Tool names and parameter names
//! are the MCP wire; CLI flag spellings and help text are the argv surface.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use crate::governance::operation::{
    CliArgKind, CliHelp, Effect, EnumValue, NounSpec, OperationSpec, ParamSpec, ParamType,
    Redaction, ToolOnlyRegistration, UnknownFields, both, cli_only, defaulted, free_text, mcp_only,
    operation_registry, preserve_empty, required,
};
use crate::governance::task::{
    TASK_COMPLEXITY_VALUES, TASK_PRIORITY_VALUES, TASK_STATUS_VALUES, TASK_TYPE_VALUES,
};
use crate::governance::tool_schema::WORKSPACE_SELECTOR_DESCRIPTION;

/// The auto-task noun.
pub const AUTO_TASK: NounSpec<AutoTaskVerb> = NounSpec {
    cli_name: "auto-task",
    tool_prefix: "orbit.auto_task",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "Define and manage recurring auto-task templates",
    audit_target_type: "auto_task",
    audit_target_param: "name",
    cli_groups: &[],
    operations: AUTO_TASK_OPERATIONS,
};

/// `DedupePolicy` as the CLI offers it. The wire spelling is snake_case
/// (`skip_if_open`); the CLI surface table normalizes before the call.
pub const DEDUPE_VALUES: &[EnumValue] = &[
    EnumValue {
        name: "skip-if-open",
        help: Some(
            "Skip the fire while a previously-created instance is still open, so a stalled backlog never accumulates identical tasks (the default)",
        ),
        aliases: &["skip_if_open"],
        wire_name: Some("skip_if_open"),
    },
    EnumValue::helped(
        "always",
        "Always fire, even if a prior instance is still open",
    ),
];

const TOGGLE_STATE_VALUES: &[EnumValue] = &[EnumValue::plain("on"), EnumValue::plain("off")];

const DELIVERIES_LANDED_HELP: &str = "Delivery trigger as JSON, e.g. branch and threshold";

/// `--granted-tools`: repeatable or comma-separated, as `orbit task` spells it.
const GRANTED_TOOLS_FLAG: CliArgKind = CliArgKind::Flag {
    long: "granted-tools",
    delimiter: Some(','),
    aliases: &["granted-tool"],
    visible_aliases: &[],
    value_name: None,
    multiple: false,
};

const ADD: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Add,
    cli_path: &["add"],
    tool_name: "orbit.auto_task.add",
    tool_description: "Create a recurring auto-task definition. The generic scheduler mints a task from its template on each due slot.",
    cli_about: "Create a new auto-task definition",
    cli_help: CliHelp {
        long_about: None,
        after_help: Some(
            "Minted-task status meanings and lifecycle rules: installed Orbit skill `references/task-fields-projections.md`.\n\nWithout a terminal, name the caller with `ORBIT_AGENT_MODEL=<model>`, `ORBIT_ACTOR=program:<name>`, or `ORBIT_ACTOR=<name>`.",
        ),
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Write,
    params: &[&[
        mcp_only(
            "workspace",
            ParamType::String,
            WORKSPACE_SELECTOR_DESCRIPTION,
            Redaction::None,
        ),
        required(both(
            "name",
            ParamType::String,
            "Unique name ([a-z0-9][a-z0-9_-]*).",
            CliArgKind::flag("name"),
            "Unique name: lowercase letters, digits, `-` or `_`; starts alphanumeric",
            Redaction::None,
        )),
        defaulted(
            free_text(both(
                "description",
                ParamType::String,
                "Chore description.",
                CliArgKind::flag("description"),
                "Describes the definition; tasks take `--body`",
                Redaction::None,
            )),
            "",
        ),
        required(mcp_only(
            "schedule",
            ParamType::Object,
            "One of {cron}, {every_minutes}, {deliveries_landed: {branch, threshold, max_wait_minutes, coverage, owner_machine?, max_items?, retries?, security_policy?}}, or {condition}; coverage is landed_code_review_v1 or scoped_security_review_v1, and security_policy is accepted with either; optional `when` guards cron, every_minutes and deliveries_landed, and a condition takes no guard; `guard_miss` (`wait`|`skip`) requires `when` and applies to cron and every_minutes only.",
            Redaction::None,
        )),
        cli_only(
            "cron",
            ParamType::String,
            CliArgKind::flag("cron"),
            "5-field cron expression (mutually exclusive with `--every-minutes`)",
            Redaction::None,
        ),
        cli_only(
            "every_minutes",
            ParamType::Integer,
            CliArgKind::flag("every-minutes"),
            "Interval in minutes (mutually exclusive with `--cron`)",
            Redaction::None,
        ),
        cli_only(
            "deliveries_landed",
            ParamType::String,
            CliArgKind::flag("deliveries-landed"),
            DELIVERIES_LANDED_HELP,
            Redaction::None,
        ),
        required(mcp_only(
            "template",
            ParamType::Object,
            "{title, description?, acceptance_criteria?, task_type?, tags?, required_tools?, priority?, complexity?, crew?, status?}; provider-neutral.",
            Redaction::None,
        )),
        required(cli_only(
            "title",
            ParamType::String,
            CliArgKind::flag("title"),
            "Title of each minted task",
            Redaction::None,
        )),
        defaulted(
            cli_only(
                "body",
                ParamType::String,
                CliArgKind::flag("body"),
                "Description of each minted task",
                Redaction::None,
            ),
            "",
        ),
        cli_only(
            "criteria",
            ParamType::StringList,
            CliArgKind::flag_with_aliases(
                "acceptance-criteria",
                &["criterion"],
                Some("ACCEPTANCE_CRITERIA"),
            ),
            "Acceptance criterion of each task (repeatable)",
            Redaction::None,
        ),
        defaulted(
            cli_only(
                "task_type",
                ParamType::Enum(TASK_TYPE_VALUES),
                CliArgKind::flag("type"),
                "Task type",
                Redaction::None,
            ),
            "chore",
        ),
        cli_only(
            "tags",
            ParamType::StringList,
            CliArgKind::flag("tag"),
            "Tag for each minted task, beside the provenance tag (repeatable)",
            Redaction::None,
        ),
        cli_only(
            "required_tools",
            ParamType::StringList,
            CliArgKind::Flag {
                long: "required-tools",
                delimiter: Some(','),
                aliases: &["required-tool"],
                visible_aliases: &[],
                value_name: None,
                multiple: false,
            },
            "Exact canonical tool names copied to every minted task",
            Redaction::None,
        ),
        defaulted(
            cli_only(
                "priority",
                ParamType::Enum(TASK_PRIORITY_VALUES),
                CliArgKind::flag("priority"),
                "Priority",
                Redaction::None,
            ),
            "medium",
        ),
        cli_only(
            "complexity",
            ParamType::Enum(TASK_COMPLEXITY_VALUES),
            CliArgKind::flag("complexity"),
            "Complexity copied to every minted task",
            Redaction::None,
        ),
        cli_only(
            "crew",
            ParamType::String,
            CliArgKind::flag("crew"),
            "Crew override for minted tasks",
            Redaction::None,
        ),
        defaulted(
            cli_only(
                "status",
                ParamType::Enum(TASK_STATUS_VALUES),
                CliArgKind::flag("status"),
                "Status each minted task enters",
                Redaction::None,
            ),
            "backlog",
        ),
        defaulted(
            both(
                "dedupe",
                ParamType::Enum(DEDUPE_VALUES),
                "Dedupe policy (default: `skip_if_open`).",
                CliArgKind::flag("dedupe"),
                "Dedupe policy",
                Redaction::None,
            ),
            "skip-if-open",
        ),
        both(
            "granted_tools",
            ParamType::StringList,
            "Operator-granted tools for minted tasks (not in `template`).",
            GRANTED_TOOLS_FLAG,
            "Tools an operator grants each minted task (operator only)",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // Managed workers can ask the owning host to edit its live definitions.
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const LIST: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::List,
    cli_path: &["list"],
    tool_name: "orbit.auto_task.list",
    tool_description: "List auto-task definitions in this workspace. Definitions seeded by a plugin that is switched off here are omitted unless include_inactive_plugins is true.",
    cli_about: "List every auto-task definition in this workspace",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[&[
        cli_only(
            "enabled",
            ParamType::Switch,
            CliArgKind::flag("enabled"),
            "Show only enabled (or, with `--disabled`, only disabled) definitions",
            Redaction::None,
        ),
        cli_only(
            "disabled",
            ParamType::Switch,
            CliArgKind::flag("disabled"),
            "Show only disabled definitions",
            Redaction::None,
        ),
        both(
            "include_inactive_plugins",
            ParamType::Switch,
            "Include definitions whose seeding plugin is off.",
            CliArgKind::Flag {
                long: "include-inactive-plugins",
                delimiter: None,
                aliases: &[],
                visible_aliases: &["all"],
                value_name: None,
                multiple: false,
            },
            "Also list definitions of switched-off plugins",
            Redaction::None,
        ),
        mcp_only(
            "view",
            ParamType::String,
            "Bounded metadata view; requires `workspace` (only value: `bounded`).",
            Redaction::None,
        ),
        mcp_only(
            "offset",
            ParamType::Integer,
            "Bounded list offset.",
            Redaction::None,
        ),
        mcp_only(
            "limit",
            ParamType::Integer,
            "Bounded page size.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const SHOW: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Show,
    cli_path: &["show"],
    tool_name: "orbit.auto_task.show",
    tool_description: "Show a single auto-task definition and persisted delivery diagnostics by name.",
    cli_about: "Show a single definition by name",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[&[
        NAME_PARAM,
        both(
            "preview",
            ParamType::Switch,
            "Preview delivery baseline/source observations without admitting actions.",
            CliArgKind::flag("preview"),
            "Preview the baseline and source observations without admitting actions",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // `list` already returns full definitions to agents.
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const UPDATE: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Update,
    cli_path: &["update"],
    tool_name: "orbit.auto_task.update",
    tool_description: concat!(
        "Update an existing auto-task definition (present fields only), including enabling or ",
        "disabling it. When an edit forks a managed shipped default, the JSON response includes ",
        "`forked` with the fields, effect and restore command.",
    ),
    cli_about: "Update an existing definition (present fields only)",
    cli_help: CliHelp {
        long_about: None,
        after_help: Some(
            "Editing a shipped default outside its settings fields forks it from Orbit releases; the response names the fields, effect and restore command.\n\nMinted-task status meanings and lifecycle rules: installed Orbit skill `references/task-fields-projections.md`.\n\nWithout a terminal, name the caller with `ORBIT_AGENT_MODEL=<model>`, `ORBIT_ACTOR=program:<name>`, or `ORBIT_ACTOR=<name>`.",
        ),
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Write,
    params: &[&[
        mcp_only(
            "waive_batch",
            ParamType::Object,
            "Settled-batch waiver {batch_id, reason} (operator only; no other edits).",
            Redaction::None,
        ),
        NAME_PARAM,
        preserve_empty(free_text(both(
            "description",
            ParamType::String,
            "New description.",
            CliArgKind::flag("description"),
            "New description of the definition; minted tasks use `--body`",
            Redaction::None,
        ))),
        mcp_only(
            "schedule",
            ParamType::Object,
            "Replacement schedule (same shape as `add`).",
            Redaction::None,
        ),
        cli_only(
            "cron",
            ParamType::String,
            CliArgKind::flag("cron"),
            "New 5-field cron expression; excludes `--every-minutes`",
            Redaction::None,
        ),
        cli_only(
            "every_minutes",
            ParamType::Integer,
            CliArgKind::flag("every-minutes"),
            "New interval in minutes (mutually exclusive with `--cron`)",
            Redaction::None,
        ),
        cli_only(
            "deliveries_landed",
            ParamType::String,
            CliArgKind::flag("deliveries-landed"),
            DELIVERIES_LANDED_HELP,
            Redaction::None,
        ),
        mcp_only(
            "template",
            ParamType::Object,
            "Replacement template (same fields as `add`).",
            Redaction::None,
        ),
        both(
            "dedupe",
            ParamType::Enum(DEDUPE_VALUES),
            "Dedupe policy.",
            CliArgKind::flag("dedupe"),
            "New dedupe policy",
            Redaction::None,
        ),
        preserve_empty(cli_only(
            "title",
            ParamType::String,
            CliArgKind::flag("title"),
            "New task title",
            Redaction::None,
        )),
        preserve_empty(cli_only(
            "body",
            ParamType::String,
            CliArgKind::flag("body"),
            "New description of each minted task",
            Redaction::None,
        )),
        cli_only(
            "criteria",
            ParamType::StringList,
            CliArgKind::flag_with_aliases(
                "acceptance-criteria",
                &["criterion"],
                Some("ACCEPTANCE_CRITERIA"),
            ),
            "Replace each task's criteria (repeatable)",
            Redaction::None,
        ),
        cli_only(
            "task_type",
            ParamType::Enum(TASK_TYPE_VALUES),
            CliArgKind::flag("type"),
            "New task type",
            Redaction::None,
        ),
        cli_only(
            "tags",
            ParamType::StringList,
            CliArgKind::flag("tag"),
            "Replace tags. Repeat for multiple",
            Redaction::None,
        ),
        // One comma-separated value, where an empty value clears the list.
        preserve_empty(cli_only(
            "required_tools",
            ParamType::String,
            CliArgKind::flag("required-tools"),
            "Replace the tools minted tasks require (empty clears)",
            Redaction::None,
        )),
        cli_only(
            "priority",
            ParamType::Enum(TASK_PRIORITY_VALUES),
            CliArgKind::flag("priority"),
            "New priority",
            Redaction::None,
        ),
        cli_only(
            "complexity",
            ParamType::Enum(TASK_COMPLEXITY_VALUES),
            CliArgKind::flag("complexity"),
            "Assessed complexity for minted tasks",
            Redaction::None,
        ),
        cli_only(
            "crew",
            ParamType::String,
            CliArgKind::flag("crew"),
            "New crew override",
            Redaction::None,
        ),
        cli_only(
            "status",
            ParamType::Enum(TASK_STATUS_VALUES),
            CliArgKind::flag("status"),
            "New minted-task status",
            Redaction::None,
        ),
        cli_only(
            "waive_batch_id",
            ParamType::String,
            CliArgKind::Flag {
                long: "waive-batch",
                delimiter: None,
                aliases: &[],
                visible_aliases: &[],
                value_name: Some("WAIVE_BATCH"),
                multiple: false,
            },
            "Waive a settled failed delivery batch, retaining its coverage gap",
            Redaction::None,
        ),
        cli_only(
            "waiver_reason",
            ParamType::String,
            CliArgKind::flag("waiver-reason"),
            "Required explanation for a batch waiver",
            Redaction::None,
        ),
        mcp_only(
            "enabled",
            ParamType::Boolean,
            "Enable (`true`) or disable (`false`; operator only on a shipped review).",
            Redaction::None,
        ),
        mcp_only(
            "expected_enabled",
            ParamType::Boolean,
            "CAS expected `enabled` state (operator + `workspace`; no other edits).",
            Redaction::None,
        ),
        mcp_only(
            "workspace",
            ParamType::String,
            WORKSPACE_SELECTOR_DESCRIPTION,
            Redaction::None,
        ),
        both(
            "adopt_bundled_contract",
            ParamType::Switch,
            "Append omitted bundled contract; no other edits.",
            CliArgKind::flag("adopt-bundled-contract"),
            "Append the bundled contract this body omits; keep other fields",
            Redaction::None,
        ),
        preserve_empty(both(
            "granted_tools",
            ParamType::StringList,
            "Replacement operator-granted tools (empty clears).",
            GRANTED_TOOLS_FLAG,
            "Replace granted tools (operator only; empty clears)",
            Redaction::None,
        )),
        // The CLI's field-scoped template edit, composed from its flags. Not
        // advertised: MCP replaces the whole `template` instead.
        ParamSpec {
            name: "template_patch",
            aliases: &[],
            param_type: ParamType::Object,
            required: false,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: None,
            cli: None,
        },
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const TOGGLE: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Toggle,
    // Two commands make this call; see `toggle_command`.
    cli_path: &[],
    tool_name: "orbit.auto_task.toggle",
    tool_description: "Enable or disable an auto-task definition (the kill-switch; not a delete).",
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        NAME_PARAM,
        required(mcp_only(
            "state",
            ParamType::Enum(TOGGLE_STATE_VALUES),
            "`on` enables the definition; `off` disables it (preserved, not deleted). Required.",
            Redaction::None,
        )),
        mcp_only(
            "dry_run",
            ParamType::Switch,
            "With `on` for a condition definition: list the subjects enabling would baseline or fire, and whether `max_matches` refuses it, without enabling anything.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // Agents enable or disable through `orbit.auto_task.update`'s `enabled`.
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const DELETE: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Delete,
    cli_path: &["remove"],
    tool_name: "orbit.auto_task.delete",
    tool_description: "Delete an auto-task definition with its scheduler cursor and delivery consumer state; a deleted shipped default stays out of later reseeds. Refused while a minted task is open unless `force` is true.",
    cli_about: "Remove a definition with its scheduler cursor and delivery consumer state",
    cli_help: CliHelp {
        long_about: Some(
            "Remove a definition with its scheduler cursor and delivery consumer state; a removed shipped default stays out of later reseeds",
        ),
        ..CliHelp::NONE
    },
    effect: Effect::Write,
    params: &[&[
        NAME_PARAM,
        both(
            "reason",
            ParamType::String,
            "Why the definition is deleted, kept in the audit record.",
            CliArgKind::flag("reason"),
            "Why the definition is removed, kept in the audit record",
            Redaction::None,
        ),
        both(
            "force",
            ParamType::Switch,
            "Delete even while a minted task is open or a delivery action is executing. The open tasks stay as they are.",
            CliArgKind::flag("force"),
            "Remove even with a minted task open or an action executing; open tasks stay",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // Destructive administration stays off MCP.
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const RESTORE: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Restore,
    cli_path: &["restore"],
    tool_name: "orbit.auto_task.restore",
    tool_description: "Reinstate a deleted shipped auto-task default with its shipped content, disabled as shipped.",
    cli_about: "Reinstate a removed shipped default with its shipped content",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[required(both(
        "name",
        ParamType::String,
        "Shipped default name. Required.",
        CliArgKind::Positional,
        "Shipped default name",
        Redaction::None,
    ))]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const MINT: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Mint,
    cli_path: &["mint"],
    tool_name: "orbit.auto_task.mint",
    tool_description: "Mint one task now from an auto-task definition. Unconditional: the schedule, dedupe policy, and enabled flag are ignored, and the scheduler's own cursor is left untouched.",
    cli_about: "Mint a task from a definition now (ignores schedule, dedupe, and `enabled`; leaves the scheduler cursor untouched)",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        NAME_PARAM,
        mcp_only(
            "workspace",
            ParamType::String,
            WORKSPACE_SELECTOR_DESCRIPTION,
            Redaction::None,
        ),
        mcp_only(
            "acknowledge_unconditional",
            ParamType::Boolean,
            "True acknowledges unconditional mint (operator only).",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const RECOVER: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Recover,
    cli_path: &["recover"],
    tool_name: "orbit.auto_task.recover",
    tool_description: "Preview or apply the audited recovery for a delivery consumer stalled by a settings change or a rebased branch. Retains all coverage debt; without `reason` it only previews.",
    cli_about: "Preview or apply the audited recovery for a delivery consumer stalled by a settings change (retains all coverage debt)",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        NAME_PARAM,
        both(
            "adopt_settings",
            ParamType::Switch,
            "Adopt the definition's current settings, retaining every pending, unresolved and accepted fact.",
            CliArgKind::flag("adopt-settings"),
            "Adopt the definition's current settings; keep every recorded fact",
            Redaction::None,
        ),
        both(
            "reissue_action",
            ParamType::Switch,
            "Reissue the settled action that closed without accepted evidence, as a new task over its existing frozen obligations.",
            CliArgKind::flag("reissue-action"),
            "Reissue the settled action that closed without evidence, as a new task",
            Redaction::None,
        ),
        both(
            "replay_history",
            ParamType::Switch,
            "Prove and reconcile a content-preserving branch rebase. Cannot be combined with `adopt_settings` or `reissue_action`.",
            CliArgKind::flag("replay-history"),
            "Reconcile a content-preserving rebase; previews without `--reason`",
            Redaction::None,
        ),
        both(
            "reason",
            ParamType::String,
            "Operator explanation, retained in the recovery audit record. Required to apply.",
            CliArgKind::flag("reason"),
            "Why, for the audit record; required to apply a recovery",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const RESET: AutoTaskOperation = AutoTaskOperation {
    verb: AutoTaskVerb::Reset,
    cli_path: &["reset"],
    tool_name: "orbit.auto_task.reset",
    tool_description: "Preview or apply the audited reset of a delivery consumer: forget its coverage debt and re-baseline at the branch head. Without `reason` it only previews.",
    cli_about: "Preview or apply the audited reset of a delivery consumer: forget its coverage debt and re-baseline at the branch head",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        NAME_PARAM,
        both(
            "reason",
            ParamType::String,
            "Operator explanation, retained in the audit record. Required to apply.",
            CliArgKind::flag("reason"),
            "Why, for the audit record; without it the command only previews",
            Redaction::None,
        ),
        both(
            "force",
            ParamType::Switch,
            "Reset even while an action is executing. The admitted task or run is abandoned, not cancelled.",
            CliArgKind::flag("force"),
            "Reset even while an action executes; its task or run is abandoned",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

/// The positional definition name most verbs take.
const NAME_PARAM: ParamSpec = required(both(
    "name",
    ParamType::String,
    "Definition name.",
    CliArgKind::Positional,
    "Definition name",
    Redaction::None,
));

operation_registry! {
    noun: AUTO_TASK;
    /// Every verb the auto-task noun supports.
    ///
    /// The join between the spec table here and the handler table in
    /// `orbit-core`: a new variant fails to compile in every exhaustive
    /// surface table until the verb is wired.
    pub enum AutoTaskVerb;
    /// The auto-task operations, in `orbit auto-task --help` order. Within a
    /// spec, parameter order is the order both `--help` and the MCP tool schema
    /// list parameters.
    pub const AUTO_TASK_OPERATIONS;
    {
        /// Create a definition.
        Add => ADD,
        /// List definitions.
        List => LIST,
        /// Show one definition.
        Show => SHOW,
        /// Update a definition.
        Update => UPDATE,
        /// Enable or disable a definition.
        Toggle => TOGGLE,
        /// Delete a definition.
        Delete => DELETE,
        /// Reinstate a deleted shipped default.
        Restore => RESTORE,
        /// Mint a task from a definition now.
        Mint => MINT,
        /// Recover a stalled delivery consumer.
        Recover => RECOVER,
        /// Reset a delivery consumer.
        Reset => RESET,
    }
}

/// The `orbit auto-task` command that makes the toggle call `input`, named by
/// its `state`. `None` when `state` is missing or neither `on` nor `off`.
pub fn toggle_command(input: &serde_json::Value) -> Option<&'static str> {
    match input.get("state")?.as_str()? {
        "on" => Some("enable"),
        "off" => Some("disable"),
        _ => None,
    }
}

/// An auto-task operation specification.
pub type AutoTaskOperation = OperationSpec<AutoTaskVerb>;
