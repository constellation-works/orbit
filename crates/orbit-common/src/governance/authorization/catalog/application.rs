use orbit_types::tool::McpCapability;

use super::{GOVERNED_OPERATIONS, GovernedOperation, TASK_GRANT_TOOLS_OPERATION_ID, governed_tool};

/// The closed built-in application-consent ceiling table. A consent may
/// narrow a row and may not exceed it. `orbit.auto_task.add` and
/// `orbit.auto_task.update` are callback-only: the exact form is refused,
/// and every add field except `workspace` must be `artifact_json`.
pub const APPLICATION_OPERATION_CEILINGS: &[ApplicationOperationCeiling] = &[
    ApplicationOperationCeiling {
        tool: "orbit.task.update",
        exact_fields: &["id", "status", "comment", "workspace"],
        constrained_entry: true,
        constrained_callback: true,
        constrained_fields: &[
            "id",
            "status",
            "comment",
            "note",
            "plan",
            "execution_summary",
            "workspace",
        ],
    },
    ApplicationOperationCeiling {
        tool: "orbit.decision.answer",
        exact_fields: &["id", "answer", "note", "workspace"],
        constrained_entry: false,
        constrained_callback: false,
        constrained_fields: &[],
    },
    ApplicationOperationCeiling {
        tool: "orbit.task.show",
        exact_fields: &[],
        constrained_entry: false,
        constrained_callback: true,
        constrained_fields: &["id", "fields", "workspace"],
    },
    ApplicationOperationCeiling {
        tool: "orbit.task.artifact.get",
        exact_fields: &[],
        constrained_entry: false,
        constrained_callback: true,
        constrained_fields: &["id", "path", "workspace"],
    },
    ApplicationOperationCeiling {
        tool: "orbit.auto_task.add",
        exact_fields: &[],
        constrained_entry: false,
        constrained_callback: true,
        constrained_fields: &[
            "name",
            "description",
            "schedule",
            "template",
            "dedupe",
            "workspace",
        ],
    },
    ApplicationOperationCeiling {
        tool: "orbit.auto_task.update",
        exact_fields: &[],
        constrained_entry: false,
        constrained_callback: true,
        constrained_fields: &["name", "enabled", "workspace"],
    },
];

/// Statuses an exact `orbit.task.update` operation may set.
pub const APPLICATION_EXACT_TASK_STATUSES: &[&str] = &["backlog", "done", "rejected", "archived"];

/// Statuses a constrained `orbit.task.update` may name as `const` or
/// `one_of`. Every other target needs a `transition` constraint.
pub const APPLICATION_DIRECT_TASK_STATUSES: &[&str] = &["done", "rejected", "archived"];

/// Statuses a constrained `orbit.task.update` `transition` may target.
pub const APPLICATION_TRANSITION_TASK_STATUSES: &[&str] = &[
    "in-progress",
    "review",
    "done",
    "rejected",
    "archived",
    "backlog",
];

/// The only statuses a `transition` to `backlog` may start from. `backlog`
/// from `proposed`, `someday` or `blocked` approves work for dispatch, so it
/// is never application authority.
pub const APPLICATION_BACKLOG_TRANSITION_SOURCES: &[&str] = &["review", "in-progress"];

/// Fields `orbit.task.show` may return to a constrained callback.
pub const APPLICATION_TASK_SHOW_FIELDS: &[&str] = &[
    "id",
    "status",
    "tags",
    "terminal",
    "artifacts",
    "crew",
    "updated_at",
    "execution_summary",
];

/// How an operator repeats a pilot assessment the caller was refused.
pub const TASK_REPILOT_REMEDY: &str = "An operator can run `orbit task repilot <task-id>` on \
     the owning workspace outside a managed activity.";

/// Input-dependent floors. The tool chokepoint applies each one whose
/// trigger the input meets; application consent reads them by field name to
/// refuse such inputs outright, whatever their value.
pub const INPUT_DEPENDENT_OPERATION_FLOORS: &[InputOperationFloor] = &[
    floor(
        "orbit.pipeline.invoke",
        "default_input",
        "orbit.routine.control",
        InputFloorTrigger::True,
    ),
    floor(
        "orbit.auto_task.update",
        "expected_enabled",
        "orbit.routine.control",
        InputFloorTrigger::Present,
    ),
    floor(
        "orbit.auto_task.mint",
        "acknowledge_unconditional",
        "orbit.routine.control",
        InputFloorTrigger::Present,
    ),
    // [granted-tools §1] A grant lifts an activity's deny list, so writing
    // one is operator authority. Keyed on presence: an empty list clears a
    // grant, which is a change. An auto-task definition's grant is copied to
    // every task it mints.
    floor(
        "orbit.task.add",
        "granted_tools",
        TASK_GRANT_TOOLS_OPERATION_ID,
        InputFloorTrigger::Present,
    ),
    floor(
        "orbit.task.update",
        "granted_tools",
        TASK_GRANT_TOOLS_OPERATION_ID,
        InputFloorTrigger::Present,
    ),
    floor(
        "orbit.auto_task.add",
        "granted_tools",
        TASK_GRANT_TOOLS_OPERATION_ID,
        InputFloorTrigger::Present,
    ),
    floor(
        "orbit.auto_task.update",
        "granted_tools",
        TASK_GRANT_TOOLS_OPERATION_ID,
        InputFloorTrigger::Present,
    ),
    InputOperationFloor {
        remedy: Some(TASK_REPILOT_REMEDY),
        handler_records: true,
        ..floor(
            "orbit.task.update",
            "repilot",
            "orbit.task.repilot",
            InputFloorTrigger::True,
        )
    },
    floor(
        "orbit.auto_task.list",
        "view",
        "orbit.workflow.run.show",
        InputFloorTrigger::Equals("bounded"),
    ),
];

/// When an input field triggers an [`InputOperationFloor`] at the tool
/// chokepoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFloorTrigger {
    /// The field is present, whatever its value: an empty list still writes.
    Present,
    /// The field is the JSON boolean `true`.
    True,
    /// The field is this JSON string.
    Equals(&'static str),
}

/// One input-dependent floor: a `tool` input whose `field` meets `trigger`
/// additionally requires the governed operation `operation`, beside the
/// tool's own row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputOperationFloor {
    /// Canonical built-in tool name.
    pub tool: &'static str,
    /// Input field the floor reads.
    pub field: &'static str,
    /// Governed operation the input additionally requires.
    pub operation: &'static str,
    /// Value condition under which the chokepoint applies the floor.
    pub trigger: InputFloorTrigger,
    /// Sentence appended to a capability denial of this floor.
    pub remedy: Option<&'static str>,
    /// The handler this input reaches records its own decision on
    /// `operation`, so the chokepoint refuses without recording a success and
    /// the audit trail counts the authorization once.
    pub handler_records: bool,
}

impl InputOperationFloor {
    /// Whether a `tool` call with `input` meets this floor.
    pub fn applies(&self, tool: &str, input: &serde_json::Value) -> bool {
        if self.tool != tool {
            return false;
        }
        let Some(value) = input.get(self.field) else {
            return false;
        };
        match self.trigger {
            InputFloorTrigger::Present => true,
            InputFloorTrigger::True => value.as_bool() == Some(true),
            InputFloorTrigger::Equals(expected) => value.as_str() == Some(expected),
        }
    }
}

/// One row of the closed built-in application-consent ceiling. A consent may
/// narrow a row, never exceed it; a built-in without a row is refused. Every
/// admitted call still passes the ordinary domain lifecycle checks, and no
/// row grants a capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApplicationOperationCeiling {
    /// Canonical built-in tool name.
    pub tool: &'static str,
    /// Keys an exact (`input`, schema v1) operation may carry, entry or
    /// callback. Empty means the exact form is refused.
    pub exact_fields: &'static [&'static str],
    /// Whether a constrained (`fields`) entry operation may name this tool.
    pub constrained_entry: bool,
    /// Whether a constrained completion callback may name this tool.
    pub constrained_callback: bool,
    /// Fields a constrained operation may list.
    pub constrained_fields: &'static [&'static str],
}

const fn floor(
    tool: &'static str,
    field: &'static str,
    operation: &'static str,
    trigger: InputFloorTrigger,
) -> InputOperationFloor {
    InputOperationFloor {
        tool,
        field,
        operation,
        trigger,
        remedy: None,
        handler_records: false,
    }
}

/// The ceiling row for a built-in tool, or `None` when application consent
/// can never name it.
pub fn application_operation_ceiling(tool: &str) -> Option<&'static ApplicationOperationCeiling> {
    APPLICATION_OPERATION_CEILINGS
        .iter()
        .find(|ceiling| ceiling.tool == tool)
}

/// Whether a consent may list `tool` as a completion callback: the ceiling
/// table's callback column, exact or constrained. An application-bound plugin
/// session sends every such tool to the host, where the consent witness is.
pub fn application_callback_tool(tool: &str) -> bool {
    application_operation_ceiling(tool)
        .is_some_and(|ceiling| ceiling.constrained_callback || !ceiling.exact_fields.is_empty())
}

/// Whether a built-in tool, or one of the input fields it would be called
/// with, carries an Operator floor in the governed-operation catalogue. Such
/// an operation is never application authority, whatever a consent says.
/// Derived from the catalogue rows, so a new operator-only row is covered
/// without editing a list here.
pub fn application_operator_floored<'a>(
    tool: &str,
    mut fields: impl Iterator<Item = &'a str>,
) -> bool {
    let operator_floor =
        |operation: &GovernedOperation| operation.allowed.contains(&McpCapability::Operator);
    if governed_tool(tool).is_some_and(operator_floor) {
        return true;
    }
    fields.any(|field| {
        INPUT_DEPENDENT_OPERATION_FLOORS
            .iter()
            .filter(|floor| floor.tool == tool && floor.field == field)
            .any(|floor| {
                GOVERNED_OPERATIONS
                    .iter()
                    .any(|row| row.id == floor.operation && operator_floor(row))
            })
    })
}
