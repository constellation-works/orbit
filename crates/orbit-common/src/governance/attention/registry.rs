use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use crate::governance::operation::{
    CliArgKind, CliHelp, Description, Effect, EnumValue, NounSpec, OperationSpec, ParamType,
    Redaction, ToolOnlyRegistration, UnknownFields, both, mcp_only, operation_registry,
};

/// The environment variable a shell reads its attention wait grant from.
/// A flag would put the token in the process list.
pub use crate::env_vars::ORBIT_ATTENTION_WAIT_TOKEN as ATTENTION_WAIT_TOKEN_ENV;

/// The MCP client name the federated aggregator initializes its hops with.
/// A destination honours `candidate_read` only from a session that names it.
pub const ATTENTION_AGGREGATOR_CLIENT: &str = "orbit-federated-mux";

/// Attention's root CLI and tool declaration.
pub const ATTENTION: NounSpec<AttentionVerb> = NounSpec {
    cli_name: "attention",
    tool_prefix: "orbit.attention",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "List what waits on an operator",
    audit_target_type: "attention",
    audit_target_param: "",
    cli_groups: &[],
    operations: ATTENTION_OPERATIONS,
};

const KINDS: &[EnumValue] = &[
    EnumValue::plain("pilot_warning"),
    EnumValue::plain("pilot_hold"),
    EnumValue::plain("blocked"),
    EnumValue::plain("decision_open"),
    EnumValue::plain("review_waiting"),
    EnumValue::plain("review_delivery_stalled"),
    EnumValue::plain("merge_settlement_refused"),
    EnumValue::plain("run_failed"),
    EnumValue::plain("run_stuck"),
    EnumValue::plain("claim_stale"),
    EnumValue::plain("delivery_stale_base"),
    EnumValue::plain("ci_red"),
    EnumValue::plain("friction_untriaged"),
    EnumValue::plain("host_unhealthy"),
    EnumValue::plain("notice_open"),
    EnumValue::plain("resident_stalled"),
    EnumValue::plain("routine_tripped"),
    EnumValue::plain("drain_paused"),
    EnumValue::plain("drain_breaker_open"),
    EnumValue::plain("held_ready"),
    EnumValue::plain("provider_limit_wait"),
    EnumValue::plain("final_recovery_wait"),
    EnumValue::plain("parked_lock"),
    EnumValue::plain("act_open"),
    EnumValue::plain("act_failed"),
];

const AWAITS: &[EnumValue] = &[
    EnumValue::helped("operator", "an act only an operator or a person can do"),
    EnumValue::helped("agent", "an agent or Orbit settles it"),
    EnumValue::helped("held", "held on purpose"),
];

const SEVERITIES: &[EnumValue] = &[
    EnumValue::plain("low"),
    EnumValue::plain("medium"),
    EnumValue::plain("high"),
    EnumValue::plain("critical"),
];

const VIEWS: &[EnumValue] = &[EnumValue::plain("full"), EnumValue::plain("short")];

const QUERY: OperationSpec<AttentionVerb> = OperationSpec {
    verb: AttentionVerb::Query,
    cli_path: &["query"],
    tool_name: "orbit.attention",
    tool_description: concat!(
        "List waits and next actions. ",
        "Check degraded before trusting an empty result. ",
        "See the Orbit skill's `references/attention-reading.md`.",
    ),
    cli_about: "List what waits on an operator",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[&[
        both(
            "workspace",
            ParamType::StringList,
            "Workspaces; conflicts with `all`.",
            CliArgKind::flag("workspace"),
            "Registered workspaces (repeatable; conflicts with --all)",
            Redaction::None,
        ),
        both(
            "all",
            ParamType::Switch,
            "All active workspaces.",
            CliArgKind::flag("all"),
            "Read every active workspace on this host and every registered host",
            Redaction::None,
        ),
        both(
            "host",
            ParamType::StringList,
            "Host names or IDs.",
            CliArgKind::flag("host"),
            "Host name or machine id (repeatable); narrows which hosts are read",
            Redaction::None,
        ),
        both(
            "kind",
            ParamType::EnumList(KINDS),
            "Include kinds.",
            CliArgKind::flag("kind"),
            "Include kinds (repeatable)",
            Redaction::None,
        ),
        both(
            "exclude_kind",
            ParamType::EnumList(KINDS),
            "Exclude kinds.",
            CliArgKind::flag("exclude-kind"),
            "Exclude kinds (repeatable)",
            Redaction::None,
        ),
        both(
            "awaits",
            ParamType::EnumList(AWAITS),
            "Who settles: operator, agent or held.",
            CliArgKind::flag("awaits"),
            "Who the item waits for (repeatable)",
            Redaction::None,
        ),
        both(
            "severity",
            ParamType::Enum(SEVERITIES),
            "Min severity.",
            CliArgKind::flag("severity"),
            "Minimum severity",
            Redaction::None,
        ),
        both(
            "status",
            ParamType::StringList,
            "Task statuses.",
            CliArgKind::flag("status"),
            "Task lifecycle states (repeatable)",
            Redaction::None,
        ),
        both(
            "tag",
            ParamType::StringList,
            "Task tags.",
            CliArgKind::flag("tag"),
            "Task tags (repeatable)",
            Redaction::None,
        ),
        both(
            "task",
            ParamType::StringList,
            "Task IDs.",
            CliArgKind::flag("task"),
            "Task ids (repeatable)",
            Redaction::None,
        ),
        both(
            "crew",
            ParamType::StringList,
            "Assigned crews.",
            CliArgKind::flag("crew"),
            "Assigned crews (repeatable)",
            Redaction::None,
        ),
        both(
            "orchestrator",
            ParamType::StringList,
            "Orchestrators.",
            CliArgKind::flag("orchestrator"),
            "Attributed orchestrators (repeatable)",
            Redaction::None,
        ),
        both(
            "older_than",
            ParamType::String,
            "Min age (e.g. 90m, 36h, 3d).",
            CliArgKind::flag("older-than"),
            "Minimum age, such as 90m, 36h or 3d",
            Redaction::None,
        ),
        both(
            "since",
            ParamType::String,
            "Prior response cursor.",
            CliArgKind::flag("since"),
            "Prior response's opaque cursor; a bad one restarts the list",
            Redaction::None,
        ),
        both(
            "limit",
            ParamType::Integer,
            "Limit 1-500 (default 100).",
            CliArgKind::flag("limit"),
            "Public response limit, 1–500 (default 100)",
            Redaction::None,
        ),
        mcp_only(
            "view",
            ParamType::Enum(VIEWS),
            "View: full or short.",
            Redaction::None,
        ),
        mcp_only(
            "wait_grant",
            ParamType::Boolean,
            "Mint `orbit attention wait` token.",
            Redaction::None,
        ),
        {
            let mut param = mcp_only("candidate_read", ParamType::Boolean, "", Redaction::None);
            param.mcp_description = Some(Description::Unadvertised);
            param
        },
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

operation_registry! {
    noun: ATTENTION;
    /// Attention operations.
    pub enum AttentionVerb;
    /// Shared attention operation registry.
    pub const ATTENTION_OPERATIONS;
    {
        /// Derive current operator waits.
        Query => QUERY,
    }
}
