use orbit_engine::DispatchError;
use orbit_engine::LinuxRuntimeWriteAuthority;
use orbit_types::policy::ResolvedFsProfile;
use std::fs::File;
use std::path::Path;

use super::resolve::append_unique_modify_root;
use super::runtime_paths::{
    open_or_create_runtime_directory, validated_linux_runtime_descendant,
    validated_linux_runtime_root,
};
use crate::runtime::Base;

/// The one runtime root an agent sandbox may write on Linux: the host build
/// cache, for a profile that may modify its workspace.
///
/// No Orbit store is granted. A nested Orbit process reads the stores and
/// sends every change to the run's broker, where the host makes it under the
/// run's recorded identity, so a sandboxed process cannot write a task,
/// decision or audit record directly.
pub(super) fn append_linux_runtime_write_roots(
    runtime: &Base,
    grants_workspace_modify: bool,
    resolved: &mut ResolvedFsProfile,
    authority: &mut Vec<LinuxRuntimeWriteAuthority>,
) -> Result<(), DispatchError> {
    if !grants_workspace_modify {
        return Ok(());
    }
    let global = validated_linux_runtime_root(&runtime.paths().global_dir)?;
    // Language-neutral host cache for toolchain artifacts shared across
    // worktrees (compiler caches, etc.). Implementer-only so read-only
    // profiles stay non-writers. Not a workspace `.orbit` path and not a
    // shared Cargo target directory. [ORB-11259]
    append_runtime_directory_grant(&global, "cache", resolved, authority)
}

/// Grant one runtime store directory, creating it when it is missing.
///
/// A descendant that resolves outside its runtime root is skipped instead of
/// created: dropping the grant costs a convenience, while a hard failure
/// would break dispatch on every host that legitimately relocates a store
/// behind a symlink [ORB-11992].
fn append_runtime_directory_grant(
    root: &Path,
    relative: &str,
    resolved: &mut ResolvedFsProfile,
    authority: &mut Vec<LinuxRuntimeWriteAuthority>,
) -> Result<(), DispatchError> {
    let Some(directory) = validated_linux_runtime_descendant(root, relative)? else {
        tracing::warn!(
            runtime_root = %root.display(),
            store = relative,
            "skipping sandbox grant for a runtime store that resolves outside its runtime root"
        );
        return Ok(());
    };
    if authority.iter().any(|granted| granted.path == directory) {
        return Ok(());
    }

    let handle = open_or_create_runtime_directory(root, &directory)?;
    append_unique_modify_root(resolved, directory.display().to_string());
    authority.push(LinuxRuntimeWriteAuthority {
        path: directory,
        handle: std::sync::Arc::new(File::from(handle)),
    });
    Ok(())
}
