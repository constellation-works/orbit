//! The tool-only drain operation registry.
//!
//! Names, descriptions, parameter order and registration retain the shipped
//! tool contract. These operations have no derived CLI or dashboard surface.

use orbit_types::tool::McpIdRouteDeclaration;

use crate::governance::operation::{
    CliHelp, Description, Effect, EnumValue, NounSpec, OperationSpec, ParamSpec, ParamType,
    Redaction, ToolOnlyRegistration, UnknownFields, mcp_only, operation_registry, required,
};

/// The tool-only drain noun.
/// The common `orbit` prefix accommodates the historical `orbit.task.pull`
/// name alongside `orbit.drain.*`; full tool names live on each operation.
pub const DRAIN: NounSpec<DrainVerb> = NounSpec {
    cli_name: "drain",
    tool_prefix: "orbit",
    tool_only_registration: ToolOnlyRegistration::Active,
    cli_about: "",
    audit_target_type: "drain",
    audit_target_param: "",
    cli_groups: &[],
    operations: DRAIN_OPERATIONS,
};

const PROBE: OperationSpec<DrainVerb> = OperationSpec {
    verb: DrainVerb::Probe,
    cli_path: &[],
    tool_name: "orbit.drain.probe",
    tool_description: concat!(
        "Read-only preflight for the distributed drain on the workspace owner; creates no ",
        "receipt or claim. Fields and caller_* inputs: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Distributed drain tools`.",
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[&[
        mcp_only(
            "caller_version",
            ParamType::String,
            "Optional. The calling binary's version. When supplied, the response reports whether it matches this owner instead of leaving the caller to compare.",
            Redaction::None,
        ),
        mcp_only(
            "caller_schema",
            ParamType::Integer,
            "Optional. The caller's distributed-drain wire-protocol schema version. This is not the MCP protocol revision and not the orchestration schema version.",
            Redaction::None,
        ),
        mcp_only(
            "caller_fingerprint",
            ParamType::String,
            "Optional. Type-derived pull request schema fingerprint. Discover the owner's protocol_fingerprint before declaring this field; a mismatch raises protocol_skew before any pull.",
            Redaction::None,
        ),
        mcp_only(
            "caller_before_pr",
            ParamType::Boolean,
            "Optional. Whether the executor's `review.timing` is `before_pr`. Diagnostic only: a claimed leaf runs the before-PR review the owner's ship contract captures, never the executor's own. After-landing review never affects admission.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const RECEIPT_LOOKUP: OperationSpec<DrainVerb> = OperationSpec {
    verb: DrainVerb::ReceiptLookup,
    cli_path: &[],
    tool_name: "orbit.drain.receipt.lookup",
    tool_description: concat!(
        "Read-only reconciliation of one distributed-drain admission request, served by the ",
        "workspace owner (`found`, `expired` or `not_found`). Rules: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Distributed drain tools`.",
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[&[
        required(mcp_only(
            "request_id",
            ParamType::String,
            "The durable request ID the original admission was made with. It is read verbatim; the stored receipt is never rewritten to match the caller's current binary.",
            Redaction::None,
        )),
        mcp_only(
            "machine_id",
            ParamType::String,
            "Optional receipt namespace: the machine the original request was made from. Defaults to this session's own machine. Naming another machine is cross-attempt inspection and requires operator capability.",
            Redaction::None,
        ),
        mcp_only(
            "lookup_schema",
            ParamType::Integer,
            "Optional lookup protocol version; defaults to 1. Versioned independently of admission, so an upgraded client can reconcile an old request. An incompatible version is refused — reconcile through owner claim inspection instead of minting a replacement request.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const PULL: OperationSpec<DrainVerb> = OperationSpec {
    verb: DrainVerb::Pull,
    cli_path: &[],
    tool_name: "orbit.task.pull",
    tool_description: concat!(
        "Admit the next ready, conflict-free backlog task for a distributed drain on the owner, ",
        "or answer `idle`. Admission and receipt rules: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Distributed drain tools`.",
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        required(mcp_only(
            "request_id",
            ParamType::String,
            "Durable unique ID for one intended admission, persisted by the caller before sending. Reuse it unchanged after any uncertainty: a retry replays the stored receipt and never admits a second task.",
            Redaction::None,
        )),
        required(mcp_only(
            "caller_version",
            ParamType::String,
            "The calling binary's version. It must equal the owner's.",
            Redaction::None,
        )),
        required(mcp_only(
            "caller_schema",
            ParamType::Integer,
            "The caller's distributed-drain wire-protocol schema version.",
            Redaction::None,
        )),
        required(mcp_only(
            "caller_before_pr",
            ParamType::Boolean,
            "Whether the executor's drain captured `review.timing = before_pr` at submission. Diagnostic only: a claimed leaf runs the before-PR review the owner's `ship` contract captures, never the executor's own. After-landing review never affects admission.",
            Redaction::None,
        )),
        mcp_only(
            "caller_fingerprint",
            ParamType::String,
            "Type-derived pull request fingerprint negotiated with orbit.drain.probe. A mismatch is refused as protocol_skew before deserialization; optional for historical requests.",
            Redaction::None,
        ),
        mcp_only(
            "review_gate",
            ParamType::Boolean,
            "Whether the executor's claimed PR leaf runs the before-PR review the `ship` contract captures. An owner with `review.timing = before_pr` refuses an executor that does not declare it as `before_pr_unsupported`. Omitted: `false`.",
            Redaction::None,
        ),
        mcp_only(
            "visual_resolution",
            ParamType::Integer,
            "Retired with visual review: accepted from an executor on an earlier build and ignored. Omit it.",
            Redaction::None,
        ),
        required(mcp_only(
            "run_context",
            ParamType::Object,
            "The calling drain: `run_id`, `job_name`, and an optional diagnostic `machine_name`.",
            Redaction::None,
        )),
        required(mcp_only(
            "ship",
            ParamType::Object,
            "The ship contract this owner resolves, exactly as `orbit.drain.probe` reported it. A new request carrying anything else is refused as `ship_contract_mismatch`, because the receipt freezes it.",
            Redaction::None,
        )),
        mcp_only(
            "crews",
            ParamType::Object,
            "The crews the executor can run: `runnable` (its window preflight's crew names), `default_crew` (what a task naming no crew runs as there) and `excluded` (crews it cannot run, with why). A task whose crew it cannot run is skipped and stays in the backlog. Omitted: every crew is admissible.",
            Redaction::None,
        ),
        mcp_only(
            "os",
            ParamType::String,
            "The executor's host OS: `linux`, `macos` or `windows`. A task tagged `os:<name>` is admitted only to an executor whose OS it names, and is otherwise skipped and stays in the backlog. Omitted: only tasks without an `os:` tag are admissible.",
            Redaction::None,
        ),
        mcp_only(
            "browser_kit",
            ParamType::Boolean,
            "Whether the executor's host has a verified headless browser kit. A task tagged `ui` is admitted only to an executor that declares one, and is otherwise skipped and stays in the backlog. Omitted: `false`.",
            Redaction::None,
        ),
        mcp_only(
            "admissible",
            ParamType::Object,
            "Work the executor's forecast has room for under auto-concurrency enforce: `keys` (class and complexity), `templates` and `unfit_templates` (profiled templates), and `unprofiled_template_classes` (base classes with no profile). Omitted: every class and complexity is admissible.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    additional_properties: false,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CLAIM_BIND: OperationSpec<DrainVerb> = OperationSpec {
    verb: DrainVerb::ClaimBind,
    cli_path: &[],
    tool_name: "orbit.drain.claim.bind",
    tool_description: concat!(
        "Bind an executor's local leaf run to its execution claim on the owner, moving it from ",
        "`claimed` to `running`. Fencing and idempotency: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Distributed drain tools`.",
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        required(mcp_only(
            "claim_id",
            ParamType::String,
            "The claim `orbit.task.pull` admitted to this machine.",
            Redaction::None,
        )),
        required(mcp_only(
            "run_id",
            ParamType::String,
            "The one local leaf run the executor created for this claim.",
            Redaction::None,
        )),
        required(mcp_only(
            "ship",
            ParamType::Object,
            "The ship contract the claim was admitted under, from its receipt.",
            Redaction::None,
        )),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CLAIM_SETTLE: OperationSpec<DrainVerb> = OperationSpec {
    verb: DrainVerb::ClaimSettle,
    cli_path: &[],
    tool_name: "orbit.drain.claim.settle",
    tool_description: concat!(
        "Settle an execution claim on the owner (accept handoff to review, record failure to ",
        "blocked, or release to backlog). Rules and replay: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Distributed drain tools`.",
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        ParamSpec {
            name: "claim_id",
            aliases: &[],
            param_type: ParamType::String,
            required: true,
            preserve_empty: false,
            default: None,
            redact: Redaction::None,
            mcp_description: Some(Description::Static("The claim being settled.")),
            cli: None,
        },
        mcp_only(
            "run_id",
            ParamType::String,
            "The leaf run bound to this claim, when one was bound.",
            Redaction::None,
        ),
        required(mcp_only(
            "settlement",
            ParamType::Object,
            "The executor's durable settlement: `{\"AcceptHandoff\": <typed handoff>}` for a published pull request, `{\"Fail\": <evidence>}`, or `{\"Release\": <evidence>}` to hand an unfinished claim back. Nothing else settles a claim.",
            Redaction::None,
        )),
        mcp_only(
            "crew",
            ParamType::String,
            "Optional. The crew the leaf run resolved. Attribution only: the owner records it on the claim's settlement record, after any crew the settlement's own evidence names, and never uses it to validate or decide the settlement.",
            Redaction::None,
        ),
        mcp_only(
            "crew_model",
            ParamType::String,
            "Optional. The model the leaf's crew resolved to. Attribution only, like `crew`.",
            Redaction::None,
        ),
        mcp_only(
            "branch",
            ParamType::String,
            "Optional. The branch the leaf run's worktree recorded. Attribution only, like `crew`; the owner shows it so an operator can inspect the run.",
            Redaction::None,
        ),
        mcp_only(
            "worktree_path",
            ParamType::String,
            "Optional. The absolute path of the leaf run's worktree on the executing machine. Attribution only, like `branch`.",
            Redaction::None,
        ),
        mcp_only(
            "reasoning_effort",
            ParamType::String,
            "Optional. The effective reasoning effort of the leaf's main implementing invocation: its name (`low`, `medium`, `high`, `xhigh` or `max`), or `provider_default` when the provider's default applied. Omit it when the effort is unknown. Attribution only, like `crew`: the owner's agent scorecards count the attempt under it.",
            Redaction::None,
        ),
        mcp_only(
            "invocations",
            ParamType::Array,
            "Optional. Completed invocations of the leaf run (timestamps, activity, model, token buckets, provider cost, duration and dispatch identity). Attribution only, like `crew`: older followers omit it.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CLAIMS: OperationSpec<DrainVerb> = OperationSpec {
    verb: DrainVerb::Claims,
    cli_path: &[],
    tool_name: "orbit.drain.claims",
    tool_description: concat!(
        "List this workspace's execution claims read-only for inspection and recovery ",
        "diagnostics; `task_id` and `state` select. Fields and recovery rules: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Distributed drain tools`.",
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Read,
    params: &[&[
        mcp_only(
            "task_id",
            ParamType::String,
            "Optional. Only this task's claims.",
            Redaction::None,
        ),
        mcp_only(
            "state",
            ParamType::Enum(&[
                EnumValue::plain("active"),
                EnumValue::plain("settled"),
                EnumValue::plain("all"),
            ]),
            "Optional. `active` for unsettled claims, `settled` for settled ones, `all` (the default) for both. Recovery reads should pass `active` or a `task_id`.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

const CLAIM_EFFORT: OperationSpec<DrainVerb> = OperationSpec {
    verb: DrainVerb::ClaimEffort,
    cli_path: &[],
    tool_name: "orbit.drain.claim.effort",
    tool_description: concat!(
        "Report after the fact the reasoning effort and model a claimed leaf ran at when ",
        "settlement carried none (attribution only). Rules: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Distributed drain tools`.",
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        required(mcp_only(
            "claim_id",
            ParamType::String,
            "The settled claim whose leaf ran on this machine.",
            Redaction::None,
        )),
        required(mcp_only(
            "run_id",
            ParamType::String,
            "The leaf run bound to that claim.",
            Redaction::None,
        )),
        required(mcp_only(
            "reasoning_effort",
            ParamType::String,
            "The effective reasoning effort of the leaf's main implementing invocation, read from this machine's own records: its name (`low`, `medium`, `high`, `xhigh` or `max`), or `provider_default` when the provider's default applied. Never sent for an unknown effort.",
            Redaction::None,
        )),
        mcp_only(
            "crew_model",
            ParamType::String,
            "The model of that same implementing invocation (else of its latest matching launch record), read from this machine's own records. Omitted when unknown; never derived from a crew name or configuration.",
            Redaction::None,
        ),
        mcp_only(
            "crew",
            ParamType::String,
            "The crew the leaf run actually used, read from this machine's own run record. Sent with the same report as `crew_model`, so the owner keys the attempt to this crew and model together when the task was re-crewed between claims. Omitted when unknown; an owner that predates it ignores the field.",
            Redaction::None,
        ),
        mcp_only(
            "invocations",
            ParamType::Array,
            "Optional. Completed invocations of the leaf run (timestamps, activity, model, token buckets, provider cost, duration and dispatch identity), recorded idempotently beside the claim. Omitted when none exist.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

/// Refusal hint for `orbit.drain.claim.observe` calls that omit `claim_id` or `run_id`.
pub const CLAIM_OBSERVE_SWEEP_CLOCK_HINT: &str =
    "the host's sweep clock sends this report; agents do not call it";

const CLAIM_OBSERVE: OperationSpec<DrainVerb> = OperationSpec {
    verb: DrainVerb::ClaimObserve,
    cli_path: &[],
    tool_name: "orbit.drain.claim.observe",
    tool_description: concat!(
        "Report that a claimed leaf is still running on this machine, and whether it is stalled ",
        "on its own memory limit (diagnostic only). The host's sweep clock sends this report; ",
        "agents do not call it. Rules: the orbit skill's ",
        "tool-surface-registry-drain.md reference, section `Distributed drain tools`.",
    ),
    cli_about: "",
    cli_help: CliHelp::NONE,
    effect: Effect::Write,
    params: &[&[
        required(mcp_only(
            "claim_id",
            ParamType::String,
            "The claimed or running claim whose leaf runs on this machine.",
            Redaction::None,
        )),
        required(mcp_only(
            "run_id",
            ParamType::String,
            "The leaf run bound to that claim.",
            Redaction::None,
        )),
        mcp_only(
            "memory_stalled_since",
            ParamType::String,
            "RFC 3339 time the run's sustained stall on its own memory limit began, read from this machine's own records. Omitted when the run is not stalled, which clears an earlier report.",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Warn,
    additional_properties: true,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

operation_registry! {
    noun: DRAIN;
    /// The drain verbs, joining their specs to exhaustive surface tables.
    pub enum DrainVerb;
    /// Operations in their original registration order.
    pub const DRAIN_OPERATIONS;
    {
        /// `orbit.drain.probe`.
        Probe => PROBE,
        /// `orbit.drain.receipt.lookup`.
        ReceiptLookup => RECEIPT_LOOKUP,
        /// `orbit.task.pull`.
        Pull => PULL,
        /// `orbit.drain.claim.bind`.
        ClaimBind => CLAIM_BIND,
        /// `orbit.drain.claim.settle`.
        ClaimSettle => CLAIM_SETTLE,
        /// `orbit.drain.claims`.
        Claims => CLAIMS,
        /// `orbit.drain.claim.effort`.
        ClaimEffort => CLAIM_EFFORT,
        /// `orbit.drain.claim.observe`.
        ClaimObserve => CLAIM_OBSERVE,
    }
}
