use super::{TASK_GRANT_TOOLS_OPERATION_ID, TASK_LINK_DELIVERY_OPERATION_ID};

/// How an agent or operator repeats a pilot assessment the caller was refused.
pub const TASK_REPILOT_REMEDY: &str = "An operator can also run \
     `orbit task repilot <task-id>` on the owning workspace outside a managed activity.";

/// How a session without operator capability lists auto-tasks when the
/// bounded view was refused.
const AUTO_TASK_LIST_BOUNDED_VIEW_REMEDY: &str = "Omit `view` to list without \
     the bounded view; the bounded view needs operator capability.";

/// Who links a manually opened pull request when the caller was refused.
pub const TASK_LINK_DELIVERY_REMEDY: &str = "A manual delivery link is written from a session \
     the operator served with operator authority, by the operator's own `orbit task update \
     <task-id> --delivery-pr <number> --delivery-head <commit>`, or, on a host where the operator \
     turned on `machine.delivery.agent_link`, by an identified agent session.";

/// Input-dependent floors. The tool chokepoint applies each one whose
/// trigger the input meets.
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
    // A manual delivery link stands in for Orbit's own proof that a pull
    // request is the task's delivery, so writing one is operator authority.
    // Keyed on presence of any of its fields; the handler records the one
    // decision for the link.
    link_delivery_floor("delivery_pr"),
    link_delivery_floor("delivery_head"),
    link_delivery_floor("delivery_reading"),
    InputOperationFloor {
        remedy: Some(AUTO_TASK_LIST_BOUNDED_VIEW_REMEDY),
        ..floor(
            "orbit.auto_task.list",
            "view",
            "orbit.workflow.run.show",
            InputFloorTrigger::Equals("bounded"),
        )
    },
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

const fn link_delivery_floor(field: &'static str) -> InputOperationFloor {
    InputOperationFloor {
        remedy: Some(TASK_LINK_DELIVERY_REMEDY),
        handler_records: true,
        ..floor(
            "orbit.task.update",
            field,
            TASK_LINK_DELIVERY_OPERATION_ID,
            InputFloorTrigger::Present,
        )
    }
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
