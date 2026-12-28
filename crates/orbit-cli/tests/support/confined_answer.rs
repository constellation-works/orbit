//! The deferral for tests that answer a decision, or stop a shipped review,
//! through the built `orbit` binary. Both refuse a kernel-confined process, and
//! a child inherits this process's confinement, as inside an agent sandbox.

use std::io::Write;

/// Whether this process cannot act as the operator, after printing the deferral
/// naming `test`. Call it just before the first step that needs the operator to
/// get past that refusal, so the assertions before it still run.
#[expect(
    clippy::disallowed_methods,
    reason = "deferral evidence must bypass test output capture"
)]
pub(crate) fn defer_confined_answer(test: &str) -> bool {
    if !orbit_common::governance::authorization::process_is_confined() {
        return false;
    }
    let _ = writeln!(
        std::io::stderr(),
        "{} kernel-confined process cannot act as the operator: {test}: run it from an unconfined session",
        orbit_types::workflow::HOST_TEST_DEFERRED_PREFIX
    );
    true
}
