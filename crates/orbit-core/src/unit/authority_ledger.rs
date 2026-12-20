//! The read side of a workspace's generation-authority ledger: which
//! authorities have used the workspace, and which of them a layout migration
//! must hold quiescent.
//!
//! `bootstrap::workspace_authority` owns the decisions and the ledger writes;
//! `app::update` reads the same set to take the migration's fences itself. The
//! on-disk format and every refusal text live here, so both read one ledger.

use orbit_common::OrbitError;
use orbit_common::fs::generation::authority_root;
use orbit_store::migrate::layout::current_layout_version;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Every authority known to have opened the workspace, relative to its
/// `.orbit`.
pub(crate) const AUTHORITY_LEDGER: &str = "state/generation-authorities.json";

/// The lock every generation participant holds, relative to an authority
/// root. Its presence shows a root has served as an authority.
pub(crate) const GENERATION_LOCK: &str = ".generation.lock";

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct AuthorityLedger {
    pub(crate) authorities: BTreeSet<PathBuf>,
}

/// The authorities that have opened the workspace, and an error detail when
/// the ledger exists but cannot be used.
pub(crate) fn read_authority_ledger(shared_root: &Path) -> Result<AuthorityLedger, String> {
    let path = shared_root.join(AUTHORITY_LEDGER);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(AuthorityLedger::default());
        }
        Err(error) => {
            return Err(format!(
                "its generation authority ledger '{}' is unreadable: {error}",
                path.display()
            ));
        }
    };
    match serde_json::from_str::<AuthorityLedger>(raw.trim()) {
        Ok(ledger) if ledger.authorities.iter().all(|path| path.is_absolute()) => Ok(ledger),
        Ok(_) => Err(format!(
            "its generation authority ledger '{}' names a relative path",
            path.display()
        )),
        Err(error) => Err(format!(
            "its generation authority ledger '{}' is malformed: {error}",
            path.display()
        )),
    }
}

/// The authorities an open holds admission on while it migrates the layout,
/// canonical: every authority the ledger lists and the workspace data
/// directory that has served as an authority, and `process` too when
/// `including_process`. Only roots that have served as an authority are
/// listed: fencing creates the admission files, and nobody can be live under
/// a root that has none. `unfenced` builds the error naming an authority that
/// could not be resolved.
pub(crate) fn authorities_to_fence(
    shared_root: &Path,
    process: &Path,
    including_process: bool,
    unfenced: &impl Fn(&Path, OrbitError) -> OrbitError,
) -> Result<BTreeSet<PathBuf>, OrbitError> {
    let ledger = read_authority_ledger(shared_root).map_err(|detail| {
        unfenced(
            shared_root,
            OrbitError::Execution(format!(
                "{detail}, so it cannot show which authorities use the workspace"
            )),
        )
    })?;
    let mut candidates = ledger.authorities;
    candidates.insert(shared_root.to_path_buf());
    if including_process {
        candidates.insert(process.to_path_buf());
    }
    // One spelling per authority: flock refuses a second lock on the same
    // file, even from this process.
    let mut authorities = BTreeSet::new();
    for candidate in candidates {
        let served = candidate.join(GENERATION_LOCK).is_file();
        if !served && !(including_process && candidate == process) {
            continue;
        }
        let authority = authority_root(&candidate).map_err(|error| unfenced(&candidate, error))?;
        if including_process || authority != process {
            authorities.insert(authority);
        }
    }
    Ok(authorities)
}

/// The generation authorities, other than `global_root`'s own, that an open
/// under `global_root` holds admission on exclusively while it migrates the
/// layout of `shared_root` to `target_layout`: empty when the workspace is
/// already at or past it.
///
/// `orbit update` pins the candidate generation in every authority it
/// admitted against, and keeps those pins until convergence ends. Its
/// `migrate --confirm` child cannot fence an authority the updater still
/// pins, and an unregistered shared hold is indistinguishable from a foreign
/// client. The updater therefore takes exactly these fences itself, under
/// exclusive admission, and lends them to the child, which adopts each only
/// once the kernel proves it holds both locks (see
/// [`orbit_common::fs::generation::GenerationUpdate::acquire_fence`]); the
/// updater pins the candidate again before it releases them.
pub(crate) fn layout_migration_fenced_authorities(
    global_root: &Path,
    shared_root: &Path,
    target_layout: u32,
) -> Result<BTreeSet<PathBuf>, OrbitError> {
    if current_layout_version(shared_root)? >= target_layout {
        return Ok(BTreeSet::new());
    }
    let process = authority_root(global_root)?;
    authorities_to_fence(shared_root, &process, false, &|_, error| error)
}
