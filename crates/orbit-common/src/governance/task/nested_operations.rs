//! Nested task operations, preserving the shipped CLI and MCP contracts.

use orbit_types::tool::{McpIdRouteDeclaration, McpToolScope};

use super::aliased_task_id;
use super::operations::{TaskOperation, TaskVerb};
use crate::governance::operation::{
    CliArgKind, CliConstraint, CliHelp, Effect, ParamType, RETIRED_AGENT_FIELD, Redaction,
    RetiredField, UnknownFields, aliased, both, cli_only, defaulted, mcp_only, required,
};
use crate::governance::tool_schema::WORKSPACE_SELECTOR_DESCRIPTION;

pub(super) const ARTIFACT_PUT: TaskOperation = TaskOperation {
    verb: TaskVerb::ArtifactPut,
    cli_path: &["artifact", "put"],
    tool_name: "orbit.task.artifact.put",
    tool_description: concat!(
        "Store a workspace-confined file (up to 1 MiB) as a task artifact. Reserved paths ",
        "and rules: the orbit skill's tool-surface-registry-drain.md reference, section ",
        "`Artifact and recovery tools`.",
    ),
    cli_about: "Store a source file under a task's artifacts directory",
    cli_help: CliHelp {
        long_about: None,
        after_help: None,
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Write,
    params: &[&[
        required(aliased_task_id(both(
            "id",
            ParamType::String,
            "Task ID.",
            CliArgKind::Positional,
            "Task ID",
            Redaction::None,
        ))),
        required(aliased(
            both(
                "source_path",
                ParamType::String,
                "Source file inside workspace (write evidence under `.orbit/tmp/`).",
                CliArgKind::Positional,
                "Source file inside the workspace, up to 1 MiB",
                Redaction::None,
            ),
            &["sourcePath", "source-path"],
        )),
        aliased(
            both(
                "path",
                ParamType::String,
                "Relative artifact path (default: source name; `review-*` reserved except `review-report.json`).",
                CliArgKind::Flag {
                    long: "path",
                    delimiter: None,
                    aliases: &[],
                    visible_aliases: &[],
                    value_name: Some("ARTIFACT_PATH"),
                    multiple: false,
                },
                "Path in the task artifacts (default: the source file name)",
                Redaction::None,
            ),
            &["artifact_path", "artifactPath"],
        ),
        cli_only(
            "model",
            ParamType::String,
            CliArgKind::flag("model"),
            "Explicit agent model to persist on the task artifact update",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[RETIRED_AGENT_FIELD],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

/// The refusal's recovery for a write-target field: the tool has no file output,
/// and the CLI's `--out` flag is the route that writes the bytes to disk.
const ARTIFACT_FILE_ROUTE: &str = concat!(
    "the tool returns the artifact inline as UTF-8 `content` or base64 ",
    "`content_base64` and cannot write a file; to save it, use the CLI: ",
    "`orbit task artifact get <id> <path> --out <file>`",
);

pub(super) const ARTIFACT_GET: TaskOperation = TaskOperation {
    verb: TaskVerb::ArtifactGet,
    cli_path: &["artifact", "get"],
    tool_name: "orbit.task.artifact.get",
    tool_description: concat!(
        "Read one stored task artifact by owning task ID and path (list via ",
        "`orbit.task.show`). Returns bytes inline (UTF-8 `content`, base64 ",
        "`content_base64`, or viewable images); it cannot write a file. Rules: the ",
        "orbit skill's tool-surface-registry-drain.md, `Artifact and recovery tools`.",
    ),
    cli_about: "Read one stored artifact back out of a task",
    cli_help: CliHelp {
        long_about: None,
        after_help: None,
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Read,
    params: &[
        &[
            required(aliased_task_id(both(
                "id",
                ParamType::String,
                "Task ID.",
                CliArgKind::Positional,
                "Task ID that owns the artifact",
                Redaction::None,
            ))),
            required(aliased(
                both(
                    "path",
                    ParamType::String,
                    "Path from `orbit.task.show` (`field: \"artifacts\"`).",
                    CliArgKind::Positional,
                    "Artifact path, as `orbit task show <ID> --fields artifacts` lists it",
                    Redaction::None,
                ),
                &["artifact_path", "artifactPath"],
            )),
            cli_only(
                "out",
                ParamType::Path,
                CliArgKind::flag("out"),
                "Write the artifact's bytes to this file instead of printing them",
                Redaction::None,
            ),
        ],
        &[mcp_only(
            "workspace",
            ParamType::String,
            WORKSPACE_SELECTOR_DESCRIPTION,
            Redaction::None,
        )],
    ],
    at_least_one_of: &[],
    retired_fields: &[
        RETIRED_AGENT_FIELD,
        RetiredField::unknown_field("out", ARTIFACT_FILE_ROUTE),
        RetiredField::unknown_field("output", ARTIFACT_FILE_ROUTE),
        RetiredField::unknown_field("output_path", ARTIFACT_FILE_ROUTE),
        RetiredField::unknown_field("dest_path", ARTIFACT_FILE_ROUTE),
        RetiredField::unknown_field("dest", ARTIFACT_FILE_ROUTE),
        RetiredField::unknown_field("destination", ARTIFACT_FILE_ROUTE),
        RetiredField::unknown_field("destination_path", ARTIFACT_FILE_ROUTE),
        RetiredField::unknown_field("save_path", ARTIFACT_FILE_ROUTE),
        RetiredField::unknown_field("target_path", ARTIFACT_FILE_ROUTE),
    ],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: Some(McpToolScope::WorkspaceRequired),
    id_route: McpIdRouteDeclaration::Task,
};

pub(super) const LOCKS_LIST: TaskOperation = TaskOperation {
    verb: TaskVerb::LocksList,
    cli_path: &["locks", "list"],
    tool_name: "orbit.task.locks",
    tool_description: "List files currently locked by active Orbit tasks and reservations as JSON.",
    cli_about: "Show files locked by active (in-progress/review) tasks and reservations",
    cli_help: CliHelp {
        long_about: None,
        after_help: None,
        flag_order: &[],
        constraints: &[],
    },
    // Listing expires reservations and records their expiry.
    effect: Effect::Write,
    params: &[&[]],
    at_least_one_of: &[],
    retired_fields: &[],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

pub(super) const LOCKS_RESERVE: TaskOperation = TaskOperation {
    verb: TaskVerb::LocksReserve,
    cli_path: &["locks", "reserve"],
    tool_name: "orbit.task.locks.reserve",
    tool_description: "Attempt to atomically reserve either task-derived context files (`task_ids`) or \
                 direct file/directory selectors (`files`) and return either a reservation grant \
                 or a conflict list. Exactly one of `task_ids` or `files` must be provided.",
    cli_about: "Claim a file surface for a bounded window before starting work on it",
    cli_help: CliHelp {
        long_about: Some(
            "Claim a file surface for a bounded window before starting work on it.\n\nReserving is how work outside the task pipeline takes the same locks the pipeline takes: an editor session, a manual migration, a long refactor. The claim is atomic and either grants the whole surface or grants nothing and reports who holds the overlap.\n\n`--task` reserves that task's declared context surface, pruned and expanded exactly as conflict admission expands it. `--file` reserves selectors directly. Exactly one of the two — they are mutually exclusive forms.\n\nReservations expire on their own, so the TTL is the safety net for a session that dies holding one. Release early with `orbit task locks release <id> --confirm`; a denied reservation exits 3.\n\nReserving requires the `operator` or `runner` capability, same as releasing: a caller that can lock a surface out from under everyone else must be the same caller trusted to clear it. From a plain shell, set `ORBIT_OPERATOR=1`.\n\nDetails: the installed orbit skill reference `cli-command-details.md`.",
        ),
        after_help: Some(
            "The claim is atomic; a denied reservation exits 3. Requires operator or runner capability. Release early with `orbit task locks release <id> --confirm`.\n\nExamples:\n  orbit task locks reserve --task <TASK_ID>\n  orbit task locks reserve --file dir:crates/orbit-cli --ttl 2h\n  orbit task locks reserve --file file:README.md --json",
        ),
        flag_order: &[],
        constraints: &[
            CliConstraint::ConflictsWith("task_ids", "files"),
            CliConstraint::RequiredUnlessPresent("task_ids", "files"),
        ],
    },
    effect: Effect::Write,
    params: &[&[
        aliased(
            both(
                "task_ids",
                ParamType::StringList,
                "Task IDs in the bundle as a string or array of strings.",
                CliArgKind::Flag {
                    long: "task",
                    delimiter: Some(','),
                    aliases: &[],
                    visible_aliases: &[],
                    value_name: Some("TASK_ID"),
                    multiple: false,
                },
                "Task whose context surface to reserve (repeatable)",
                Redaction::None,
            ),
            &["taskIds", "task-ids"],
        ),
        both(
            "files",
            ParamType::StringList,
            "Canonical file or directory selectors to reserve (`file:...`, `dir:...`).",
            CliArgKind::Flag {
                long: "file",
                delimiter: Some(','),
                aliases: &[],
                visible_aliases: &[],
                value_name: Some("SELECTOR"),
                multiple: false,
            },
            "Selector to reserve directly: `file:...` or `dir:...` (repeatable)",
            Redaction::None,
        ),
        aliased(
            mcp_only(
                "ttl_seconds",
                ParamType::UnsignedInteger,
                "Optional reservation TTL in seconds. Defaults to 1800; max 86400.",
                Redaction::None,
            ),
            &["ttlSeconds", "ttl-seconds"],
        ),
        defaulted(
            cli_only(
                "ttl",
                ParamType::String,
                CliArgKind::Flag {
                    long: "ttl",
                    delimiter: None,
                    aliases: &[],
                    visible_aliases: &[],
                    value_name: Some("DURATION"),
                    multiple: false,
                },
                "How long the claim holds, e.g. `45m`; at most 24h",
                Redaction::None,
            ),
            "30m",
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[RETIRED_AGENT_FIELD],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

pub(super) const LOCKS_RELEASE: TaskOperation = TaskOperation {
    verb: TaskVerb::LocksRelease,
    cli_path: &["locks", "release"],
    tool_name: "orbit.task.locks.release",
    tool_description: "Release a previously granted task lock reservation.",
    cli_about: "Release a stale task lock reservation (operator/admin escape hatch)",
    cli_help: CliHelp {
        long_about: None,
        after_help: None,
        flag_order: &[],
        constraints: &[],
    },
    effect: Effect::Write,
    params: &[&[
        required(aliased(
            both(
                "reservation_id",
                ParamType::String,
                "Reservation ID to release.",
                CliArgKind::Positional,
                "Reservation ID to release (see `orbit task locks list --json`)",
                Redaction::None,
            ),
            &["reservationId", "reservation-id"],
        )),
        cli_only(
            "confirm",
            ParamType::Switch,
            CliArgKind::flag("confirm"),
            "Confirm release of the reservation",
            Redaction::None,
        ),
    ]],
    at_least_one_of: &[],
    retired_fields: &[RETIRED_AGENT_FIELD],
    unknown_fields: UnknownFields::Refuse,
    additional_properties: false,
    mcp_scope: None,
    id_route: McpIdRouteDeclaration::Unspecified,
};

/// Recovery for an artifact-get write-target field, or `None` when `field` is not one.
///
/// The names are the registry's write targets (`out`, `destination_path` and
/// the rest). The text says the tool returns the artifact inline and names
/// `orbit task artifact get <id> <path> --out <file>`.
pub fn artifact_get_write_target_route(field: &str) -> Option<&'static str> {
    ARTIFACT_GET.retired_fields.iter().find_map(|retired| {
        if retired.name == field && retired.replacement == ARTIFACT_FILE_ROUTE {
            Some(ARTIFACT_FILE_ROUTE)
        } else {
            None
        }
    })
}
