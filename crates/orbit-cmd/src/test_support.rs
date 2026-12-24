//! Registered opens for downstream crates' tests, which seed and inspect a
//! workspace through what composition opened. A test turns the opening into
//! a run with `Opening::into_run`.

use orbit_common::OrbitError;
use orbit_core::app::workspace::Opening;
use orbit_runtime::OrbitRuntimeRoots;
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use std::path::Path;

use crate::registry_runtime::RegisteredRuntimeFactory;

/// Open resolved roots with the registry context a command open attaches.
pub fn open_resolved_roots(roots: OrbitRuntimeRoots) -> Result<Opening, OrbitError> {
    RegisteredRuntimeFactory::open_resolved_roots(&orbit_common::EnvSnapshot::capture(), roots)
}

/// Open a registered checkout for writing.
pub fn open_registered_checkout(
    global_root: &Path,
    workspace: &Workspace,
    checkout: &WorkspaceCheckout,
) -> Result<Opening, OrbitError> {
    RegisteredRuntimeFactory::open_registered_checkout(
        &orbit_common::EnvSnapshot::capture(),
        global_root,
        workspace,
        checkout,
    )
}

/// Open a registered checkout's existing state with no incidental writes.
pub fn open_registered_checkout_observational(
    global_root: &Path,
    workspace: &Workspace,
    checkout: &WorkspaceCheckout,
) -> Result<Opening, OrbitError> {
    RegisteredRuntimeFactory::open_registered_checkout_observational(
        &orbit_common::EnvSnapshot::capture(),
        global_root,
        workspace,
        checkout,
    )
}
