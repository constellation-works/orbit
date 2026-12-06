//! File-based store implementations for human-readable persistence.
//!
//! Most artifact stores use YAML under predictable directories. The session
//! log uses JSON Lines and a stable advisory-lock sidecar because appends and
//! resolutions must remain ordered across processes.

pub(crate) mod executor_def_store;
pub(crate) mod friction_store;
pub(crate) mod policy_def_store;
pub(crate) mod session_log_store;
pub(crate) mod skill_store;
pub(crate) mod task_bundle;
pub(crate) mod workspace_binding;
pub(crate) mod yaml;

pub(crate) mod auto_task;

use std::fs::OpenOptions;

/// Configure `options` so opening a path does not follow a final-component
/// symlink (and on Unix sets `O_CLOEXEC | O_NONBLOCK`).
pub(crate) fn apply_no_follow_flags(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = options;
    }
}
