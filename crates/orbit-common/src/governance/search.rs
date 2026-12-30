//! The shared lexical search operation. Reindex is local maintenance and has no tool.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use crate::governance::operation::{
    CliArgKind, CliHelp, Effect, EnumValue, NounSpec, OperationSpec, ParamType, Redaction,
    ToolOnlyRegistration, UnknownFields, aliased, both, defaulted, operation_registry,
    preserve_empty,
};

const ABOUT: &str = "Search tasks, frictions and decision requests";

/// Search's shared declaration; its CLI binds the query at the noun root.
pub const SEARCH: NounSpec<SearchVerb> = NounSpec {
    cli_name: "search",
    tool_prefix: "orbit.search",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: ABOUT,
    audit_target_type: "search",
    audit_target_param: "",
    cli_groups: &[],
    operations: SEARCH_OPERATIONS,
};

const KINDS: &[EnumValue] = &[
    EnumValue::plain("task"),
    EnumValue::plain("friction"),
    EnumValue::plain("decision"),
    EnumValue::plain("all"),
];

const QUERY: OperationSpec<SearchVerb> = OperationSpec {
    verb: SearchVerb::Query,
    cli_path: &["query"],
    tool_name: "orbit.search",
    tool_description: concat!(
        "Search tasks, frictions and decisions using lexical matching. ",
        "Listings and filters: the orbit skill's search.md reference.",
    ),
    cli_about: ABOUT,
    cli_help: CliHelp {
        long_about: None,
        after_help: Some(concat!(
            "Forms:\n  orbit search <query>\n  orbit search reindex\n\n",
            "Default statuses (pass --all for every status):\n",
            "  Tasks: proposed, backlog, in-progress, review, blocked\n",
            "  Frictions: open; decisions: answered",
        )),
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Read,
    params: &[&[
        preserve_empty(both(
            "query",
            ParamType::String,
            "Search terms (optional if `kind: friction`).",
            CliArgKind::Positional,
            "Search terms: tasks match non-adjacent terms, frictions a substring",
            Redaction::None,
        )),
        defaulted(
            both(
                "kind",
                ParamType::Enum(KINDS),
                "Corpus kind (default: all).",
                flag("kind"),
                "Corpus kind",
                Redaction::None,
            ),
            "all",
        ),
        defaulted(
            both(
                "limit",
                ParamType::Integer,
                "Max results, <=1000. Omitted or 0 uses the default: 10, or 1000 for a friction listing (`kind: friction` with no `query`).",
                flag("limit"),
                "Maximum total results, across all kinds",
                Redaction::None,
            ),
            "10",
        ),
        aliased(
            both(
                "tag",
                ParamType::StringList,
                "AND-filter by tag.",
                list_flag("tag", Some("TAGS")),
                "Filter by tag (AND); decision requests carry none",
                Redaction::None,
            ),
            &["tags"],
        ),
        aliased(
            both(
                "exclude_tag",
                ParamType::StringList,
                "Drop hits carrying any listed tag; `ns:*` drops a namespace.",
                list_flag("exclude-tag", Some("TAGS")),
                "Drop results carrying any of these tags",
                Redaction::None,
            ),
            &["exclude_tags"],
        ),
        both(
            "all",
            ParamType::Switch,
            "Include all statuses.",
            flag("all"),
            "Include every status for the queried kind",
            Redaction::None,
        ),
        aliased(
            both(
                "status",
                ParamType::StringList,
                "Per-kind status tokens (e.g. `task:open`).",
                list_flag("status", None),
                "Explicit per-kind status override, e.g. task:open,friction:open",
                Redaction::None,
            ),
            &["statuses"],
        ),
        aliased(
            both(
                "workspaces",
                ParamType::StringList,
                "Extra workspaces; refused in managed runs.",
                list_flag("workspaces", Some("SELECTOR")),
                "Also search this registered workspace (repeat or comma-separate)",
                Redaction::None,
            ),
            &["workspace_scope"],
        ),
        aliased(
            both(
                "all_workspaces",
                ParamType::Switch,
                "Search all workspaces; refused in managed runs.",
                flag("all-workspaces"),
                "Search this machine's active workspaces; overrides `--workspaces`",
                Redaction::None,
            ),
            &["allWorkspaces"],
        ),
        both(
            "scope",
            ParamType::String,
            "Friction scope: workspace or shared.",
            flag("scope"),
            "Friction scope: workspace or shared",
            Redaction::None,
        ),
        both(
            "origin",
            ParamType::String,
            "Friction origin workspace.",
            flag("origin"),
            "Filter friction by origin workspace",
            Redaction::None,
        ),
        both(
            "applies_to",
            ParamType::String,
            "Friction applicability workspace.",
            flag("applies-to"),
            "Filter friction by workspace applicability",
            Redaction::None,
        ),
        both(
            "offset",
            ParamType::Integer,
            "Skip this many friction matches.",
            flag("offset"),
            "Skip this many friction matches",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

operation_registry! {
    noun: SEARCH;
    /// The shared search verbs.
    pub enum SearchVerb;
    /// Search operations in declaration order.
    pub const SEARCH_OPERATIONS;
    {
        /// Lexical task, friction and decision query (including tool-only friction listings).
        Query => QUERY,
    }
}

const fn flag(long: &'static str) -> CliArgKind {
    CliArgKind::flag(long)
}

const fn list_flag(long: &'static str, value_name: Option<&'static str>) -> CliArgKind {
    CliArgKind::Flag {
        long,
        delimiter: Some(','),
        aliases: &[],
        visible_aliases: &[],
        value_name,
        multiple: false,
    }
}

/// Preserve the search handler's legacy string booleans before generic type validation.
pub fn normalize_legacy_input(input: &mut serde_json::Value) {
    for name in ["all", "all_workspaces", "allWorkspaces"] {
        let value = input
            .get(name)
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| match raw.trim().to_ascii_lowercase().as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            });
        if let Some(value) = value {
            input[name] = serde_json::Value::Bool(value);
        }
    }
}
