//! Runtime layers and the operations Core builds on them.

mod builders;
mod forwarders;
mod permalink;

use orbit_common::Env;
use std::sync::OnceLock;

pub use builders::*;
pub use forwarders::*;
#[cfg(not(feature = "test-support"))]
pub(crate) use orbit_runtime::*;
// The env variant's only caller is the Linux-only process-cleanup test, so
// its re-export carries the same target gate.
#[cfg(all(test, target_os = "linux"))]
pub(crate) use tests::isolation::run_isolated_test_with_env;
// Every layer's mutable fixtures share this isolation launcher.
#[cfg(test)]
pub(crate) use tests::isolation::run_isolated_test;

#[cfg(feature = "test-support")]
pub use orbit_runtime::*;

/// The environment `main` captured, kept where runtimes and core operations
/// resolve it.
static CAPTURED_ENV: OnceLock<Env> = OnceLock::new();

/// Run the sandbox's Git protection scan on the registered checkout.
pub(crate) fn check_git_protection(rt: &Base) -> Result<(), orbit_common::OrbitError> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        git_sandbox::scan_checkout(&rt.paths().repo_root)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err(orbit_common::OrbitError::CapabilityRefused(
            "Git protection scan is only available on Linux and macOS".to_string(),
        ))
    }
}

/// The reason a Git protection hold cannot be released yet, or `None`
/// once a read-only rescan of the registered checkout succeeds.
///
/// Only a clean scan is clearance. A scan that stops on another refusal or
/// an I/O error may stop before it reaches the escape that caused the
/// hold, so it keeps the hold and is logged for the operator.
pub(crate) fn git_protection_unresolved(rt: &Base) -> Option<orbit_common::OrbitError> {
    match check_git_protection(rt) {
        Ok(()) => None,
        Err(error) => {
            if !matches!(error, orbit_common::OrbitError::GitObjectLinkEscape(_)) {
                tracing::warn!(
                    error = %error,
                    "Git protection rescan was inconclusive; a held pilot stays held \
                     until a scan of the registered checkout succeeds"
                );
            }
            Some(error)
        }
    }
}

/// Build the exact task permalink `<origin>/t/<id>` when
/// `machine.web.public_url` is configured on this runtime's machine.
pub(crate) fn task_permalink_url(rt: &Base, task_id: &str) -> Option<String> {
    permalink::build_task_permalink(&rt.global_root(), task_id)
}

/// Build the exact run permalink `<origin>/r/<id>` (with `?machine=` and
/// `&workspace=` when known) using `run.executed_on.machine_id` or local
/// machine identity when `machine.web.public_url` is configured.
pub(crate) fn run_permalink_url(
    rt: &Stored,
    run: &orbit_types::workflow::JobRun,
) -> Option<String> {
    run_permalink_for_location(rt, &run.run_id, run.executed_on.as_ref(), None)
}

/// Build the exact run permalink for `run_id` using an optional execution
/// location and optional workspace override.
pub(crate) fn run_permalink_for_location(
    rt: &Stored,
    run_id: &str,
    executed_on: Option<&orbit_types::task::ExecutionLocation>,
    workspace_override: Option<&str>,
) -> Option<String> {
    let machine_id = resolve_run_machine_id(rt, executed_on);
    let workspace_id = resolve_run_workspace_id(rt.base(), workspace_override);
    permalink::build_run_permalink(
        &rt.base().global_root(),
        run_id,
        machine_id.as_deref(),
        workspace_id.as_deref(),
    )
}

fn resolve_run_machine_id(
    rt: &Stored,
    executed_on: Option<&orbit_types::task::ExecutionLocation>,
) -> Option<String> {
    executed_on
        .map(|loc| loc.machine_id.trim())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            rt.automation_machine_identity()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            orbit_registry::inspect_machine_identity(&rt.base().global_root())
                .ok()
                .and_then(|identity| {
                    identity
                        .id()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                })
        })
}

fn resolve_run_workspace_id(rt: &Base, workspace_override: Option<&str>) -> Option<String> {
    workspace_override
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            rt.opened_registered_workspace()
                .flatten()
                .map(|(id, _)| id.trim())
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            rt.workspace_id()
                .ok()
                .map(|id| id.trim().to_owned())
                .filter(|id| !id.is_empty())
        })
}

/// Keep the environment `main` captured with [`Env::capture`] for
/// composition. The first snapshot is retained. A repeated call fails a
/// debug assertion in debug builds; in release builds, it returns without
/// replacing that snapshot.
pub fn install_captured_env(env: Env) {
    let installed = CAPTURED_ENV.set(env).is_ok();
    debug_assert!(
        installed,
        "the process environment is captured once, in main"
    );
}

/// The environment `main` captured, or `None` in a process that never ran
/// `main`, such as a test binary.
pub fn captured_env() -> Option<&'static Env> {
    CAPTURED_ENV.get()
}

/// The environment captured by Orbit's entry point, or the current process
/// environment for a process without an installed entry-point snapshot.
pub(crate) fn process_env() -> Env {
    captured_env().cloned().unwrap_or_else(Env::capture)
}

#[cfg(test)]
mod tests;
