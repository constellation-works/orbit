//! One required validation command, run the way both validation steps run it
//! [ORB-13915], in an environment resolved independently of the launcher and
//! classified when it fails for lack of a tool [ORB-13987].
//!
//! `claim_validate` and `candidate_validate` share this runner, so they see the
//! same shell, environment, timeout, output capture and failure text. The
//! environment is [`crate::HostEnvironment::validation_subprocess_environment`]: PATH
//! and toolchain locators from the owner's login shell (or configuration)
//! over the allowlisted agent environment. Which source decided PATH is
//! recorded on every run.
//!
//! A command that fails because a tool is missing — shell exit 127, a
//! `command not found`/`not found` diagnostic, `make`'s `Error 127`, a missing
//! cargo subcommand, or a guardrail's "`<tool>` is required … install" line
//! for a tool absent from the validation PATH — says nothing about the
//! candidate. Its failure carries the typed
//! `VALIDATION_ENVIRONMENT_MARKER` with the PATH and the missing tool, so
//! recovery, the failure handoff and claim settlement treat it as the host's
//! problem rather than the code's.
//!
//! A supervisor stop at the output capture limit or by a signal also says
//! nothing about the candidate. Its structured execution metadata supplies the
//! cause and carries the same validation-environment marker. Child output,
//! including printed supervision diagnostics, cannot establish a stop. The
//! refusal still names the first failure the captured output shows, so a stop
//! caused by a flood of identical failures says what they were [ORB-15870].
//!
//! Workspace-configured build output variables bind to host-owned output
//! outside the worker checkout, keyed by canonical source namespace. Commands
//! must honor these bindings; a workspace with no bindings allocates nothing.
//! This prevents reuse of binaries containing sandbox-only source paths.
//!
//! Captured output keeps a head, a tail and bounded nextest failure blocks
//! from each stream. A long stdout cannot drop short stderr; middle failure
//! blocks retain their scenario and nested assertion in durable evidence.
//! Omission markers disclose every cut. The failures a failed run names are read
//! from the complete streams first ([`RequiredCommandRun::failures`]), so a
//! failure in the dropped middle still counts [ORB-15375].
//! Host coverage refusals are also read from the complete streams, even on
//! nonzero exits: known-red failed tests cannot waive a skipped path.
//!
//! A command that exits zero after printing a `DEFERRED:` notice returned
//! without running a sandbox-confined path, because the host it ran on could
//! not apply the sandbox. Both validation steps run on the owner, outside any
//! agent sandbox, so a deferral there means the path was never executed
//! before delivery. [`RequiredCommandRun::deferral_failure`] refuses that
//! pass as the validation environment's failure. A command replayed for an
//! implementer's Bubblewrap deferral must also report executed tests
//! ([`RequiredCommandRun::replay_failure`]) [ORB-15287].
//! Replay coverage is checked before accepting known-red failures too.
//!
//! A command may also say what it ran [ORB-15131]. Every run gets
//! [`VALIDATION_SUMMARY_ENV`](execution::VALIDATION_SUMMARY_ENV), naming a
//! fresh file outside the checkout; a command that writes a
//! [`ValidationSummary`] there reports the selection it tested and how many
//! tests executed. A run given a selection gets it in
//! [`VALIDATION_SELECTION_ENV`](execution::VALIDATION_SELECTION_ENV) and must
//! test exactly that, so a base rerun of a diff-selecting command
//! (`make ci-test-affected`) tests what the candidate run tested rather than
//! the base's own, empty, diff.

mod build_output;
mod capture;
mod diagnostic;
mod execution;
mod failure;
mod guard;
mod run;

pub use crate::context::validation_command::{CommandPort, CommandRequest};
pub(in crate::executor::automation::vcs) use build_output::{
    HOST_VALIDATION_TARGETS_DIR, bind_host_output, host_validation_source,
    host_validation_target_key,
};
pub(in crate::executor::automation::vcs) use capture::capture;
pub(in crate::executor::automation::vcs) use execution::{
    MAX_VALIDATION_MESSAGE_BYTES, RequiredCommandRun, ValidationSummary, bounded_validation_text,
    environment_record, hold_failures, missing_tool,
};
pub(super) use failure::{failure_identities, normalize_output};
pub(in crate::executor::automation::vcs) use run::{
    Command, VALIDATION_TIMEOUT_MS, network_inconclusive,
};
