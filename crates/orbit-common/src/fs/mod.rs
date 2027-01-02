//! Shared filesystem, locking, path-safety, atomic I/O, Unix descriptor-relative
//! directory traversal, Git, glob, and selector primitives;
//! re-exports the lock-timeout evidence and access classifiers that `error` owns; imports `env`,
//! `env_vars`, `error`, `process`, and `orbit-types`.

pub mod archive;
pub mod cwd;
pub mod descriptor;
pub mod directory_lock;
pub mod file_lock;
pub mod generation;
/// Bounded Git invocation, branch and ref discovery, and locks shared across worktrees.
pub mod git;
pub mod io;
pub mod lock_wait;
pub mod overlap_index;
/// Paths rooted at the invoking user's home or at a selected workspace checkout.
pub mod path;
pub mod path_filter;
pub mod path_glob;
pub mod physical;
/// Link-safe, bounded files for recovery decisions.
pub mod recovery_slot;
pub mod reverse_lines;
pub mod selector;
pub mod unlocked_path;

pub use io::open_read_only_no_follow;
pub use path::{find_in_colon_path, is_executable_file};
