use orbit_common::Env;
use orbit_common::fs::physical::{canonicalize_existing_prefix_checked, refuse_unnameable_root};
use orbit_engine::DispatchError;
use orbit_exec::{ProviderStateEnv, provider_state_roots};
use orbit_types::policy::ResolvedFsProfile;
use std::path::{Path, PathBuf};

use super::resolve::append_unique_modify_root;
use super::runtime_paths::linux_path_inspection_error;

/// Grant the provider state folders resolved by [`orbit_exec::provider_state_roots`].
/// The run is refused when rules cannot name a folder of the program it starts.
/// Another program's folder of that kind gets no rule instead, so its setting
/// never stops this run.
pub(super) fn append_linux_provider_state_roots(
    env: &Env,
    provider: &str,
    resolved: &mut ResolvedFsProfile,
) -> Result<(), DispatchError> {
    let home = env
        .home()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    for root in provider_state_roots(ProviderStateEnv::from_env(env), provider) {
        let what = format!("{provider} state folder (from `{}`)", root.setting);
        if let Err(error) = refuse_unnameable_root(&what, &root.path) {
            if root.owned_by_provider {
                return Err(DispatchError::CliInvocationPermanent(error.to_string()));
            }
            continue;
        }
        let canonical = ensure_linux_provider_directory(&root.path, home.as_deref())?;
        append_unique_modify_root(resolved, canonical.display().to_string());
    }
    Ok(())
}

/// Reject a provider state root that would grant more than a provider directory.
///
/// `candidate` is the path being judged; `configured` is what the operator
/// supplied. They differ once symlinks have been resolved, and naming both keeps
/// a rejection traceable back to the setting that caused it.
fn reject_overbroad_linux_provider_state_root(
    candidate: &Path,
    configured: &Path,
    home: Option<&Path>,
) -> Result<(), DispatchError> {
    let describe = || {
        if candidate == configured {
            format!("`{}`", configured.display())
        } else {
            format!(
                "`{}` (resolved to `{}`)",
                configured.display(),
                candidate.display()
            )
        }
    };

    if candidate.parent().is_none() {
        return Err(DispatchError::CliInvocationPermanent(format!(
            "Linux provider state root {} must not be the filesystem root",
            describe()
        )));
    }

    if let Some(home) = home {
        let canonical_home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
        if canonical_home.starts_with(candidate) {
            return Err(DispatchError::CliInvocationPermanent(format!(
                "Linux provider state root {} is broader than the user's home directory",
                describe()
            )));
        }
    }

    Ok(())
}

/// Resolve a provider state root before creating it on behalf of a child.
///
/// Provider-specific environment variables are operator-configurable, but
/// they must not turn sandbox preparation into an arbitrary path creator.
/// Reject relative paths, path traversal, and root/home-wide targets.
///
/// Symlinks are resolved rather than rejected. Hosts routinely reach `$HOME`
/// through a symlinked ancestor (OSTree systems ship `/home -> /var/home`), and
/// dotfile managers routinely make a provider directory itself a symlink; both
/// are ordinary configurations, not attacks. [ORB-11984]
///
/// Following symlinks means the configured path no longer bounds the grant, so
/// containment is enforced twice: once on what the operator supplied, and again
/// on the resolved destination. The returned path has an existing canonical
/// ancestor and only the validated missing suffix, so the caller can safely
/// materialize it.
pub(super) fn validated_linux_provider_state_root(
    path: &Path,
    home: Option<&Path>,
) -> Result<PathBuf, DispatchError> {
    if !path.is_absolute() {
        return Err(DispatchError::CliInvocationPermanent(format!(
            "Linux provider state root `{}` must be absolute",
            path.display()
        )));
    }

    for component in path.components() {
        if !matches!(
            component,
            std::path::Component::RootDir | std::path::Component::Normal(_)
        ) {
            return Err(DispatchError::CliInvocationPermanent(format!(
                "Linux provider state root `{}` must not contain traversal components",
                path.display()
            )));
        }
    }
    reject_overbroad_linux_provider_state_root(path, path, home)?;

    // Resolve the deepest part of the path that already exists, so a provider
    // directory that is itself a symlink to an existing directory validates
    // against its real destination.
    let Some(validated) = canonicalize_existing_prefix_checked(path)
        .map_err(|error| linux_path_inspection_error(path, error))?
    else {
        return Err(DispatchError::CliInvocationPermanent(format!(
            "Linux provider state root `{}` has no existing ancestor",
            path.display()
        )));
    };

    reject_overbroad_linux_provider_state_root(&validated, path, home)?;

    Ok(validated)
}

fn ensure_linux_provider_directory(
    path: &Path,
    home: Option<&Path>,
) -> Result<PathBuf, DispatchError> {
    let validated = validated_linux_provider_state_root(path, home)?;
    orbit_common::fs::io::create_private_dir_all(&validated).map_err(|error| {
        DispatchError::CliInvocationPermanent(format!(
            "create Linux provider state root `{}`: {error}",
            validated.display()
        ))
    })?;
    validated.canonicalize().map_err(|error| {
        DispatchError::CliInvocationPermanent(format!(
            "canonicalize Linux provider state root `{}`: {error}",
            validated.display()
        ))
    })
}
