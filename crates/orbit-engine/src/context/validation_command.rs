//! One admitted shell invocation. The engine supplies the checkout, timeout and
//! resolved child environment. Only the host port can launch it.

use orbit_common::{Env, OrbitError};
use orbit_exec::{
    EnvironmentMode, ExecRequest, NoSandbox, StdinMode, SupervisedOutcome, run_process_supervised,
};
use std::path::Path;

/// Run one attempt. Keep supervisor stops separate from command output.
pub trait CommandPort: Send + Sync {
    /// Return the complete supervised result, including unsuccessful exits.
    fn run(&self, request: CommandRequest<'_>) -> Result<SupervisedOutcome, OrbitError>;
}

/// The validation runner constructs this after binding isolated build output
/// and opening its private evidence directory. A port can inspect these inputs
/// without needing any access to the evidence store.
pub struct CommandRequest<'a> {
    pub(crate) workspace: &'a Path,
    pub(crate) command: &'a str,
    pub(crate) timeout_ms: u64,
    pub(crate) environment: Vec<(String, String)>,
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) process_inputs: &'a Env,
}

impl CommandRequest<'_> {
    /// The checkout selected for this particular attempt.
    pub fn workspace(&self) -> &Path {
        self.workspace
    }

    /// The trimmed command admitted for this checkout.
    pub fn command(&self) -> &str {
        self.command
    }

    /// Per-attempt budget after any overall deadline was applied.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    /// Read a child input, for example the location of a test summary.
    pub fn variable(&self, key: &str) -> Option<&str> {
        self.environment
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// Apply the host's supervision policy independently of the cleared and
    /// explicitly populated child environment.
    pub fn execute(self, inputs: &Env) -> Result<SupervisedOutcome, OrbitError> {
        run_process_supervised(
            inputs,
            &ExecRequest {
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), self.command.to_string()],
                current_dir: Some(self.workspace.to_string_lossy().into_owned()),
                timeout_ms: Some(self.timeout_ms),
                stdin_mode: StdinMode::Null,
                environment_mode: EnvironmentMode::ClearAndSet(self.environment),
                debug: false,
            },
            &NoSandbox,
        )
    }
}

/// Fixture adapter using the test host's delivery inputs.
#[cfg(any(test, feature = "test-support"))]
pub struct LocalCommand;

#[cfg(any(test, feature = "test-support"))]
impl CommandPort for LocalCommand {
    fn run(&self, request: CommandRequest<'_>) -> Result<SupervisedOutcome, OrbitError> {
        let inputs = request.process_inputs;
        request.execute(inputs)
    }
}
