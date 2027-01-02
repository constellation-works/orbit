//! The agent sandbox's mask over plugin state, the plugin secret store, the
//! decision-channel store (channel keys and the operator's standing acts), the broker's GitHub
//! run-log cache and protected host state (design
//! `docs/design/plugins/specs/agent-call-broker.md` §6).
//!
//! A host that sandboxes an agent hides `<global_root>/state/plugins/`,
//! `<global_root>/state/plugin-secrets/`,
//! `<global_root>/state/decision-channels/`, `<global_root>/state/github-run-logs/`
//! and `<global_root>/protected/` from it, for reads and writes. On
//! Linux Bubblewrap binds a read-only sentinel directory over each tree; on
//! macOS the agent profile denies every tree. Agent plugin calls reach the
//! backend through the run's broker instead, which runs on the host. Sandboxed
//! agent launches also mask SSH control sockets resolved from the caller's
//! home, independently of the configured plugin root.
//!
//! A nested `orbit` recognizes the mask before it reads or spawns anything:
//! the sentinel file on Linux, a permission error on the tree on macOS. It
//! then never runs a plugin call in-process, and neither the secret store nor
//! the decision-channel store reads a masked tree as "nothing set".

use orbit_common::OrbitError;
use std::io;
use std::path::{Path, PathBuf};

use super::paths::{decision_channel_store_dir, plugin_secret_store_dir, plugin_state_root};

/// The directory Bubblewrap binds over each masked tree, relative to the
/// global root. It sits in the broker's host-owned root, which no agent
/// profile grants writes to.
pub const PLUGIN_MASK_SENTINEL_DIR: &str = "state/plugin-broker/masked";

/// The one file the sentinel directory holds. Its presence at the top of a
/// plugin tree means the tree is the sentinel, not the host's directory.
pub const PLUGIN_MASK_SENTINEL_FILE: &str = ".orbit-brokered";

const SENTINEL_TEXT: &str = "Plugin state, plugin secrets, decision-channel keys and cached \
                             GitHub run logs are not visible from an Orbit agent sandbox; plugin \
                             and GitHub calls from the agent run on the host.\n";

/// The paths a host masks for one sandboxed agent, created and resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPluginMask {
    /// The read-only stand-in directory, holding [`PLUGIN_MASK_SENTINEL_FILE`].
    pub sentinel: PathBuf,
    /// The trees the agent must not reach, as physical paths.
    pub trees: Vec<PathBuf>,
}

/// The trees an agent sandbox masks: plugin state, the plugin secret store
/// and the decision-channel store, whose registrations carry each channel's
/// token key, and the broker-only GitHub run-log cache, which an agent reads
/// only through the bounded, redacted `github.run.logs` response, and the
/// protected host state tree.
pub fn plugin_masked_trees(global_root: &Path) -> [PathBuf; 5] {
    [
        plugin_state_root(global_root),
        plugin_secret_store_dir(global_root),
        decision_channel_store_dir(global_root),
        global_root.join(orbit_tools::GITHUB_RUN_LOG_CACHE_DIR),
        global_root.join("protected"),
    ]
}

/// Whether this process runs inside an agent sandbox that masks plugin state
/// and secrets under `global_root`.
///
/// Only the two plugin trees answer this: it is what sends plugin calls to
/// the broker, and a hidden decision-channel store says nothing about that.
pub fn plugin_trees_masked(global_root: &Path) -> bool {
    [
        plugin_state_root(global_root),
        plugin_secret_store_dir(global_root),
    ]
    .iter()
    .any(|tree| tree_masked(tree))
}

/// Whether the decision-channel store under `global_root` is hidden from this
/// process, so a read must refuse rather than see no registered channel.
pub fn decision_channel_store_masked(global_root: &Path) -> bool {
    tree_masked(&decision_channel_store_dir(global_root))
}

/// Whether `tree` is hidden from this process: the Linux sentinel stands in
/// for it, or the sandbox refuses to let this process look at it.
pub(crate) fn tree_masked(tree: &Path) -> bool {
    match std::fs::symlink_metadata(tree.join(PLUGIN_MASK_SENTINEL_FILE)) {
        Ok(_) => return true,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return true,
        Err(_) => {}
    }
    matches!(
        std::fs::symlink_metadata(tree),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied
    )
}

/// The refusal for anything that would read or change `what` from inside a
/// masked sandbox.
pub fn not_visible(what: &str) -> OrbitError {
    OrbitError::PolicyDenied(format!(
        "{what} is not visible from an agent sandbox; run this on the host, outside the agent's \
         sandbox"
    ))
}

/// On Unix, create every masked tree with mode `0700` and the sentinel
/// directory with its file, then return their physical paths.
///
/// Bubblewrap can only mount over a path that already exists, so the host
/// creates what is missing before the agent starts. Every directory on the way
/// is created without following links and re-inspected: a symlink, a
/// non-directory or a directory another user owns is refused, because a mask
/// laid over a link would hide the link and leave its target readable.
#[cfg(unix)]
pub fn prepare_plugin_mask(global_root: &Path) -> Result<PreparedPluginMask, OrbitError> {
    let root = global_root.canonicalize().map_err(|error| {
        OrbitError::Execution(format!(
            "resolve the global root `{}` for the agent sandbox mask: {error}",
            global_root.display()
        ))
    })?;
    let mut trees = Vec::new();
    for tree in plugin_masked_trees(&root) {
        let relative = tree.strip_prefix(&root).map_err(|_| {
            OrbitError::Execution(format!(
                "masked tree `{}` is not beneath `{}`",
                tree.display(),
                root.display()
            ))
        })?;
        trees.push(
            orbit_common::fs::io::create_private_dir_chain(&root, relative)
                .map_err(mask_private_dir_error)?,
        );
    }
    let sentinel =
        orbit_common::fs::io::create_private_dir_chain(&root, Path::new(PLUGIN_MASK_SENTINEL_DIR))
            .map_err(mask_private_dir_error)?;
    write_sentinel_file(&sentinel.join(PLUGIN_MASK_SENTINEL_FILE))?;
    Ok(PreparedPluginMask { sentinel, trees })
}

/// Prepare the shared hidden trees for an agent launch.
///
/// Also hide SSH control sockets: read-only mounts do not prevent
/// connections to a same-user master. Keep this separate from plugin mask
/// detection so an SSH-only mask cannot imply brokered plugin access.
///
/// Also removes the unredacted GitHub run-log cache an earlier release kept
/// outside the masked trees, so no agent starts with it readable.
#[cfg(unix)]
pub fn prepare_agent_mask(
    _env: &orbit_common::Env,
    global_root: &Path,
) -> Result<PreparedPluginMask, OrbitError> {
    orbit_tools::remove_legacy_github_run_log_cache(global_root);
    let prepared = prepare_plugin_mask(global_root)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut prepared = prepared;
        let sockets = orbit_common::fs::path::ssh_socket_dir(_env)?;
        let root = sockets.parent().ok_or_else(|| {
            OrbitError::Execution("SSH socket directory has no parent".to_string())
        })?;
        orbit_common::fs::io::create_private_dir_all(root)
            .map_err(|error| mask_io_error("create", root, error))?;
        let relative = sockets.strip_prefix(root).map_err(|error| {
            OrbitError::Execution(format!("resolve SSH socket directory: {error}"))
        })?;
        let root = root
            .canonicalize()
            .map_err(|error| mask_io_error("resolve", root, error))?;
        prepared.trees.push(
            orbit_common::fs::io::create_private_dir_chain(&root, relative)
                .map_err(mask_private_dir_error)?,
        );
        Ok(prepared)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Ok(prepared)
}

#[cfg(unix)]
fn mask_private_dir_error(error: orbit_common::fs::io::PrivateDirError) -> OrbitError {
    use orbit_common::fs::io::PrivateDirError;

    match error {
        PrivateDirError::Symlink { path } | PrivateDirError::NotDirectory { path } => {
            OrbitError::PolicyDenied(format!(
                "the agent sandbox mask refuses `{}`: it is not a plain directory",
                path.display()
            ))
        }
        PrivateDirError::ForeignOwner { path, uid } => {
            // SAFETY: `geteuid` only reads the calling process's credentials.
            let euid = unsafe { libc::geteuid() };
            OrbitError::PolicyDenied(format!(
                "the agent sandbox mask refuses `{}`: it is owned by uid {uid}, not this host \
                 (uid {euid})",
                path.display()
            ))
        }
        PrivateDirError::Io { path, source } => mask_io_error("create", &path, source),
    }
}

/// Create the sentinel file once, never through a link; an existing regular
/// file is kept.
#[cfg(unix)]
fn write_sentinel_file(path: &Path) -> Result<(), OrbitError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(mut file) => file
            .write_all(SENTINEL_TEXT.as_bytes())
            .map_err(|error| mask_io_error("write", path, error)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(path)
                .map_err(|error| mask_io_error("inspect", path, error))?;
            if metadata.is_file() {
                Ok(())
            } else {
                Err(OrbitError::PolicyDenied(format!(
                    "the agent sandbox mask refuses `{}`: it is not a regular file",
                    path.display()
                )))
            }
        }
        Err(error) => Err(mask_io_error("create", path, error)),
    }
}

#[cfg(unix)]
fn mask_io_error(action: &str, path: &Path, error: io::Error) -> OrbitError {
    OrbitError::Execution(format!(
        "{action} `{}` for the agent sandbox mask: {error}",
        path.display()
    ))
}
