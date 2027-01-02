use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Most shared holders one diagnostic line names before summarizing the rest.
const MAX_NAMED_SHARED_HOLDERS: usize = 8;

/// Identifies how the artifact owner was resolved for an artifact-access diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactOriginMode {
    /// The operation used a checkout on this host.
    Local,
    /// The operation addressed an owner through a federated route.
    Federated,
}

/// Checkout identity carried with artifact-access errors so clients can direct the reader to its
/// owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactOrigin {
    /// Whether the owner was reached locally or through federation.
    pub mode: ArtifactOriginMode,
    /// Root of the worktree on the owning host.
    pub worktree_root: String,
    /// Checked-out branch when known. Detached or unresolved branches can be absent.
    pub branch: Option<String>,
}

/// Why a task artifact's stored payload does not match its manifest entry.
///
/// [`crate::OrbitError::TaskBundleCorrupt`] carries it so a reader can tell a
/// damaged payload from other bundle damage without parsing the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactPayloadFault {
    /// The manifest names a payload that is not stored.
    Missing,
    /// The stored payload's length differs from the manifest's.
    SizeMismatch,
    /// The stored payload's sha256 differs from the manifest's.
    DigestMismatch,
}

/// Evidence behind [`crate::OrbitError::PreAdmissionSetupFailed`]: the failure
/// that `worktree_setup` met and, when a task record could not be read, the
/// task whose record it was.
///
/// Boxed into the error enum, which the wrapped error requires and the enum's
/// size budget expects.
#[derive(Debug, Serialize)]
pub struct PreAdmissionSetupFailure {
    /// The failure as it was raised. Display, wire code and details are its own.
    pub error: crate::OrbitError,
    /// The task, usually a dependency, whose record could not be read.
    pub unreadable_task_id: Option<String>,
}

/// Stable resource class for missing-resource diagnostics and their structured projections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotFoundKind {
    /// A registered callable tool.
    Tool,
    /// A task record in the selected workspace.
    Task,
    /// A recorded friction in the selected scope.
    Friction,
    /// One file stored under a task's artifacts directory.
    Artifact,
    /// A skill resolved by the skill registry.
    Skill,
    /// A job definition available to dispatch.
    Job,
    /// A recorded execution of a job.
    JobRun,
    /// A registered workspace or its selected checkout.
    Workspace,
}

impl std::fmt::Display for NotFoundKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self {
            Self::Tool => "tool",
            Self::Task => "task",
            Self::Friction => "friction record",
            Self::Artifact => "task artifact",
            Self::Skill => "skill",
            Self::Job => "job",
            Self::JobRun => "job run",
            Self::Workspace => "workspace",
        };
        f.write_str(kind)
    }
}

/// Evidence behind [`crate::OrbitError::DependencyNotDelivered`]: which task was
/// refused, which of its done dependencies is missing from the base, the base
/// itself, and `detail` — the delivery commits found elsewhere in the
/// repository plus the remedy.
///
/// Boxed into the error enum: five inline strings would widen every
/// `Result<_, OrbitError>` in the workspace past the large-error threshold for
/// one rare refusal.
#[derive(Debug, Serialize)]
pub struct DependencyNotDelivered {
    /// Task whose dispatch was refused.
    pub task_id: String,
    /// Dependency recorded as done without delivery to the selected base.
    pub dependency_id: String,
    /// Ref from which the requested run would be cut.
    pub base_ref: String,
    /// Commit the dependency-delivery check used for that ref.
    pub base_sha: String,
    /// Diagnostic with any known delivery commits and the recovery step.
    pub detail: String,
}

/// One unmerged index path and the conservative trivial-resolution classification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConflictedFile {
    /// Repository-relative path of the unmerged index entry.
    pub path: String,
    /// True only if index modes and object IDs prove identical sides or an unchanged side.
    pub deterministically_resolvable: bool,
}

/// Structured evidence for a merge or rebase conflict that an explicitly
/// configured recovery activity may repair. Keeping the classification typed
/// prevents unrelated VCS diagnostics from launching a recovery agent based
/// on message matching.
#[derive(Debug, Clone, Serialize)]
pub struct RecoverableVcsConflict {
    /// VCS operation that left paths unmerged, such as merge or rebase.
    pub operation: String,
    /// Commit the candidate was based on before the attempted operation.
    pub original_base_sha: String,
    /// Commit the recovery operation tried to move the candidate onto.
    pub target_base_sha: String,
    /// Repository-relative paths still unmerged after the operation.
    pub conflicting_paths: Vec<String>,
    /// Per-path evidence distinguishing trivial index resolutions from paths requiring review.
    pub conflicting_files: Vec<ConflictedFile>,
    /// Diagnostic from the operation for the recovery activity to inspect.
    pub diagnostic: String,
}

/// Evidence behind [`crate::OrbitError::FrictionNotLocal`]: an unqualified
/// `resolves` target is missing from this workspace but present in others
/// on the same host [ORB-11078].
///
/// Boxed into the error enum so the multi-field payload does not widen
/// every `Result<_, OrbitError>`.
#[derive(Debug, Serialize)]
pub struct FrictionNotLocal {
    /// Unqualified friction ID the caller asked to resolve.
    pub friction_id: String,
    /// Task carrying the resolves reference.
    pub task_id: String,
    /// Workspace containing that task and in which the reference was sought.
    pub workspace_id: String,
    /// Other workspace names where the friction exists on this host.
    pub found_in: Vec<String>,
}

/// Evidence returned when another actor holds the workspace claim required by an operation.
///
/// The holder's token is deliberately absent because the refusal travels to
/// a contender. The evidence is boxed to preserve the size of
/// [`crate::OrbitError`].
#[derive(Debug, Serialize)]
pub struct WorkspaceClaimHeld {
    /// The governed operation that was refused, e.g. `orbit.workflow.ship`.
    pub operation: String,
    /// The incumbent's actor label.
    pub holder: String,
    /// Public claim identifier, distinct from the authority-bearing token.
    pub claim_id: String,
    /// RFC 3339 instant at which the claim stops blocking on its own.
    pub expires_at: String,
}

/// A SQLite bootstrap operation exhausted the connection's busy timeout.
///
/// The native SQLite code is classified before crossing the storage boundary,
/// so detached-worker recovery never depends on matching an error string.
#[derive(Debug, Serialize)]
pub struct SqliteContention {
    /// Database path that failed to open or initialize.
    pub path: String,
    /// Bootstrap operation that exhausted its lock wait.
    pub phase: String,
    /// SQLite diagnostic captured at the failed operation.
    pub detail: String,
}

/// The error family an [`crate::OrbitError::StorageAccessDenied`] or
/// [`crate::OrbitError::StorageLockBusy`] reports as.
///
/// A classified storage failure keeps the message prefix of its original
/// layer. Access denials use `storage_access_denied` on CLI and MCP; lock-busy
/// failures use `lock_busy` on CLI and MCP while keeping this layer's display
/// and serde representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageLayer {
    /// Reported as [`crate::OrbitError::Io`].
    Io,
    /// Reported as [`crate::OrbitError::Store`].
    Store,
    /// Reported as [`crate::OrbitError::Migration`].
    Migration,
}

impl std::fmt::Display for StorageLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Io => "io error",
            Self::Store => "store error",
            Self::Migration => "schema migration failed",
        })
    }
}

/// Evidence behind [`crate::OrbitError::UnknownWorkspaceSelector`]: the
/// selector that matched neither a registered logical workspace nor a local
/// checkout, and — when a bound MCP session refused an explicit override — the
/// bound workspace and the remedy that keeps its filter.
///
/// Boxed into the error enum so adding it stays well within
/// [`crate::OrbitError`]'s 128-byte size budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnknownWorkspaceSelector {
    /// The supplied selector that failed workspace and checkout resolution.
    pub selector: String,
    /// Current session binding and recovery guidance, when the session has a binding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound: Option<BoundWorkspace>,
}

impl UnknownWorkspaceSelector {
    /// The human-readable diagnostic without the `invalid input: ` enum prefix.
    pub fn message(&self) -> String {
        self.message_with_list_guidance("run `orbit workspace list`")
    }

    /// Render the diagnostic with a caller-chosen workspace-listing remedy so
    /// caller-supplied text inside `selector` is never rewritten.
    pub(crate) fn message_with_list_guidance(&self, list_guidance: &str) -> String {
        let base = format!(
            "unknown workspace selector '{}'; {list_guidance} to see registered workspaces, then pass a registered workspace name, a logical workspace ID, or an absolute local checkout path",
            self.selector
        );
        match &self.bound {
            None => base,
            Some(BoundWorkspace {
                name,
                remedy: BoundWorkspaceRemedy::OmitSelector,
            }) => format!("{base}; this session is bound to workspace '{name}'; omit `workspace`"),
            Some(BoundWorkspace {
                name,
                remedy: BoundWorkspaceRemedy::PassBoundSelector,
            }) => format!(
                "{base}; this session is bound to workspace '{name}'; pass `workspace` as '{name}' to keep that filter, since omitting `workspace` looks the task up by its ID in whichever workspace owns it"
            ),
        }
    }
}

/// The session's bound workspace, as an unknown explicit selector's refusal
/// names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BoundWorkspace {
    /// Name of the workspace already bound to this session.
    pub name: String,
    /// How to retry while preserving that workspace as the query filter.
    pub remedy: BoundWorkspaceRemedy,
}

/// How a retry keeps the bound workspace as its filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum BoundWorkspaceRemedy {
    /// Omitting `workspace` resolves through the session binding, so omitting
    /// it keeps the bound filter.
    OmitSelector,
    /// Omitting `workspace` on an ID-resolved tool looks the task up in
    /// whichever workspace owns it, which drops the binding. The bound filter
    /// survives only when the bound workspace is passed explicitly.
    PassBoundSelector,
}

/// Structured details behind [`crate::OrbitError::ResidentCheckpointRefused`]:
/// the typed refusal code, the optional offending field name, and the
/// reader-facing diagnostic message without the `invalid input: ` enum prefix.
///
/// Boxed into the error enum so adding it stays well within
/// [`crate::OrbitError`]'s 128-byte size budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResidentCheckpointRefused {
    /// Machine-readable classification of why the resident checkpoint or record was refused.
    pub code: orbit_types::workflow::ResidentCheckpointRefusalCode,
    /// Offending field name when validation identified a specific field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Reader-facing diagnostic text, matching the [`crate::OrbitError::InvalidInput`]
    /// payload it replaces.
    pub message: String,
}

/// Advisory metadata recorded by a lock holder: in the lock file by an
/// exclusive holder, beside it by a shared one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileLockHolderInfo {
    /// Process ID of the holder that wrote this metadata.
    pub pid: u32,
    /// RFC 3339 acquisition timestamp.
    pub acquired_at: String,
    /// Human-readable operation label.
    pub label: String,
}

/// Structured details for an advisory lock acquisition that exceeded its deadline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileLockTimeout {
    /// Exact, stable lock file that could not be acquired.
    pub lock_path: PathBuf,
    /// Human-readable label of the waiting operation.
    pub label: String,
    /// Injected acquisition deadline in milliseconds.
    pub timeout_ms: u64,
    /// Advisory exclusive-holder metadata, when a complete record was readable.
    pub holder: Option<FileLockHolderInfo>,
    /// Live shared holders, for a lock whose readers record themselves
    /// (`FileLockOptions::record_shared_holders`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_holders: Vec<FileLockHolderInfo>,
}

impl std::fmt::Display for FileLockTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "timed out after {}ms acquiring {} lock '{}'",
            self.timeout_ms,
            self.label,
            self.lock_path.display()
        )?;
        if let Some(holder) = &self.holder {
            write!(
                formatter,
                " (held by pid {} since {}, op: {})",
                holder.pid, holder.acquired_at, holder.label
            )?;
        } else if !self.shared_holders.is_empty() {
            write!(
                formatter,
                " (held shared by {})",
                describe_shared_holders(&self.shared_holders)
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for FileLockTimeout {}

/// Name shared holders for one diagnostic line, summarizing any past the limit.
pub(crate) fn describe_shared_holders(holders: &[FileLockHolderInfo]) -> String {
    let mut described = holders
        .iter()
        .take(MAX_NAMED_SHARED_HOLDERS)
        .map(|holder| {
            format!(
                "pid {} since {} ({})",
                holder.pid, holder.acquired_at, holder.label
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    if holders.len() > MAX_NAMED_SHARED_HOLDERS {
        described.push_str(&format!(
            "; {} more",
            holders.len() - MAX_NAMED_SHARED_HOLDERS
        ));
    }
    described
}

/// Attributable write-access failure, or `None` when `err` is some other I/O.
///
/// Shared by [`crate::OrbitError::from_write_io`] and lock acquisition so
/// EROFS/EACCES always names `path` and hints at a sandbox/environment
/// condition instead of a store defect.
pub(crate) fn write_access_error_message(path: &Path, err: &io::Error) -> Option<String> {
    is_readonly_or_access_error(err).then(|| {
        format!(
            "`{}` is not writable: {err}; this is likely a sandbox or environment condition, not an Orbit store defect",
            path.display()
        )
    })
}

/// True when `error` is a read-only filesystem or access denial.
///
/// Matches both [`io::ErrorKind`] and the raw Unix errno so callers do not
/// have to re-derive EROFS/EACCES classification. Used to distinguish a
/// sandbox or environment mount from a store defect.
pub fn is_readonly_or_access_error(error: &io::Error) -> bool {
    match error.kind() {
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => true,
        _ => error
            .raw_os_error()
            .is_some_and(is_readonly_or_access_errno),
    }
}

#[cfg(unix)]
fn is_readonly_or_access_errno(code: i32) -> bool {
    code == libc::EROFS || code == libc::EACCES
}

#[cfg(not(unix))]
fn is_readonly_or_access_errno(_code: i32) -> bool {
    false
}
