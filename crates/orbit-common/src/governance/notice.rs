//! Fleet notices: post, close, list and show short-lived, scoped, authored
//! coordination notes (warn, incident, maintenance, info) held by the home
//! workspace's owner.
//!
//! On MCP the noun registers in the opt-in `notice` toolset; `orbit tool
//! run`, the CLI and activities reach the tools whatever the toolset. The
//! poster class (operator, orchestrator or agent) is derived from the
//! caller's session in core, never from input, and every notice operation
//! refuses unknown fields.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};
use serde_json::{Value, json};

use crate::governance::operation::{
    CliArgKind, CliConstraint, CliHelp, Effect, EnumValue, NounSpec, OperationInput, OperationSpec,
    ParamSpec, ParamType, Redaction, ToolOnlyRegistration, UnknownFields, both, cli_only,
    free_text, mcp_only, operation_registry, required,
};
use crate::{NoticeRefusalCode, OrbitError};

/// The fleet-notice noun's shared declaration.
pub const NOTICE: NounSpec<NoticeVerb> = NounSpec {
    cli_name: "notice",
    tool_prefix: "orbit.notice",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "Post, close and list fleet notices other agents and operators see",
    audit_target_type: "notice",
    audit_target_param: "id",
    cli_groups: &[],
    operations: NOTICE_OPERATIONS,
};

/// The longest notice title a post accepts, in characters.
pub const NOTICE_TITLE_MAX_CHARS: u32 = 120;

/// The most evidence references one notice post carries.
pub const NOTICE_EVIDENCE_MAX_ITEMS: u32 = 8;

/// The longest evidence value, in characters.
pub const NOTICE_EVIDENCE_VALUE_MAX_CHARS: u32 = 256;

const SCOPES: &[EnumValue] = &[EnumValue::plain("workspace"), EnumValue::plain("global")];

const KINDS: &[EnumValue] = &[
    EnumValue::plain("warn"),
    EnumValue::plain("incident"),
    EnumValue::plain("maintenance"),
    EnumValue::plain("info"),
];

const STATUSES: &[EnumValue] = &[
    EnumValue::plain("open"),
    EnumValue::plain("closed"),
    EnumValue::plain("expired"),
    EnumValue::plain("all"),
];

const AUTHOR_CLASSES: &[EnumValue] = &[
    EnumValue::plain("operator"),
    EnumValue::plain("orchestrator"),
    EnumValue::plain("agent"),
];

const ATTRIBUTION: &[ParamSpec] = &[mcp_only(
    "orchestrator",
    ParamType::String,
    "Orchestrator crew (unmanaged attribution).",
    Redaction::None,
)];

const POST_PARAMS: &[ParamSpec] = &[
    required(both(
        "kind",
        ParamType::Enum(KINDS),
        "warn (operator ask), incident, maintenance, or info.",
        CliArgKind::flag("kind"),
        "Kind of notice",
        Redaction::None,
    )),
    required(free_text(both(
        "title",
        ParamType::String,
        "One-line title (1-120 chars; not a placeholder).",
        CliArgKind::flag("title"),
        "One-line title",
        Redaction::None,
    ))),
    free_text(both(
        "body",
        ParamType::String,
        "Plain text (<=4096 UTF-8 bytes).",
        CliArgKind::flag("body"),
        "Plain-text body",
        Redaction::None,
    )),
    cli_only(
        "body_file",
        ParamType::Path,
        CliArgKind::flag("body-file"),
        "Read the body from this file",
        Redaction::None,
    ),
    both(
        "scope",
        ParamType::Enum(SCOPES),
        "Scope (default: workspace).",
        CliArgKind::flag("scope"),
        "Reach of the notice (default: workspace)",
        Redaction::None,
    ),
    both(
        "dedupe_key",
        ParamType::String,
        "Subject key (1-128 chars `[a-z0-9._:/-]`; default `task:<linked>` or `<kind>:<slug>`); updates open match.",
        CliArgKind::flag("dedupe-key"),
        "Subject key; derived from the linked task or the title when omitted",
        Redaction::None,
    ),
    both(
        "linked_task",
        ParamType::String,
        "Task ID; PR warns close on done; others unless `close_on_linked_done: false`.",
        CliArgKind::flag("link"),
        "Task the notice is about, usually its fix",
        Redaction::None,
    ),
    mcp_only(
        "close_on_linked_done",
        ParamType::Boolean,
        "Close when `linked_task` finishes (default true).",
        Redaction::None,
    ),
    cli_only(
        "keep_after_done",
        ParamType::Switch,
        CliArgKind::flag("keep-after-done"),
        "Keep in force after the linked task is done, except matching PR warns",
        Redaction::None,
    ),
    mcp_only(
        "evidence",
        ParamType::Array,
        "Up to 8 {type, value} refs (task|run|friction|pull_request|decision|url|commit; <=256 chars).",
        Redaction::None,
    ),
    cli_only(
        "evidence_refs",
        ParamType::StringList,
        CliArgKind::Flag {
            long: "evidence",
            delimiter: None,
            aliases: &[],
            visible_aliases: &[],
            value_name: Some("TYPE=VALUE"),
            multiple: false,
        },
        "Evidence: task, run, friction, pull_request, decision, url or commit",
        Redaction::None,
    ),
    both(
        "hosts",
        ParamType::StringList,
        "Up to 32 machine IDs (maintenance only).",
        CliArgKind::flag("host"),
        "Machine id a maintenance notice concerns, repeatable",
        Redaction::None,
    ),
    both(
        "expires_in_hours",
        ParamType::Integer,
        "TTL hours (defaults: warn/incident 72, maintenance 12, info 168); conflicts with `expires_at`.",
        CliArgKind::flag("expires-in"),
        "Hours until the notice expires",
        Redaction::None,
    ),
    both(
        "expires_at",
        ParamType::String,
        "Expiry RFC 3339 (>=5m ahead); conflicts with `expires_in_hours`.",
        CliArgKind::flag("expires-at"),
        "RFC 3339 instant the notice expires",
        Redaction::None,
    ),
];

const POST: OperationSpec<NoticeVerb> = OperationSpec {
    verb: NoticeVerb::Post,
    cli_path: &["post"],
    tool_name: "orbit.notice.post",
    tool_description: concat!(
        "Post a fleet notice: a short, scoped note every agent and operator in its scope ",
        "should see until it stops being true. A repeated dedupe_key updates or corroborates ",
        "the open one. Poster classes, expiry caps and refusals: ",
        "the orbit skill's tool-surface-notices.md reference.",
    ),
    cli_about: "Post a fleet notice, or update or corroborate the open one with its key",
    cli_help: CliHelp {
        long_about: None,
        after_help: None,
        flag_order: &[],
        constraints: &[
            CliConstraint::ConflictsWith("body", "body_file"),
            CliConstraint::ConflictsWith("expires_in_hours", "expires_at"),
        ],
    },
    effect: Effect::Write,
    params: &[POST_PARAMS, ATTRIBUTION],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CLOSE_PARAMS: &[ParamSpec] = &[
    both(
        "id",
        ParamType::String,
        "Notice ID; `id` or `dedupe_key` only.",
        CliArgKind::Positional,
        "The notice id",
        Redaction::None,
    ),
    both(
        "dedupe_key",
        ParamType::String,
        "Open notice key; `id` or `dedupe_key` only.",
        CliArgKind::flag("dedupe-key"),
        "Close the open notice holding this key",
        Redaction::None,
    ),
    required(free_text(both(
        "reason",
        ParamType::String,
        "Close reason (1-240 chars).",
        CliArgKind::flag("reason"),
        "Why the notice no longer applies",
        Redaction::None,
    ))),
];

const CLOSE: OperationSpec<NoticeVerb> = OperationSpec {
    verb: NoticeVerb::Close,
    cli_path: &["close"],
    tool_name: "orbit.notice.close",
    tool_description: concat!(
        "Close a fleet notice by id or dedupe_key with a reason. ",
        "Permissions and inactive-notice behavior: ",
        "the orbit skill's tool-surface-notices.md reference.",
    ),
    cli_about: "Close a fleet notice",
    cli_help: CliHelp {
        long_about: None,
        after_help: None,
        flag_order: &[],
        constraints: &[CliConstraint::ConflictsWith("id", "dedupe_key")],
    },
    effect: Effect::Write,
    params: &[CLOSE_PARAMS, ATTRIBUTION],
    at_least_one_of: &["id", "dedupe_key"],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const LIST_PARAMS: &[ParamSpec] = &[
    mcp_only(
        "all",
        ParamType::Boolean,
        "All owner workspaces (unbounded without `limit`).",
        Redaction::None,
    ),
    both(
        "status",
        ParamType::Enum(STATUSES),
        "Filter by status (default: open).",
        CliArgKind::flag("status"),
        "Notices to list (default: open)",
        Redaction::None,
    ),
    both(
        "include_global",
        ParamType::Boolean,
        "Include other workspaces' global notices (default true).",
        CliArgKind::flag("include-global"),
        "List global notices (default: true)",
        Redaction::None,
    ),
    both(
        "scope",
        ParamType::Enum(SCOPES),
        "Filter by scope.",
        CliArgKind::flag("scope"),
        "Only notices of this scope",
        Redaction::None,
    ),
    both(
        "kind",
        ParamType::EnumList(KINDS),
        "Filter kinds.",
        CliArgKind::flag("kind"),
        "Only this kind, repeatable",
        Redaction::None,
    ),
    both(
        "linked_task",
        ParamType::String,
        "Filter by task ID.",
        CliArgKind::flag("link"),
        "Only notices linked to this task",
        Redaction::None,
    ),
    both(
        "author_class",
        ParamType::Enum(AUTHOR_CLASSES),
        "Filter by author class.",
        CliArgKind::flag("author-class"),
        "Only this author class",
        Redaction::None,
    ),
    both(
        "host",
        ParamType::String,
        "Maintenance host ID.",
        CliArgKind::flag("host"),
        "Only maintenance notices concerning this machine id",
        Redaction::None,
    ),
    both(
        "limit",
        ParamType::Integer,
        "Max notices, 1-200 (default 50).",
        CliArgKind::flag("limit"),
        "At most this many notices (default 50)",
        Redaction::None,
    ),
];

/// The `limit` a notice list read applies when the call gives none.
pub const NOTICE_LIST_DEFAULT_LIMIT: usize = 50;

/// The largest `limit` a notice list call accepts; the smallest is 1.
pub const NOTICE_LIST_MAX_LIMIT: usize = 200;

const LIST: OperationSpec<NoticeVerb> = OperationSpec {
    verb: NoticeVerb::List,
    cli_path: &["list"],
    tool_name: "orbit.notice.list",
    tool_description: concat!(
        "List fleet notices, open unless status says otherwise. ",
        "Output is {notices, degraded, total, truncated}: degraded names owners not read; ",
        "total counts matches before limit, null while degraded, not zero; ",
        "truncated: limit omitted matches. Read-only. ",
        "See the orbit skill's tool-surface-notices.md.",
    ),
    cli_about: "List fleet notices",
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

const SHOW_PARAMS: &[ParamSpec] = &[required(both(
    "id",
    ParamType::String,
    "Notice ID.",
    CliArgKind::Positional,
    "The notice id",
    Redaction::None,
))];

const SHOW: OperationSpec<NoticeVerb> = OperationSpec {
    verb: NoticeVerb::Show,
    cli_path: &["show"],
    tool_name: "orbit.notice.show",
    tool_description: "Show one fleet notice in any effective state with its untruncated body; an operator also sees its history of posts, updates, corroborations and close. Read-only.",
    cli_about: "Show one fleet notice",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[SHOW_PARAMS, ATTRIBUTION],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: true,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a notice id is workspace-local and carries no host prefix",
    ),
};

operation_registry! {
    noun: NOTICE;
    /// The fleet-notice verbs.
    pub enum NoticeVerb;
    /// Notice operations in surface order.
    pub const NOTICE_OPERATIONS;
    {
        /// Post a notice, or update or corroborate the open one holding its key.
        Post => POST,
        /// Close a notice.
        Close => CLOSE,
        /// List notices by effective state.
        List => LIST,
        /// Show one notice in any state.
        Show => SHOW,
    }
}

/// The explicit `limit` of a parsed `orbit.notice.list` call, `None` when the
/// call gives none. A limit outside 1..=[`NOTICE_LIST_MAX_LIMIT`] is refused
/// as a notice `invalid_field` refusal, on every route.
pub fn notice_list_limit(input: &OperationInput) -> Result<Option<usize>, OrbitError> {
    let Some(limit) = input.optional_count("limit")? else {
        return Ok(None);
    };
    if !(1..=NOTICE_LIST_MAX_LIMIT).contains(&limit) {
        return Err(OrbitError::notice_refused(
            NoticeRefusalCode::InvalidField,
            format!("`limit` must be between 1 and {NOTICE_LIST_MAX_LIMIT}"),
        ));
    }
    Ok(Some(limit))
}

/// The explicit `limit` of a raw `orbit.notice.list` call, parsed and
/// refused exactly as [`notice_list_limit`] does after the list operation
/// parses its input. Only `limit` is read: the call's other fields are left
/// to the read that receives them.
pub fn notice_list_limit_in_call(call: &Value) -> Result<Option<usize>, OrbitError> {
    match call.get("limit") {
        None => Ok(None),
        Some(limit) => notice_list_limit(&LIST.parse_input(json!({ "limit": limit }))?),
    }
}
