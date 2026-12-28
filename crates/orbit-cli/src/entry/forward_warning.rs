//! The renamed-workspace and renamed-command warnings of one invocation.

use crate::output::common::sink::OutputMode;

/// Where a forward warning goes. A table or plain run prints it as it is
/// raised. A machine mode owes stderr one JSON object when the command fails
/// (STD-01 R19), so there it waits for [`Self::release`].
pub(crate) struct ForwardWarning {
    hold: bool,
    held: Vec<String>,
}

impl ForwardWarning {
    pub(crate) fn new(mode: OutputMode) -> Self {
        Self {
            hold: matches!(mode, OutputMode::Json | OutputMode::Ndjson),
            held: Vec::new(),
        }
    }

    pub(crate) fn raise(&mut self, warning: &str) {
        if self.hold {
            self.held.push(warning.to_owned());
        } else {
            eprintln!("warning: {warning}");
        }
    }

    /// Print what was held. Only a command that succeeded calls this.
    pub(crate) fn release(&mut self) {
        for warning in self.held.drain(..) {
            eprintln!("warning: {warning}");
        }
    }
}
