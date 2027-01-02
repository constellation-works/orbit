//! Compiling the explicit plugin boundary's grants and requested rights.

use cw_sandbox::landlock::{Boundary, Extra, Notice};
use orbit_common::OrbitError;
use orbit_common::security::child_env::env_pair;
use orbit_common::tracing;
use std::path::{Path, PathBuf};

use super::spawn::child_environment;
use super::{LandlockBoundary, LandlockPathGrant, host};
use crate::runner::ExecRequest;
use crate::sandbox_error::sandbox_error;

/// Device nodes a confined writer opens for output. `/dev/null` is what a
/// shell's `>/dev/null` needs; `/dev/tty` is what an interactive program
/// probes. Neither reaches the filesystem the boundary protects.
const WRITABLE_DEVICES: &[&str] = &["/dev/null", "/dev/tty", "/dev/zero", "/dev/full"];

/// Compile the grant list for
/// [`spawn_under_linux_landlock_boundary`](super::spawn_under_linux_landlock_boundary): the
/// host runtime grants for the child's own environment, the program itself,
/// then the boundary's roots. The read denies and read exclusions are carved
/// out of the host grants as well as the roots.
pub fn linux_landlock_boundary_grants(
    env: &orbit_common::Env,
    req: &ExecRequest,
    boundary: &LandlockBoundary,
) -> Result<Vec<LandlockPathGrant>, OrbitError> {
    let environment = child_environment(env, req);
    refuse_relative_state_roots(&environment)?;
    // The host grants follow the child's environment, which can name a
    // denied tree or one above it (`$GH_CONFIG_DIR`, `$ORBIT_ROOT`). Grants
    // are a union, so they are carved too or they would reopen it.
    let host_grants = host::host_read_grants(&environment);
    let program = host::locate_program(&req.program, &environment)?;
    let mut uncarved = host::program_grants(program.as_deref());
    uncarved.extend(
        WRITABLE_DEVICES
            .iter()
            .map(Path::new)
            .filter(|path| path.exists())
            .map(|path| LandlockPathGrant::write_file(path.to_path_buf())),
    );
    let compiled = Boundary {
        read: boundary.read.clone(),
        read_denies: boundary.read_denies.clone(),
        read_exclusions: boundary.read_exclusions.clone(),
        write: boundary.write.clone(),
        write_files: boundary.write_files.clone(),
    }
    .grants(Extra {
        carved: &host_grants,
        uncarved: &uncarved,
    })
    .map_err(sandbox_error)?;
    refuse_moved_write_roots(&boundary.write, &compiled.grants)?;
    for notice in &compiled.notices {
        warn_of(notice);
    }
    Ok(compiled.grants)
}

/// Refuse a relative `HOME` or tool state variable in the child's environment
/// before any host grant is compiled from it. A relative value would resolve
/// against this process's working directory. An empty value is unset, as the
/// host grants treat it.
fn refuse_relative_state_roots(environment: &[(String, String)]) -> Result<(), OrbitError> {
    for variable in host::state_root_variables() {
        if let Some(value) = env_pair(environment, variable).filter(|value| !value.is_empty())
            && !Path::new(value).is_absolute()
            && !host::is_bare_program_name(variable, value)
        {
            return Err(OrbitError::InvalidInput(format!(
                "{variable} `{value}` is not an absolute path"
            )));
        }
    }
    Ok(())
}

/// Refuse a write root that the compile did not grant under its own name. The
/// compile resolves each root and grants the directory a link there leads to,
/// not the one the caller checked. This reads the compiled grants and resolves
/// nothing again, so a link that stood there only for a moment is refused too.
fn refuse_moved_write_roots(
    roots: &[PathBuf],
    grants: &[LandlockPathGrant],
) -> Result<(), OrbitError> {
    for root in roots {
        let granted = grants
            .iter()
            .any(|grant| grant.path == *root && grant.writes(root));
        if !granted {
            return Err(OrbitError::PolicyDenied(format!(
                "granted write directory `{}` now resolves to another place; it must be given by \
                 its resolved path",
                root.display()
            )));
        }
    }
    Ok(())
}

/// Log what the compiled boundary holds less tightly than it reads.
fn warn_of(notice: &Notice) {
    match notice {
        Notice::ExclusionsHeldAtCompile { rules } => tracing::warn!(
            target: "orbit.sandbox.landlock",
            exclusions = rules.join(" ").as_str(),
            "landlock holds these read exclusions for the paths they match at spawn; a name they \
             match that is created afterwards is not carved out",
        ),
        Notice::WriteReadCarved { path } => tracing::warn!(
            target: "orbit.sandbox.landlock",
            root = %path.display(),
            "landlock write path overlaps a read deny or caller read exclusion; that subtree \
             stays writable but is not granted read",
        ),
    }
}
