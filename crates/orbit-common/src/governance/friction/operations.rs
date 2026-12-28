//! The friction operation registry — every friction verb, declared once.
//!
//! Adding a friction verb is one entry in the `operation_registry!` list
//! below plus its spec const. The compiler then names every surface table that
//! owes a decision about it: the handler in `orbit-core`, the CLI renderer, and
//! any other exhaustive per-verb table. Consumer surfaces iterate [`FRICTION`].
//!
//! **Every string below is shipped contract.** Tool names and parameter names
//! are the MCP wire; CLI flag spellings and help text are the argv surface.
//! Changing one is a consumer-visible break, not a rename.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use super::title::FRICTION_TITLE_MAX_CHARS;
use crate::governance::operation::{
    CliArgKind, CliBinding, CliHelp, Description, Effect, NounSpec, OperationSpec, ParamSpec,
    ParamType, RETIRED_AGENT_FIELD, Redaction, ToolOnlyRegistration, UnknownFields,
    operation_registry,
};

/// The friction noun.
pub const FRICTION: NounSpec<FrictionVerb> = NounSpec {
    cli_name: "friction",
    tool_prefix: "orbit.friction",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "Report, list, and triage friction records",
    audit_target_type: "friction",
    audit_target_param: "id",
    cli_groups: &[],
    operations: FRICTION_OPERATIONS,
};

/// Opt-in `friction.list` response mode that returns records and guidance.
pub const FRICTION_LIST_RESPONSE_MODE_WITH_NOTES: &str = "with_notes";

const ADD: FrictionOperation = FrictionOperation {
    verb: FrictionVerb::Add,
    cli_path: &["add"],
    tool_name: "orbit.friction.add",
    tool_description: "Append a friction report",
    cli_about: "Append a friction report",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        ParamSpec {
            name: "body",
            aliases: &["description"],
            param_type: ParamType::String,
            required: true,
            preserve_empty: false,
            default: None,
            redact: Redaction::FreeText,
            mcp_description: Some(Description::Static("Markdown friction description.")),
            cli: Some(CliBinding {
                kind: flag("body"),
                help: BODY_HELP,
                required: false,
            }),
        },
        ParamSpec {
            name: "title",
            aliases: &[],
            param_type: ParamType::String,
            required: false,
            preserve_empty: false,
            default: None,
            redact: Redaction::FreeText,
            mcp_description: Some(ADD_TITLE_HELP),
            cli: Some(CliBinding {
                kind: flag("title"),
                help: ADD_TITLE_CLI_HELP,
                required: false,
            }),
        },
        ParamSpec {
            name: "tags",
            aliases: &["tag"],
            param_type: ParamType::StringList,
            required: false,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(Description::Computed(add_tags_description)),
            cli: Some(CliBinding {
                kind: CliArgKind::Flag {
                    long: "tag",
                    delimiter: Some(','),
                    aliases: &[],
                    visible_aliases: &[],
                    value_name: None,
                    multiple: false,
                },
                help: Description::Static(
                    "Friction taxonomy tag; repeat or comma-separate for multiple tags",
                ),
                required: false,
            }),
        },
        ParamSpec {
            name: "during_task",
            aliases: &["task_id"],
            param_type: ParamType::String,
            required: false,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(Description::Static(
                "Task ID being worked on (unknown ID refused).",
            )),
            cli: Some(CliBinding {
                kind: flag("during-task"),
                help: DURING_TASK_HELP,
                required: false,
            }),
        },
        ParamSpec {
            name: "model",
            aliases: &[],
            param_type: ParamType::String,
            required: true,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: None,
            cli: Some(CliBinding {
                kind: flag("model"),
                help: Description::Static(
                    "Agent family to attribute: codex, claude, gemini, grok or muse",
                ),
                required: false,
            }),
        },
    ]],
    at_least_one_of: &[],
    retired_fields: &[RETIRED_AGENT_FIELD],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const READ_SCOPE: &[ParamSpec] = &[
    text_param(
        "scope",
        "Read the current workspace or shared authorized workspaces",
        Redaction::None,
    ),
    text_param(
        "origin",
        "Filter by the workspace where the report was filed",
        Redaction::None,
    ),
    ParamSpec {
        cli: Some(CliBinding {
            kind: flag("applies-to"),
            help: Description::Static("Filter by workspace applicability"),
            required: false,
        }),
        ..text_param(
            "applies_to",
            "Filter by workspace applicability",
            Redaction::None,
        )
    },
];

const LIST: FrictionOperation = FrictionOperation {
    verb: FrictionVerb::List,
    cli_path: &["list"],
    tool_name: "orbit.friction.list",
    tool_description: "List friction records. Returns a JSON record array by default. Set `response_mode` to `with_notes` for a stable `{records, notes}` object.",
    cli_about: "List friction records",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[
        READ_SCOPE,
        &[
            text_param("model", "Optional model filter", Redaction::None),
            defaulted(
                text_param(
                    "status",
                    "Status filter: open, triaged or resolved, comma-separated for several, or `all` for every status. Omitted, every status is listed",
                    Redaction::None,
                ),
                "open,triaged",
                "open, triaged, resolved (comma-separated) or all",
            ),
            text_param("tag", "Optional tag filter", Redaction::None),
            text_param(
                "month",
                "Optional YYYY-MM month filter for reported records",
                Redaction::None,
            ),
            text_param(
                "q",
                "Optional case-insensitive query over id, model, tags, status, task, body",
                Redaction::None,
            ),
            text_param(
                "from",
                "Optional RFC3339 lower bound for created_at",
                Redaction::None,
            ),
            text_param(
                "to",
                "Optional RFC3339 upper bound for created_at",
                Redaction::None,
            ),
            count_param("limit", "Optional maximum number of records to return"),
            count_param("offset", "Optional number of records to skip"),
            defaulted(
                text_param(
                    "order",
                    "Creation-time order: `oldest` or `newest` first. Omitted, oldest first",
                    Redaction::None,
                ),
                "newest",
                "Creation-time order: oldest or newest first",
            ),
            ParamSpec {
                name: "response_mode",
                aliases: &[],
                param_type: ParamType::String,
                required: false,
                preserve_empty: false,
                default: None,
                redact: Redaction::None,
                mcp_description: Some(Description::Static(
                    "Optional response shape: `with_notes` returns `{records, notes}`; omit for the legacy record array",
                )),
                cli: None,
            },
        ],
    ],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // Agents list frictions through `orbit.search` with `kind: friction` and
    // no query; this verb backs the CLI listing and the dashboard.
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const SHOW: FrictionOperation = FrictionOperation {
    verb: FrictionVerb::Show,
    cli_path: &["show"],
    tool_name: "orbit.friction.show",
    tool_description: "Fetch a single friction record by id",
    cli_about: "Show a single friction record",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[&[BARE_ID_PARAM]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // `list` already returns the record bodies an agent needs; fetching one by
    // id is a human/dashboard follow-up and stays on the CLI surface.
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a friction id is workspace-local and carries no host prefix",
    ),
};

const STATS: FrictionOperation = FrictionOperation {
    verb: FrictionVerb::Stats,
    cli_path: &["stats"],
    tool_name: "orbit.friction.stats",
    tool_description: "Compute friction rates from the friction and task stores",
    cli_about: "Compute friction rates",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[
        READ_SCOPE,
        &[
            text_param(
                "month",
                "Optional YYYY-MM reporting and completion period",
                Redaction::None,
            ),
            text_param(
                "from",
                "Optional RFC3339 lower bound for the reporting and completion period",
                Redaction::None,
            ),
            text_param(
                "to",
                "Optional RFC3339 upper bound for the reporting and completion period",
                Redaction::None,
            ),
        ],
    ],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const TAGS: FrictionOperation = FrictionOperation {
    verb: FrictionVerb::Tags,
    cli_path: &["tags"],
    tool_name: "orbit.friction.tags",
    tool_description: "List configured friction taxonomy tags",
    cli_about: "List configured friction taxonomy tags",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // The taxonomy is already spelled out in the `add`/`update` tag parameter
    // descriptions, so a separate advertised lookup earns nothing.
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const UPDATE: FrictionOperation = FrictionOperation {
    verb: FrictionVerb::Update,
    cli_path: &["update"],
    tool_name: "orbit.friction.update",
    tool_description: concat!(
        "Update triage metadata for a friction record or re-home it with `rehome_to`. ",
        "Re-homing rules: the orbit skill's friction-lifecycle.md reference, section ",
        "`Re-homing a friction to its owning workspace`.",
    ),
    cli_about: "Update triage metadata for a friction record",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        ParamSpec {
            name: "id",
            aliases: &[],
            param_type: ParamType::String,
            required: true,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(FRICTION_ID_HELP),
            cli: Some(CliBinding {
                kind: CliArgKind::Positional,
                help: FRICTION_ID_HELP,
                required: false,
            }),
        },
        ParamSpec {
            name: "status",
            aliases: &[],
            param_type: ParamType::String,
            required: false,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(Description::Static("open, triaged, or resolved.")),
            cli: Some(CliBinding {
                kind: flag("status"),
                help: Description::Static("Optional status: open, triaged, or resolved"),
                required: false,
            }),
        },
        ParamSpec {
            name: "tags",
            aliases: &["tag"],
            param_type: ParamType::StringList,
            required: false,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(Description::Computed(update_tags_description)),
            cli: Some(CliBinding {
                kind: CliArgKind::Flag {
                    long: "tag",
                    delimiter: Some(','),
                    aliases: &[],
                    visible_aliases: &[],
                    value_name: None,
                    multiple: false,
                },
                help: Description::Static(
                    "Optional replacement taxonomy tag; repeat or comma-separate for multiple tags",
                ),
                required: false,
            }),
        },
        ParamSpec {
            name: "body",
            aliases: &[],
            param_type: ParamType::String,
            required: false,
            preserve_empty: false,
            default: None,
            redact: Redaction::FreeText,
            mcp_description: Some(Description::Static("Replacement markdown body.")),
            cli: Some(CliBinding {
                kind: flag("body"),
                help: UPDATE_BODY_HELP,
                required: false,
            }),
        },
        ParamSpec {
            name: "rehome_to",
            aliases: &[],
            param_type: ParamType::String,
            required: false,
            preserve_empty: true,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(REHOME_TO_HELP),
            cli: Some(CliBinding {
                kind: flag("rehome-to"),
                help: REHOME_TO_CLI_HELP,
                required: false,
            }),
        },
        ParamSpec {
            name: "move",
            aliases: &[],
            param_type: ParamType::Boolean,
            required: false,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(MOVE_HELP),
            cli: Some(CliBinding {
                kind: flag("move"),
                help: MOVE_CLI_HELP,
                required: false,
            }),
        },
        ParamSpec {
            name: "title",
            aliases: &[],
            param_type: ParamType::String,
            required: false,
            preserve_empty: true,
            default: None,
            redact: Redaction::FreeText,
            mcp_description: Some(UPDATE_TITLE_HELP),
            cli: Some(CliBinding {
                kind: flag("title"),
                help: UPDATE_TITLE_CLI_HELP,
                required: false,
            }),
        },
    ]],
    at_least_one_of: &["status", "tags", "body", "title", "rehome_to"],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a friction id is workspace-local and carries no host prefix",
    ),
};

const RESOLVE: FrictionOperation = FrictionOperation {
    verb: FrictionVerb::Resolve,
    cli_path: &["resolve"],
    tool_name: "orbit.friction.resolve",
    tool_description: "Mark a friction record as resolved",
    cli_about: "Mark a friction record as resolved",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[BARE_ID_PARAM]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // Resolution is an operator decision taken through the CLI / dashboard.
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a friction id is workspace-local and carries no host prefix",
    ),
};

const REHOME: FrictionOperation = FrictionOperation {
    verb: FrictionVerb::Rehome,
    cli_path: &["rehome"],
    tool_name: "orbit.friction.rehome",
    tool_description: "Move an unresolved friction record into the registered workspace that owns it. The owning workspace gets a copy with the original title, reporter, creation time, task, status, and body under a new ID; this record is resolved with a pointer to it",
    cli_about: "Move a friction record into the registered workspace that owns it",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        ParamSpec {
            name: "id",
            aliases: &[],
            param_type: ParamType::String,
            required: true,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(FRICTION_ID_HELP),
            cli: Some(CliBinding {
                kind: CliArgKind::Positional,
                help: FRICTION_ID_HELP,
                required: false,
            }),
        },
        ParamSpec {
            name: "to_workspace",
            aliases: &[],
            param_type: ParamType::String,
            required: true,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(TO_WORKSPACE_HELP),
            cli: Some(CliBinding {
                kind: flag("to-workspace"),
                help: TO_WORKSPACE_HELP,
                required: false,
            }),
        },
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    // Agents move a record with `orbit.friction.update` `rehome_to`; this verb
    // remains the CLI spelling of the same move.
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a friction id is workspace-local and carries no host prefix",
    ),
};

const FRICTION_ID_HELP: Description = Description::Static(
    "Friction ID: FR-NNNN, <workspace>:FYYYY-MM-NNN, or FYYYY-MM-NNN in this workspace",
);

const BODY_HELP: Description =
    Description::Static("Markdown body describing what happened and why it caused friction");

// The MCP descriptions carry the authoring guidance an agent needs at call
// time; the CLI help stays one line so `--help` keeps its compact layout.
const ADD_TITLE_HELP: Description = Description::Computed(add_title_description);

const ADD_TITLE_CLI_HELP: Description = Description::Computed(add_title_cli_help);

const UPDATE_TITLE_HELP: Description = Description::Computed(update_title_description);

const UPDATE_TITLE_CLI_HELP: Description = Description::Computed(update_title_cli_help);

const UPDATE_BODY_HELP: Description = Description::Static("Optional replacement markdown body");

const REHOME_TO_HELP: Description =
    Description::Static("Owning workspace; moves record unless `move` is false (empty clears).");

const MOVE_HELP: Description = Description::Static(
    "With `rehome_to`: false records disposition without moving (default true).",
);

const REHOME_TO_CLI_HELP: Description =
    Description::Static("Registered workspace that owns a misfiled friction (empty clears)");

const MOVE_CLI_HELP: Description =
    Description::Static("With --rehome-to: move the record there (default: true)");

const TO_WORKSPACE_HELP: Description =
    Description::Static("Registered name or ID of the workspace that owns this friction");

const DURING_TASK_HELP: Description =
    Description::Static("Task being worked on when it occurred; an unknown ID is refused");

/// The positional record id used by `show` and `resolve`.
///
/// Their MCP schemas describe it as a bare `friction ID` — the shape the shared
/// `orbit_id_params` helper produced before this registry existed — while the
/// CLI spells out the example. `update` declares its own `id` because its MCP
/// description was already the spelled-out form.
const BARE_ID_PARAM: ParamSpec = ParamSpec {
    name: "id",
    aliases: &[],
    param_type: ParamType::String,
    required: true,
    preserve_empty: false,
    default: None,
    redact: Redaction::None,
    mcp_description: Some(Description::Static("friction ID")),
    cli: Some(CliBinding {
        kind: CliArgKind::Positional,
        help: FRICTION_ID_HELP,
        required: false,
    }),
};

operation_registry! {
    noun: FRICTION;
    /// Every verb the friction noun supports.
    ///
    /// This enum is the join between the spec table here and the handler table in
    /// `orbit-core`: adding a variant makes the runtime handler `match` and every
    /// other exhaustive surface table fail to compile until the verb is wired.
    pub enum FrictionVerb;
    /// The friction operations, in `orbit friction --help` order. Within a
    /// spec, parameter order is the order both `--help` and the MCP tool schema
    /// list parameters.
    pub const FRICTION_OPERATIONS;
    {
        /// Append a friction report.
        Add => ADD,
        /// List friction records.
        List => LIST,
        /// Show one friction record.
        Show => SHOW,
        /// Compute friction rates.
        Stats => STATS,
        /// List configured taxonomy tags.
        Tags => TAGS,
        /// Update triage metadata.
        Update => UPDATE,
        /// Mark a record resolved.
        Resolve => RESOLVE,
        /// Move a record into the workspace that owns it.
        Rehome => REHOME,
    }
}

/// A friction operation specification.
pub type FrictionOperation = OperationSpec<FrictionVerb>;

/// A `--<name> <NAME>` flag whose MCP description and CLI help agree.
const fn text_param(name: &'static str, description: &'static str, redact: Redaction) -> ParamSpec {
    ParamSpec {
        name,
        aliases: &[],
        param_type: ParamType::String,
        required: false,
        preserve_empty: false,
        default: None,
        redact,
        mcp_description: Some(Description::Static(description)),
        cli: Some(CliBinding {
            kind: flag(name),
            help: Description::Static(description),
            required: false,
        }),
    }
}

/// A parameter whose omitted flag sends `default`, with CLI help that leaves
/// out the omitted-field behaviour the tool description states, since
/// `--help` shows the default itself.
const fn defaulted(
    mut param: ParamSpec,
    default: &'static str,
    cli_help: &'static str,
) -> ParamSpec {
    param.default = Some(default);
    if let Some(binding) = &mut param.cli {
        binding.help = Description::Static(cli_help);
    }
    param
}

/// A `--<name> <NAME>` flag carrying a non-negative integer (pagination).
const fn count_param(name: &'static str, description: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        aliases: &[],
        param_type: ParamType::Integer,
        required: false,
        preserve_empty: false,
        default: None,
        redact: Redaction::None,
        mcp_description: Some(Description::Static(description)),
        cli: Some(CliBinding {
            kind: flag(name),
            help: Description::Static(description),
            required: false,
        }),
    }
}

const fn flag(long: &'static str) -> CliArgKind {
    CliArgKind::flag(long)
}

fn add_title_description() -> String {
    format!("One-line handle (<={FRICTION_TITLE_MAX_CHARS} chars; derived from body if omitted).")
}

fn update_title_description() -> String {
    format!("Replacement title (<={FRICTION_TITLE_MAX_CHARS} chars; empty restores derivation).")
}

fn add_title_cli_help() -> String {
    format!("One-line record handle, max {FRICTION_TITLE_MAX_CHARS} chars; derived when omitted")
}

fn update_title_cli_help() -> String {
    format!(
        "Optional replacement title, max {FRICTION_TITLE_MAX_CHARS} chars; empty restores derivation"
    )
}

fn seeded_friction_tags() -> String {
    super::DEFAULT_FRICTION_TAGS
        .iter()
        .map(|(tag, _)| *tag)
        .collect::<Vec<_>>()
        .join(", ")
}

fn add_tags_description() -> String {
    format!(
        "Friction tags (default: other); unknown tags refused, see `orbit friction tags`; defaults: {}.",
        seeded_friction_tags()
    )
}

fn update_tags_description() -> String {
    format!("Replacement tags; defaults: {}.", seeded_friction_tags())
}
