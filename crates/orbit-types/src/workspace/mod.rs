//! Workspace registry, checkout role, path layout, and task-publication binding contracts; imports `identity` and `plugin` within `orbit-types` only (I/O-free).

mod error;
mod publication;
mod registry;
mod worktree;

pub use error::WorkspaceError;
pub use publication::{
    DEFAULT_PUBLICATION_BRANCH, WorkspacePublicationBinding, canonicalize_publication_branch,
    git_remote_identity, git_remote_network_host, git_remotes_equivalent, redact_git_remote,
    validate_git_commit_id, validate_last_success, validate_publication_branch,
    validate_publication_id, validate_publication_remote, validate_source_remote_credentials,
    validate_source_repository_fingerprint,
};
pub use registry::{
    DEFAULT_BASE_BRANCH, WORKSPACE_REGISTRY_SCHEMA_VERSION, Workspace, WorkspaceCheckout,
    WorkspaceCheckoutRole, WorkspacePaths, WorkspaceRegistry, WorkspaceStatus,
};
pub use worktree::DEFAULT_WORKTREE_RECLAIM_PATTERNS;
