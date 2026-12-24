//! Capability checks for tests and for `orbit plugin test`, which defers its
//! cases rather than spawn a backend where the apply is refused; production
//! dispatch keeps its fail-closed spawn path.

use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Set only by [`force_seatbelt_refusal_for_test`], which production code
/// cannot call: it exists only under the `test-support` feature.
static FORCED_SEATBELT_REFUSAL: AtomicBool = AtomicBool::new(false);

/// Result of checking Seatbelt state and, when needed, applying a permissive
/// profile to a harmless child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxExecApplyProbe {
    /// The child ran successfully under the profile.
    Applied,
    /// The kernel reports an existing sandbox, or the child apply was refused
    /// (exit 71 with `sandbox_apply` in stderr).
    ApplyRefused(String),
    /// No trusted executable wrapper exists. This is not a skippable refusal.
    BinaryAbsent(String),
    /// Spawn, deadline, or an unexpected child failure. Tests must fail.
    Failed(String),
    /// Seatbelt is not used on this operating system; cross-platform tests run.
    NotMacos,
}

impl SandboxExecApplyProbe {
    /// Return whether a sandbox-dependent test should run, printing a named
    /// [`seatbelt_deferral_notice`] directly to stderr for an apply refusal
    /// only.
    ///
    /// Panics for missing binaries, unexpected failures, or a refusal when
    /// `ORBIT_REQUIRE_SANDBOX_EXEC=1`. A skipped run is never host evidence.
    #[expect(
        clippy::disallowed_methods,
        reason = "deferral evidence must bypass test output capture"
    )]
    pub fn test_guard(&self, env: &orbit_common::EnvSnapshot, test: &str) -> bool {
        let required = env.orbit_require_sandbox_exec() == Some(std::ffi::OsStr::new("1"));
        match self.guard_with_writer(test, required, &mut std::io::stderr()) {
            Ok(run) => run,
            Err(reason) => panic!("sandbox-exec test prerequisite failed: {test}: {reason}"),
        }
    }

    pub(super) fn guard_with_writer(
        &self,
        test: &str,
        required: bool,
        output: &mut impl Write,
    ) -> Result<bool, String> {
        match self {
            Self::Applied | Self::NotMacos => Ok(true),
            Self::ApplyRefused(reason) if !required => {
                let notice = format!("{}\n", seatbelt_deferral_notice(test, reason));
                output
                    .write_all(notice.as_bytes())
                    .map_err(|error| format!("write skip notice: {error}"))?;
                Ok(false)
            }
            Self::ApplyRefused(reason) => Err(format!("ORBIT_REQUIRE_SANDBOX_EXEC=1: {reason}")),
            Self::BinaryAbsent(reason) | Self::Failed(reason) => Err(reason.clone()),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
pub(super) struct ApplyResult {
    pub(super) success: bool,
    pub(super) exit_code: Option<i32>,
    pub(super) stderr: String,
}

/// The line a test prints when it returns without exercising its
/// Seatbelt-confined path because `sandbox-exec` cannot apply a profile here,
/// as inside an agent lane whose own Seatbelt sandbox refuses a nested one.
/// An implementer's gate hands it off as a deferred sandbox validation, and a
/// native validation run that still prints it is refused [ORB-15409].
pub fn seatbelt_deferral_notice(test: &str, detail: &str) -> String {
    format!(
        "{} {test}: {detail}",
        orbit_types::workflow::SEATBELT_DEFERRAL_PREFIX
    )
}

/// Probe once per process. If the kernel does not report an existing sandbox,
/// use a trusted absolute wrapper, a permissive profile and `/usr/bin/true`.
/// The child has a ten-second deadline and capped output. This diagnostic does
/// not change production sandbox behavior.
///
/// A permissive `(allow default)` profile can be applied nested inside
/// another permissive profile, so the apply alone reports `Applied` for a
/// process that is already sandboxed and whose real deny-default profile
/// could never be applied there. `probe_platform` therefore also asks the
/// kernel directly whether this process is already sandboxed.
pub fn probe_sandbox_exec_apply() -> &'static SandboxExecApplyProbe {
    static PROBE: OnceLock<SandboxExecApplyProbe> = OnceLock::new();
    static FORCED: OnceLock<SandboxExecApplyProbe> = OnceLock::new();
    if FORCED_SEATBELT_REFUSAL.load(Ordering::SeqCst) {
        return FORCED.get_or_init(|| {
            SandboxExecApplyProbe::ApplyRefused(
                "sandbox_apply refused by ORBIT_TEST_FORCE_SEATBELT_REFUSAL".to_string(),
            )
        });
    }
    PROBE.get_or_init(probe_platform)
}

/// Test seam reproducing a nested-Seatbelt lane on any host: after this
/// call the probe reports the apply refused, so sandbox-gated tests print
/// their sanctioned deferral notice and skip exactly as they do inside a
/// macOS agent sandbox.
///
/// This setter exists only under the `test-support` feature, enabled solely
/// from `[dev-dependencies]`. No production code calls it and nothing in
/// this crate reads an environment variable to set it, so an inherited
/// variable cannot reroute a production `orbit plugin test` run; only a
/// test harness that explicitly installs the refusal (from its own child
/// process, before the guard or gate runs) sees it.
#[cfg(feature = "test-support")]
pub fn force_seatbelt_refusal_for_test() {
    FORCED_SEATBELT_REFUSAL.store(true, Ordering::SeqCst);
}

/// Shared guard for tests that actually launch a Seatbelt-confined backend.
/// On other platforms this returns true without spawning a child.
pub fn macos_sandbox_test_guard(env: &orbit_common::EnvSnapshot, test: &str) -> bool {
    probe_sandbox_exec_apply().test_guard(env, test)
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn classify_apply_result(
    result: Option<Result<ApplyResult, String>>,
) -> SandboxExecApplyProbe {
    match result {
        None => {
            SandboxExecApplyProbe::BinaryAbsent(super::spawn::sandbox_exec_unavailable_message())
        }
        Some(Err(reason)) => SandboxExecApplyProbe::Failed(reason),
        Some(Ok(ApplyResult { success: true, .. })) => SandboxExecApplyProbe::Applied,
        Some(Ok(ApplyResult {
            exit_code: code,
            stderr,
            ..
        })) => {
            let reason = format!("permissive profile exited with {code:?}: {}", stderr.trim());
            if code == Some(orbit_types::workflow::SEATBELT_APPLY_REFUSAL_EXIT)
                && stderr.contains("sandbox_apply")
            {
                SandboxExecApplyProbe::ApplyRefused(reason)
            } else {
                SandboxExecApplyProbe::Failed(reason)
            }
        }
    }
}

/// Whether the kernel reports this process already runs under Seatbelt.
/// `sandbox_check` with no operation answers that for the calling process;
/// it does not depend on whether a particular nested profile would apply.
#[cfg(target_os = "macos")]
fn current_process_is_sandboxed() -> bool {
    // SAFETY: This declaration must match libsandbox's C ABI, including the pid, operation, filter type, return type, and variadic arguments.
    unsafe extern "C" {
        fn sandbox_check(
            pid: libc::pid_t,
            operation: *const libc::c_char,
            filter_type: libc::c_int,
            ...
        ) -> libc::c_int;
    }
    // SAFETY: `sandbox_check` with a null operation takes no filter argument
    // and only reads the calling process's sandbox state.
    unsafe { sandbox_check(libc::getpid(), std::ptr::null(), 0) > 0 }
}

#[cfg(target_os = "macos")]
fn probe_platform() -> SandboxExecApplyProbe {
    use orbit_common::process::run_bounded_capped;
    use std::process::Command;
    use std::time::Duration;

    if current_process_is_sandboxed() {
        return SandboxExecApplyProbe::ApplyRefused(
            "sandbox_check reports this process already runs inside a Seatbelt sandbox".to_string(),
        );
    }
    let Some(path) = super::spawn::sandbox_exec_path() else {
        return classify_apply_result(None);
    };
    let result = run_bounded_capped(
        Command::new(path).args(["-p", "(version 1) (allow default)", "/usr/bin/true"]),
        Duration::from_secs(10),
        64 * 1024,
    )
    .map(|output| ApplyResult {
        success: output.status.success(),
        exit_code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
    .map_err(|error| error.to_string());
    classify_apply_result(Some(result))
}

#[cfg(not(target_os = "macos"))]
fn probe_platform() -> SandboxExecApplyProbe {
    SandboxExecApplyProbe::NotMacos
}
