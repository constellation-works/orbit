//! Stored-layer execution identity: [`Stored`] methods and the [`RuntimeKernel`] forwarders to
//! them.

use crate::RuntimeKernel;
use crate::stored::Stored;

impl RuntimeKernel {
    /// Registry-owning composition supplies stable machine identity; Core never discovers it.
    pub fn with_automation_machine_identity(self, machine_id: Option<String>) -> Self {
        self.with_automation_execution_location(machine_id.map(|machine_id| {
            orbit_types::task::ExecutionLocation {
                machine_id,
                machine_name: None,
            }
        }))
    }

    /// Supply the executing machine's stable identity and configured display name.
    pub fn with_automation_execution_location(
        mut self,
        location: Option<orbit_types::task::ExecutionLocation>,
    ) -> Self {
        self.stored_mut().set_execution_location(location);
        self
    }

    pub fn automation_machine_identity(&self) -> Option<&str> {
        self.stored().automation_machine_identity()
    }

    pub fn automation_execution_location(&self) -> Option<&orbit_types::task::ExecutionLocation> {
        self.stored().automation_execution_location()
    }
}

impl Stored {
    pub fn automation_machine_identity(&self) -> Option<&str> {
        self.automation_execution_location()
            .map(|location| location.machine_id.as_str())
    }

    pub fn automation_execution_location(&self) -> Option<&orbit_types::task::ExecutionLocation> {
        self.automation_execution_location.as_deref()
    }
}
