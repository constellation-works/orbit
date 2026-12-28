use orbit_engine::DispatchError;
use orbit_engine::LinuxRuntimeWriteAuthority;
use orbit_types::policy::ResolvedFsProfile;
use std::fs::File;
use std::path::PathBuf;

use super::host_cache::protected_program_folder;
use super::resolve::append_unique_modify_root;
use super::runtime_paths::{
    open_or_create_runtime_directory, validated_linux_runtime_descendant,
    validated_linux_runtime_root,
};
use crate::runtime::Base;

/// The one runtime root an agent sandbox may write on Linux: the host build
/// cache, for a profile that may modify its workspace. Returns the program
/// folder below it, which the caller denies after every grant.
///
/// No Orbit store is granted. A nested Orbit process reads the stores and
/// sends every change to the run's broker, where the host makes it under the
/// run's recorded identity, so a sandboxed process cannot write a task,
/// decision or audit record directly.
///
/// The cache is language-neutral: toolchain artifacts shared across worktrees
/// (compiler caches, etc.). Not a workspace `.orbit` path and not a shared
/// Cargo target directory. [ORB-11259]
///
/// A cache that resolves outside its runtime root is skipped instead of
/// created: dropping the grant costs a convenience, while a hard failure
/// would break dispatch on every host that legitimately relocates a store
/// behind a symlink [ORB-11992].
pub(super) fn append_linux_runtime_write_roots(
    runtime: &Base,
    grants_workspace_modify: bool,
    resolved: &mut ResolvedFsProfile,
    authority: &mut Vec<LinuxRuntimeWriteAuthority>,
) -> Result<Option<PathBuf>, DispatchError> {
    if !grants_workspace_modify {
        return Ok(None);
    }
    let global = validated_linux_runtime_root(&runtime.paths().global_dir)?;
    let Some(cache) = validated_linux_runtime_descendant(&global, "cache")? else {
        tracing::warn!(
            runtime_root = %global.display(),
            store = "cache",
            "skipping sandbox grant for a runtime store that resolves outside its runtime root"
        );
        return Ok(None);
    };
    let handle = open_or_create_runtime_directory(&global, &cache)?;
    let Some(programs) = protected_program_folder(&cache) else {
        return Ok(None);
    };
    append_unique_modify_root(resolved, cache.display().to_string());
    authority.push(LinuxRuntimeWriteAuthority {
        path: cache,
        handle: std::sync::Arc::new(File::from(handle)),
    });
    Ok(Some(programs))
}
