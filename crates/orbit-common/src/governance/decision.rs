//! Human decision requests: listing and showing the requests held work is
//! waiting on, the operator CLI's answer verb, and the delegated-human
//! channel that submits a human's answer through `orbit.decision.submit`.
//!
//! Listing and showing are read-only tools any caller may use. Raising is the
//! agent's: `orbit.decision.raise` puts a bounded multiple-choice question on a
//! human-crew task. Answering is
//! the operator's: its operation carries no MCP scope and the noun registers
//! tool-only operations inactive, so no agent session can answer a request
//! through the public tool surface. Resident cycles reach triage and peer
//! answers through their broker. The bare CLI applies the answer in core as the
//! human writer. Submitting is a registered channel's: `orbit.decision.submit`
//! is a governed operation whose handler verifies the channel binding and
//! the per-request token in core before applying through the same human
//! funnel; agent sessions and unregistered callers are refused. The digest
//! is the same channel's raising call: `orbit.decision.digest` is governed
//! the same way, raises the approval requests proposed and review tasks
//! are missing, and returns them beside the requests nearing expiry.
//! Registering, listing, revoking and rotating a channel are operator CLI
//! verbs with no MCP scope, like answering, and so are allowing, revoking
//! and listing the plugin apply tools a plugin decision request may name.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use crate::governance::operation::{
    CliArgKind, CliGroup, CliHelp, Effect, EnumValue, NounSpec, OperationSpec, ParamSpec,
    ParamType, ToolOnlyRegistration, UnknownFields, both, free_text, mcp_only, operation_registry,
    required,
};

/// The decision noun's shared declaration.
pub const DECISION: NounSpec<DecisionVerb> = NounSpec {
    cli_name: "decision",
    tool_prefix: "orbit.decision",
    tool_only_registration: ToolOnlyRegistration::Inactive,
    cli_about: "List, show and answer human decision requests on held work",
    audit_target_type: "decision_request",
    audit_target_param: "id",
    cli_groups: &[
        CliGroup {
            name: "channel",
            cli_about: "Register, list, revoke and rotate this host's decision channels",
            params: &[],
        },
        CliGroup {
            name: "apply-tool",
            cli_about: "Allow, revoke and list the plugin tools a decision answer may apply",
            params: &[],
        },
    ],
    operations: DECISION_OPERATIONS,
};

const GATES: &[EnumValue] = &[
    EnumValue::plain("act_request"),
    EnumValue::plain("agent_request"),
    EnumValue::plain("block_triage"),
    EnumValue::plain("consensus_call"),
    EnumValue::plain("consensus_decision"),
    EnumValue::plain("model_answer_review"),
    EnumValue::plain("pilot_admission"),
    EnumValue::plain("plugin_request"),
    EnumValue::plain("proposed_approval"),
    EnumValue::plain("resident_authority"),
    EnumValue::plain("review_approval"),
    EnumValue::plain("script_grant"),
];

const STATES: &[EnumValue] = &[
    EnumValue::plain("open"),
    EnumValue::plain("answered"),
    EnumValue::plain("superseded"),
    EnumValue::plain("expired"),
];

const PROJECTIONS: &[EnumValue] = &[EnumValue::plain("full"), EnumValue::plain("summary")];

const LIST_FILTER: &[ParamSpec] = &[
    both(
        "state",
        ParamType::EnumList(STATES),
        "Open by default; all with include_closed.",
        CliArgKind::flag("state"),
        "Only requests in this effective state, repeatable. Default: open, or every state with --all",
    ),
    both(
        "gate",
        ParamType::EnumList(GATES),
        "Filter by gate.",
        CliArgKind::flag("gate"),
        "Only requests waiting on this gate, repeatable",
    ),
    both(
        "task_id",
        ParamType::String,
        "Filter by task.",
        CliArgKind::flag("task"),
        "Only requests on this task",
    ),
    both(
        "topic",
        ParamType::String,
        "Exact topic.",
        CliArgKind::flag("topic"),
        "Only requests carrying exactly this topic",
    ),
    both(
        "include_closed",
        ParamType::Switch,
        "Include closed requests.",
        CliArgKind::flag("all"),
        "Include answered, superseded and expired requests",
    ),
    both(
        "q",
        ParamType::String,
        "Case-insensitive terms to match.",
        CliArgKind::flag("q"),
        "Only requests whose question, topic, answers, note, request id or task id hold every term, case-insensitively",
    ),
    both(
        "projection",
        ParamType::Enum(PROJECTIONS),
        "full (default) or summary.",
        CliArgKind::flag("projection"),
        "full returns whole records; summary returns one row per request with its answer",
    ),
    both(
        "limit",
        ParamType::Integer,
        "1-200 (default: 50 closed, all open).",
        CliArgKind::flag("limit"),
        "Page size, 1 to 200. Default: 50 when closed requests are listed, else every open request",
    ),
    both(
        "offset",
        ParamType::Integer,
        "Rows to skip.",
        CliArgKind::flag("offset"),
        "Matching requests to skip before the page",
    ),
];

const LIST: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::List,
    cli_path: &["list"],
    tool_name: "orbit.decision.list",
    tool_description: concat!(
        "List open human decision requests on held work (or closed ones with include_closed or state), read-only. ",
        "Closed listings are newest first and paged (limit 50 by default; total and truncated report the rest). ",
        "Details: the orbit skill's references/tool-surface-decisions.md, section `Decision requests`.",
    ),
    cli_about: "List decision requests held work is waiting on",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[LIST_FILTER],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const REQUEST_ID: &[ParamSpec] = &[required(both(
    "id",
    ParamType::String,
    "Decision request ID.",
    CliArgKind::Positional,
    "The decision request id",
))];

const SHOW: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::Show,
    cli_path: &["show"],
    tool_name: "orbit.decision.show",
    tool_description: "Show one human decision request: its task, gate, allowed answers with their consequences, the binding it was raised against, its expiry, its effective state, and its resolution when answered. Read-only.",
    cli_about: "Show one decision request with its answers and binding",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[REQUEST_ID],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a decision request id is workspace-local and carries no host prefix",
    ),
};

const RAISE_PARAMS: &[ParamSpec] = &[
    mcp_only(
        "gate",
        ParamType::EnumList(GATES),
        "Gate (consensus_decision for a seated cycle).",
    ),
    mcp_only(
        "tags",
        ParamType::StringList,
        "Decision tags ([] = leader).",
    ),
    both(
        "task_id",
        ParamType::String,
        "Task ID (optional when raising acts).",
        CliArgKind::flag("task"),
        "The human-crew task the decision is for (omit when raising acts with no task)",
    ),
    both(
        "host",
        ParamType::String,
        "Host name or machine_id.",
        CliArgKind::flag("host"),
        "Host where the request lives and its acts run (registered host name or machine_id)",
    ),
    required(free_text(both(
        "question",
        ParamType::String,
        "1-2 plain sentences.",
        CliArgKind::flag("question"),
        "The decision needed, in one or two sentences",
    ))),
    required(both(
        "options",
        ParamType::Array,
        "JSON options (2-4, or 1 with acts).",
        CliArgKind::flag("options"),
        "JSON options for the decision request (2-4, or 1 with acts).\n\nEach option has a label, consequence and recommended flag. Optional risk_tier values are routine, reversible, irreversible, authority or spend; omitted means unknown, and any other value is refused.\n\nAn option may include one to eight acts: Orbit runs these calls in order when the operator approves it. An orbit act names a registered tool that writes and its input object. A script act names a workspace script and its manifest input; it runs once as its own run and must be the option's last act. A free_form act carries one command line and the directory it runs in, with an optional timeout, environment names and head commit; it runs once as its own run, unsandboxed, on the operator's approval, and must be the option's last act.",
    )),
    both(
        "topic",
        ParamType::String,
        "Topic/rule ID (1-64 `[A-Za-z0-9._:/-]`).",
        CliArgKind::flag("topic"),
        "Structured topic or corpus rule id",
    ),
];

const RAISE: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::Raise,
    cli_path: &["raise"],
    tool_name: "orbit.decision.raise",
    tool_description: "Raise a multiple-choice request on a human-crew task. \
        Use gate=consensus_decision \
        with a seated cycle's own task and optional decision tags. \
        See the installed Orbit skill for limits.",
    cli_about: "Raise a multiple-choice decision request on a human-crew task",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[RAISE_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

const ANSWER_PARAMS: &[ParamSpec] = &[
    mcp_only(
        "term",
        ParamType::UnsignedInteger,
        "Current leader term shown on the addressed request.",
    ),
    mcp_only(
        "checked",
        ParamType::Array,
        "Records opened by a peer reader as {id, confirmed} objects.",
    ),
    mcp_only(
        "add_tag",
        ParamType::String,
        "Configured tag to add to a consensus_decision with answer=add_tag. Elections take no tags; add_tag on an election is refused with consensus_tag_refused. Include term for a leader request.",
    ),
    required(both(
        "answer",
        ParamType::String,
        "The chosen answer id, one of the request's allowed answers.",
        CliArgKind::Positional,
        "The chosen answer id",
    )),
    free_text(both(
        "note",
        ParamType::String,
        "Evidence or note kept with the answer. A pilot-admission verdict uses it as its evidence.",
        CliArgKind::flag("note"),
        "Evidence or note kept with the answer",
    )),
];

const ANSWER: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::Answer,
    cli_path: &["answer"],
    tool_name: "orbit.decision.answer",
    tool_description: "Answer as an operator or authenticated resident. \
        See the installed Orbit skill for leader, panel, tag and appeal rules.",
    cli_about: "Answer one open decision request as the operator",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[REQUEST_ID, ANSWER_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a decision request id is workspace-local and carries no host prefix",
    ),
};

const REVERSE: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::Reverse,
    cli_path: &["reverse"],
    tool_name: "orbit.decision.reverse",
    tool_description: "Re-open a precedent, model or peer answer as the operator (CLI only; \
        inactive as an agent tool). See the installed Orbit skill for decision requests.",
    cli_about: "Re-open a precedent, model or peer answer",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[REQUEST_ID],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a decision request id is workspace-local and carries no host prefix",
    ),
};

const AUTO_SWITCH: &[EnumValue] = &[EnumValue::plain("on"), EnumValue::plain("off")];

const RULE_REF: &[ParamSpec] = &[required(both(
    "rule",
    ParamType::String,
    "The corpus rule, as `topic/rule` or a rule id that appears in exactly one topic file.",
    CliArgKind::Positional,
    "The corpus rule (`topic/rule` or a unique rule id)",
))];

const AUTO_SETTING: &[ParamSpec] = &[required(both(
    "auto",
    ParamType::Enum(AUTO_SWITCH),
    "on lets this current rule answer an exact topic match. off clears that opt-in.",
    CliArgKind::Positional,
    "on or off",
))];

const RULE_AUTO: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::RuleAuto,
    cli_path: &["rule-auto"],
    tool_name: "orbit.decision.rule_auto",
    tool_description: "Set auto on one current corpus decision rule as the operator (CLI only; \
        inactive as an agent tool). See the installed Orbit skill for decision requests.",
    cli_about: "Set auto on one current corpus rule",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[RULE_REF, AUTO_SETTING],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const SUBMIT_PARAMS: &[ParamSpec] = &[
    required(both(
        "channel",
        ParamType::String,
        "The registered decision channel submitting the answer, as `orbit decision channel list` shows it.",
        CliArgKind::flag("channel"),
        "The registered decision channel submitting the answer",
    )),
    required(both(
        "answer",
        ParamType::String,
        "The human's chosen answer id, one of the request's allowed answers. An empty answer is refused as unparseable.",
        CliArgKind::Positional,
        "The chosen answer id",
    )),
    required(both(
        "token",
        ParamType::String,
        "The per-request single-use token minted for this request under the channel key. Core verifies it; presenting it never reveals it back.",
        CliArgKind::flag("token"),
        "The per-request token for this request",
    )),
    free_text(both(
        "note",
        ParamType::String,
        "Evidence or note kept with the answer. A pilot-admission `evaluated` answer uses it as its evidence and is refused without one.",
        CliArgKind::flag("note"),
        "Evidence or note kept with the answer",
    )),
    both(
        "sender",
        ParamType::String,
        "The transport sender the submission presents as evidence. A plugin submission must present one; when the channel has a sender allowlist, the sender must be on it. The operator's own test submission may omit it.",
        CliArgKind::flag("sender"),
        "The transport sender presenting the answer",
    ),
    both(
        "auth_results",
        ParamType::String,
        "The raw Authentication-Results header the transport forwards as evidence. A plugin submission must forward one: core requires dkim=pass and spf=pass and refuses on dmarc=fail. The operator's own test submission may omit it.",
        CliArgKind::flag("auth-results"),
        "The Authentication-Results header forwarded as evidence",
    ),
    both(
        "raw_message",
        ParamType::RawString,
        "The raw reply message the transport forwards for core-side DKIM verification, at most 262144 bytes (256 KiB). When present, core verifies the message's DKIM signature itself and refuses when its result contradicts the forwarded verdicts. Required on a channel registered with require_dkim_verification; optional otherwise.",
        CliArgKind::flag("raw-message"),
        "The raw reply message forwarded for core-side DKIM verification",
    ),
];

const SUBMIT: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::Submit,
    cli_path: &["submit"],
    tool_name: "orbit.decision.submit",
    tool_description: "Submit a human's answer to one open decision request through a registered decision channel. Refusal codes, DKIM rules and retry: the orbit skill's references/tool-surface-decisions.md, section `Decision requests`.",
    cli_about: "Submit a human's answer through a registered decision channel",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[REQUEST_ID, SUBMIT_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::WorkspaceLocal(
        "a decision request id is workspace-local and carries no host prefix",
    ),
};

const DIGEST_PARAMS: &[ParamSpec] = &[required(both(
    "channel",
    ParamType::String,
    "The registered decision channel the digest is for, as `orbit decision channel list` shows it.",
    CliArgKind::flag("channel"),
    "The registered decision channel the digest is for",
))];

const DIGEST: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::Digest,
    cli_path: &["digest"],
    tool_name: "orbit.decision.digest",
    tool_description: "Raise missing approval requests for a decision channel and return the digest. Rules and result fields: the orbit skill's references/tool-surface-decisions.md, section `Decision requests`.",
    cli_about: "Raise missing approval requests and show the decision digest",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[DIGEST_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Unspecified,
};

/// Canonical name of the authenticated plugin callback that raises or withdraws a request.
pub const PLUGIN_RAISE_TOOL: &str = "orbit.decision.plugin_raise";

const PLUGIN_RAISE_PARAMS: &[ParamSpec] = &[
    mcp_only(
        "task_id",
        ParamType::String,
        "The task to attach the request to. Omit for a plugin holder task.",
    ),
    required(mcp_only(
        "subject",
        ParamType::RawString,
        "The plugin's stable object identifier.",
    )),
    free_text(mcp_only(
        "summary",
        ParamType::RawString,
        "The question the operator should answer.",
    )),
    mcp_only(
        "answers",
        ParamType::Array,
        "Two to four answer objects with id, label and consequence.",
    ),
    mcp_only(
        "recommended",
        ParamType::RawString,
        "The id of the recommended answer.",
    ),
    mcp_only(
        "apply",
        ParamType::Object,
        "The plugin's tool, pinned input and object revision.",
    ),
    mcp_only(
        "withdraw",
        ParamType::Boolean,
        "Supersede the open request for the subject.",
    ),
];

const PLUGIN_RAISE: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::PluginRaise,
    cli_path: &[],
    tool_name: PLUGIN_RAISE_TOOL,
    tool_description: concat!(
        "Raise or withdraw a human decision request for a plugin object. ",
        "Requires an authenticated callback from the owning plugin."
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[PLUGIN_RAISE_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CHANNEL_NAME: &[ParamSpec] = &[required(both(
    "channel",
    ParamType::String,
    "The decision channel's name on this host, as `orbit decision channel list` shows it.",
    CliArgKind::Positional,
    "The decision channel's name",
))];

const CHANNEL_REGISTER_PARAMS: &[ParamSpec] = &[
    required(both(
        "human",
        ParamType::String,
        "The human identity the channel speaks for. Applied answers are written under this label, so it must name a human, not an automation actor.",
        CliArgKind::flag("human"),
        "The human identity the channel speaks for",
    )),
    required(both(
        "plugin",
        ParamType::String,
        "The plugin namespace allowed to submit through this channel. The channel key is mirrored to this plugin's `channel_key` secret.",
        CliArgKind::flag("plugin"),
        "The plugin namespace allowed to submit through this channel",
    )),
    both(
        "allowed_senders",
        ParamType::StringList,
        "A transport sender allowed to present answers on this channel. Repeat for several; when any are registered, a submission must present one of them.",
        CliArgKind::flag("allow-sender"),
        "A sender allowed to present answers (repeatable)",
    ),
    both(
        "require_dkim_verification",
        ParamType::Switch,
        "Require core-side DKIM verification on this channel: every submission must forward the raw message and pass core's own DKIM check, or it is refused. Off by default; without it, core verifies a raw message whenever one is forwarded and judges the forwarded verdicts otherwise.",
        CliArgKind::flag("require-dkim-verification"),
        "Require core-side DKIM verification of a forwarded raw message",
    ),
];

const CHANNEL_REGISTER: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::ChannelRegister,
    cli_path: &["channel", "register"],
    tool_name: "orbit.decision.channel_register",
    tool_description: "Register a decision channel on this host (operator CLI only; inactive as an agent tool). Keying and DKIM rules: the orbit skill's references/tool-surface-decisions.md, section `Decision requests`.",
    cli_about: "Register a decision channel on this host",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[CHANNEL_NAME, CHANNEL_REGISTER_PARAMS],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CHANNEL_LIST: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::ChannelList,
    cli_path: &["channel", "list"],
    tool_name: "orbit.decision.channel_list",
    tool_description: "List this host's decision channels: name, human, bound plugin, key epoch and fingerprint, allowed senders, and whether the channel is revoked. Operator CLI only: this operation has no MCP scope and is registered inactive as a tool. Key material is never shown.",
    cli_about: "List this host's decision channels",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const COUNCIL_REPORT: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::CouncilReport,
    cli_path: &["council-report"],
    tool_name: "orbit.decision.council_report",
    tool_description: "Report how often an act council agreed with the operator on the act \
        requests both judged: by request, by act kind, and by ballot split on whether the member \
        shares the raiser's model family. Operator CLI only: this operation has no MCP scope and \
        is registered inactive as a tool.",
    cli_about: "Show how often the act council agreed with the operator",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CHANNEL_REVOKE: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::ChannelRevoke,
    cli_path: &["channel", "revoke"],
    tool_name: "orbit.decision.channel_revoke",
    tool_description: "Revoke a decision channel on this host immediately (operator CLI only; inactive as an agent tool). Details: the orbit skill's references/tool-surface-decisions.md, section `Decision requests`.",
    cli_about: "Revoke a decision channel on this host",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[CHANNEL_NAME],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CHANNEL_ROTATE_KEY: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::ChannelRotateKey,
    cli_path: &["channel", "rotate-key"],
    tool_name: "orbit.decision.channel_rotate_key",
    tool_description: "Rotate a decision channel's token key (operator CLI only; inactive as an agent tool). Epoch and token rules: the orbit skill's references/tool-surface-decisions.md, section `Decision requests`.",
    cli_about: "Rotate a decision channel's token key",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[CHANNEL_NAME],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const APPLY_TOOL_NAME: &[ParamSpec] = &[required(both(
    "tool",
    ParamType::String,
    "The plugin apply tool, `<ns>.<verb>`, as its plugin's manifest declares it.",
    CliArgKind::Positional,
    "The plugin apply tool, <ns>.<verb>",
))];

const APPLY_TOOL_ALLOW: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::ApplyToolAllow,
    cli_path: &["apply-tool", "allow"],
    tool_name: "orbit.decision.apply_tool_allow",
    tool_description: concat!(
        "Allow a plugin apply tool for plugin decision requests on this host, pinned to the ",
        "plugin's installed manifest digest (operator CLI only; inactive as an agent tool). ",
        "A plugin upgrade suspends the entry until it is allowed again."
    ),
    cli_about: "Allow a plugin apply tool for plugin decision requests on this host",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[APPLY_TOOL_NAME],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const APPLY_TOOL_REVOKE: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::ApplyToolRevoke,
    cli_path: &["apply-tool", "revoke"],
    tool_name: "orbit.decision.apply_tool_revoke",
    tool_description: concat!(
        "Revoke a plugin apply tool on this host immediately (operator CLI only; inactive as ",
        "an agent tool). Open requests naming it stay open but cannot be applied until it is ",
        "allowed again."
    ),
    cli_about: "Revoke a plugin apply tool on this host",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[APPLY_TOOL_NAME],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const APPLY_TOOL_LIST: OperationSpec<DecisionVerb> = OperationSpec {
    verb: DecisionVerb::ApplyToolList,
    cli_path: &["apply-tool", "list"],
    tool_name: "orbit.decision.apply_tool_list",
    tool_description: concat!(
        "List this host's allowed plugin apply tools: tool, plugin, the manifest digest ",
        "allowed, the operator and time, and whether a plugin upgrade suspended it (operator ",
        "CLI only; inactive as an agent tool)."
    ),
    cli_about: "List this host's allowed plugin apply tools",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

operation_registry! {
    noun: DECISION;
    /// The decision-request verbs.
    pub enum DecisionVerb;
    /// Decision operations in declaration order.
    pub const DECISION_OPERATIONS;
    {
        /// Open decision requests across the workspace.
        List => LIST,
        /// One decision request with its answers and binding.
        Show => SHOW,
        /// Raise a multiple-choice decision request on a human-crew task.
        Raise => RAISE,
        /// Answer one open decision request (operator CLI only).
        Answer => ANSWER,
        /// Re-open a precedent, model or peer answer (operator CLI only).
        Reverse => REVERSE,
        /// Set auto on one current corpus rule (operator CLI only).
        RuleAuto => RULE_AUTO,
        /// Submit a human's answer through a registered decision channel.
        Submit => SUBMIT,
        /// Raise missing approval requests and return the decision digest.
        Digest => DIGEST,
        /// Raise or withdraw a request from an authenticated plugin callback.
        PluginRaise => PLUGIN_RAISE,
        /// Register a decision channel on this host (operator CLI only).
        ChannelRegister => CHANNEL_REGISTER,
        /// List this host's decision channels (operator CLI only).
        ChannelList => CHANNEL_LIST,
        /// Report act council agreement with the operator (operator CLI only).
        CouncilReport => COUNCIL_REPORT,
        /// Revoke a decision channel on this host (operator CLI only).
        ChannelRevoke => CHANNEL_REVOKE,
        /// Rotate a decision channel's token key (operator CLI only).
        ChannelRotateKey => CHANNEL_ROTATE_KEY,
        /// Allow a plugin apply tool on this host (operator CLI only).
        ApplyToolAllow => APPLY_TOOL_ALLOW,
        /// Revoke a plugin apply tool on this host (operator CLI only).
        ApplyToolRevoke => APPLY_TOOL_REVOKE,
        /// List this host's allowed plugin apply tools (operator CLI only).
        ApplyToolList => APPLY_TOOL_LIST,
    }
}
