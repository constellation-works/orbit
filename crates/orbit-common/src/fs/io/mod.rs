//! Filesystem primitives shared across the workspace.
//!
//! Atomic writes, private directories, and locks live here. On Unix,
//! `dir_at` is the one descriptor-relative directory module: `openat`,
//! `fstatat` with `AT_SYMLINK_NOFOLLOW`, `fstat`, `unlinkat`, and directory
//! entry reads.
//!
//! Consolidates the variants that historically existed across the workspace:
//! - `orbit-core::fs_utils::atomic_write_text` (volatile)
//! - `orbit-store::file::fs_utils::write_atomic` (volatile, with separate flock helper)
//! - the former `orbit-knowledge` durable write (parent-dir fsync), since removed
//!
//! The durable variant is the canonical one: rename-into-place plus
//! parent-directory sync so the rename itself is flushed. Windows has no such
//! sync: [`SyncDir`] states what each platform guarantees. Volatile is offered
//! for hot paths where the caller accepts post-crash inconsistency.
//!
//! Writes return `io::Result`. The Unix directory-entry read that duplicates
//! a descriptor returns its own error so a failed duplicate stays distinct
//! from a failed read. Callers map either to their domain error type
//! (`OrbitError`, `KnowledgeError`, etc.) at the boundary. Keeping this
//! module domain-free preserves the `types::` / `utility::` split inside
//! `orbit-common`.

mod atomic;
mod beneath;
#[cfg(unix)]
pub mod dir_at;
mod dir_sync;
mod lock;
mod private;

pub use super::file_lock::{
    DEFAULT_FILE_LOCK_TIMEOUT, FileLockGuard, FileLockHolderInfo, FileLockOptions, FileLockProbe,
    FileLockTimeout, LeaseFile, ReportScopedFileLockGuard, acquire_exclusive_file_lock,
    acquire_exclusive_file_lock_with_report_scope, hold_step, probe_file_lock,
    read_file_lock_holder, try_acquire_exclusive_file_lock,
};
pub use crate::error::is_readonly_or_access_error;
pub(crate) use crate::error::write_access_error_message;
pub(crate) use atomic::DURABLE_SYNC_HOLDS;
pub use atomic::{
    RELAXED_DURABILITY_ENV, StagedTextFile, atomic_write_bytes, atomic_write_private_bytes,
    atomic_write_private_bytes_no_follow, atomic_write_private_text,
    atomic_write_private_text_no_follow, atomic_write_text, atomic_write_text_volatile,
    durability_syncs_relaxed, durability_syncs_requested, init_durability,
    relaxed_durability_requested, remove_path_if_exists, sqlite_synchronous, sync_file,
    sync_file_data, write_new_private_text, write_private_bytes_beneath,
    write_private_text_beneath, write_text_with_parent,
};
#[cfg(unix)]
pub use beneath::{open_read_only_beneath, open_read_only_beneath_handle};
#[cfg(unix)]
pub use dir_at::{
    DirEntryReadError, DirectoryStream, fstat_at_no_follow, fstat_fd, open_at, open_dir_no_follow,
    read_dir_entry_names, read_dir_entry_names_before, read_dir_names_at, unlink_at,
};
pub use dir_sync::{SyncDir, is_published_not_synced, open_dir_for_sync, sync_dir};
pub use lock::{
    HeldFileLock, hold_exclusive_file_lock_options, try_with_exclusive_file_lock,
    with_exclusive_file_lock, with_exclusive_file_lock_options, with_shared_file_lock,
    with_shared_file_lock_options,
};
pub(crate) use lock::{classify_lock_io, classify_or_wrap_lock_io};
#[cfg(any(unix, windows))]
pub use private::create_dir_symlink;
#[cfg(unix)]
pub use private::fail_next_private_dir_mode;
#[cfg(feature = "sqlite")]
pub(crate) use private::set_private_file_permissions;
pub use private::{
    PrivateDirError, PrivateFilePathRefusal, apply_no_follow_flags, create_private_dir,
    create_private_dir_all, create_private_dir_chain, open_read_only_no_follow,
    private_file_path_refusal,
};
pub(crate) use private::{
    append_private_file, create_new_private_file, open_private_file,
    open_read_only_no_follow_with_path, set_private_file_permissions_for_open_file,
};
#[cfg(all(unix, feature = "sqlite"))]
pub(crate) use private::{
    open_sqlite_permission_handle_no_follow, set_private_permissions_for_sqlite_handle,
    set_read_only_private_file_permissions,
};

#[cfg(feature = "test-support")]
pub use atomic::fail_next_staged_commit;

#[cfg(test)]
mod tests;
