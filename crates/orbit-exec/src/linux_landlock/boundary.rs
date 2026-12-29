//! Compiling the explicit plugin boundary's grants and requested rights.

use cw_sandbox::landlock::{Boundary, Extra, Notice};
use orbit_common::OrbitError;
use orbit_common::security::child_env::env_pair;
use orbit_common::tracing;
use std::path::{Path, PathBuf};

use super::spawn::child_environment;
use super::{LandlockPathGrant, host};
use crate::runner::ExecRequest;
use crate::sandbox_error::sandbox_error;

/// Device nodes a confined writer opens for output. `/dev/null` is what a
/// shell's `>/dev/null` needs; `/dev/tty` is what an interactive program
/// probes. Neither reaches the filesystem the boundary protects.
const WRITABLE_DEVICES: &[&str] = &["/dev/null", "/dev/tty", "/dev/zero", "/dev/full"];

/// An explicit confinement: the roots a child may read, the roots it may
/// also modify, and whether it may reach TCP.
///
/// This is the plugin backend's boundary. Unlike the activity path there is
/// no policy profile to compile: the operator granted concrete paths at
/// `orbit plugin enable`, and those are what the ruleset carries beside the
/// host runtime grants every confined child needs. The read restrictions bind
/// both: a host grant never reopens a denied or excluded path.
///
/// Every path is absolute. A relative one refuses the spawn, also when it comes
/// from `HOME`, `TMPDIR` or another single-path tool state variable in the
/// child's environment. A relative entry of `PATH` or of another directory list
/// is skipped instead.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LandlockBoundary {
    /// Directories (read as trees) or files the child may read and execute.
    pub read: Vec<PathBuf>,
    /// Directories beneath [`Self::read`] or a host runtime grant (a tool
    /// state directory such as `$GH_CONFIG_DIR`) the child must *not* reach:
    /// the grant is compiled so each of them keeps no granted ancestor, which
    /// refuses listing them as well as reading what is inside. An absent
    /// entry is carved out the same way, so it stays unreachable when it is
    /// created after spawn. A rule binds an
    /// inode and Landlock has no deny, so the ancestors are not granted and
    /// each of their allowed children is granted in its own right — the
    /// ancestors themselves therefore stop being listable. Naming a file in
    /// [`Self::read`] that sits inside a denied directory grants that one
    /// file and nothing else beside it; naming a directory there re-allows
    /// that tree, and a [`Self::write`] root beneath it is read-write.
    pub read_denies: Vec<PathBuf>,
    /// Absolute glob rules, in the profile grammar, naming paths beneath
    /// [`Self::read`], [`Self::write`], [`Self::write_files`] or a host
    /// runtime grant the child must not read: the read exclusions of the
    /// agent run a brokered backend serves (design
    /// `docs/design/plugins/specs/agent-call-broker.md` §5). Carved out the way
    /// the activity ruleset carves an agent's own exclusions: the directory
    /// holding an excluded path stays listable, the path itself keeps no
    /// readable ancestor, and a read root at or beneath one is not granted.
    ///
    /// An exact or `<path>/**` rule is carved whether or not its path exists,
    /// so it holds for a name created after spawn. A rule with a wildcard is
    /// carved at the paths it matches when the ruleset is compiled; a name it
    /// matches afterwards is not held, and the spawn reports that rule.
    pub read_exclusions: Vec<String>,
    /// Directories or files the child may also modify. A directory that does
    /// not exist yet is created before spawn: the grant names it, and a rule
    /// cannot bind to an inode that is not there.
    ///
    /// The grant includes read rights, so the child can read what it writes.
    /// Where the root is at or above a [`Self::read_denies`] entry or a
    /// [`Self::read_exclusions`] path, that subtree is carved out of the read
    /// rights: it stays writable, and neither it nor a name created inside it
    /// afterwards is readable. A root inside one of them is granted write
    /// rights only, so the write never reopens what the read restriction
    /// withholds. The one exception is a root at or beneath a [`Self::read`]
    /// entry that itself sits strictly inside a read deny (a plugin's own
    /// state directory): the boundary already re-allowed reading that tree,
    /// so the root is read-write. It stays write-only when another deny stands
    /// between that entry and the root, or when an exclusion covers the root.
    /// A root with no overlap is granted whole.
    ///
    /// Each is given by its resolved path; one that leads elsewhere is refused.
    pub write: Vec<PathBuf>,
    /// Single files the child may modify, named one by one so the grant never
    /// reaches their parent directory. Unlike [`Self::write`], an entry that
    /// is absent — or that is anything other than a regular file — yields no
    /// grant instead of being created: these name files another owner
    /// maintains (a SQLite WAL file set, a lock file), and a symlink standing
    /// where one is expected would otherwise hand the child a writable bind
    /// on whatever it points at.
    ///
    /// A file at or inside a read deny or caller read exclusion is still
    /// writable and is not readable, unless a [`Self::read`] entry re-allows
    /// it as described under [`Self::write`].
    pub write_files: Vec<PathBuf>,
    /// Refuse TCP bind and connect. Requires Landlock ABI 4; an older kernel
    /// fails closed rather than spawning a child with network access.
    pub deny_tcp: bool,
}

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
