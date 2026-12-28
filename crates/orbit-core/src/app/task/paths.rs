use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::physical::canonicalize_existing_prefix;
use orbit_common::fs::selector::{
    anchor_path, canonical_selector_in_workspace, exists_in_workspace,
};
use orbit_types::task::{
    CONTEXT_FILES_PRUNED_EVENT, ContextCreationState, MAX_CONTEXT_CREATION_SELECTORS,
    ReadinessGapCode, Task, TaskHistoryEntry, TaskPilotState, TaskStatus, task_readiness,
    unlinked_friction_mentions,
};
use orbit_types::workspace::WorkspacePaths;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::base_revision::{TreeEntryKind, tree_entry_kind_at};
use crate::app::task;
use crate::paths::find_linked_worktree_root;
use crate::runtime::Base;
use crate::runtime::Stored;

pub(crate) use crate::runtime::base::path::declared_context::canonicalize_context_files_for_read;

/// History event written when pruned declarations are restored from
/// [`CONTEXT_FILES_PRUNED_EVENT`] evidence.
pub(super) const CONTEXT_FILES_RESTORED_EVENT: &str = "context_files_restored";

/// Appended to a missing-target rejection so the caller learns the escape
/// instead of retrying blind. Every operator surface spells it as
/// `allow_missing_context`; the CLI flag is `--allow-missing-context`.
const MISSING_CONTEXT_ESCAPE_HINT: &str = "If this task will create it, pass \
     `allow_missing_context: true` (`--allow-missing-context` on the CLI)";

/// What an operator surface's selector screening established for one task
/// write, carried into the write so it commits with the scope it describes.
///
/// Only the screened writes ([`crate::app::task::add_task_screened`] and its
/// update counterparts) construct a non-default value, and the
/// write re-checks it against the task under the task lock, so neither a
/// transport field nor a copied value can mint creation intent.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ContextCreationAuthorization {
    /// Canonical missing selectors accepted as durable creation grants.
    pub(crate) authorize: Vec<String>,
    /// Set when a strict write accepted a missing selector because the task
    /// already holds a grant for it: the identity of that grant, which must
    /// still be the task's grant when the write commits.
    pub(crate) relied_on: Option<String>,
}

impl ContextCreationAuthorization {
    /// Canonical selectors this write authorizes for creation.
    pub fn authorized(&self) -> &[String] {
        &self.authorize
    }
}

/// The checkouts an operator-supplied context selector may resolve against.
struct ContextSelectorRoots {
    /// Workspace root inside the registered checkout.
    workspace: PathBuf,
    /// The linked worktree the call runs in, when the caller is in one and
    /// that directory exists there. A managed job run executes in such a
    /// worktree, so a file it just created exists only here until the work merges.
    caller_worktree: Option<PathBuf>,
    /// The commit `origin/<base>` last fetched to: the tree a new run starts
    /// from. The owner checkout may lag it, so it answers before a selector is
    /// reported missing. `None` when the tracking ref does not exist.
    base_commit: Option<String>,
}

impl ContextSelectorRoots {
    /// What the fetched base tip holds at `canonical`'s anchor, read from the
    /// object store without touching any checkout.
    fn base_entry_kind(&self, canonical: &str) -> Option<TreeEntryKind> {
        let revision = self.base_commit.as_deref()?;
        let anchor = anchor_path(canonical).ok()?;
        tree_entry_kind_at(&self.workspace, revision, &anchor)
    }
}

/// Why an operator-supplied selector was refused.
enum SelectorRejection {
    /// Well-formed and inside the workspace, but no anchor exists at the
    /// target yet. The only class the owning worker's relaxation accepts;
    /// `canonical` is the form the write would store.
    Missing {
        canonical: String,
        error: Box<OrbitError>,
    },
    /// Existing anchor with a different kind, potentially stale relative to the base.
    WrongKind {
        canonical: String,
        error: Box<OrbitError>,
    },
    /// Malformed, unsupported kind or outside the workspace: never relaxed.
    Invalid(OrbitError),
}

impl SelectorRejection {
    fn into_error(self) -> OrbitError {
        match self {
            Self::Missing { error, .. } => *error,
            Self::WrongKind { error, .. } => *error,
            Self::Invalid(error) => error,
        }
    }
}

/// The creation grant `task`'s history holds for its current scope.
pub(crate) fn context_creation_state(
    rt: &Stored,
    task: &Task,
) -> Result<ContextCreationState, OrbitError> {
    let history = task::get_task_history(rt, &task.id)?;
    Ok(ContextCreationState::resolve(
        &task.id,
        &task.context_files,
        task.updated_at,
        task.context_creation_sealed_at,
        history.iter(),
    ))
}

/// Screen the `context_files` of an operator-surface write that passed
/// `allow_missing_context`.
///
/// Syntax, workspace containment, supported kinds and the file/directory
/// kind of an existing target are enforced exactly as on a strict write;
/// only a missing anchor is accepted, and every such selector is returned
/// as an exact canonical creation grant. Grants are bounded per task.
pub(crate) fn authorize_missing_context(
    rt: &Base,
    selectors: &[String],
) -> Result<ContextCreationAuthorization, OrbitError> {
    if selectors.is_empty() {
        return Ok(ContextCreationAuthorization::default());
    }
    let roots = context_selector_roots(rt)?;
    let mut authorize = Vec::new();
    for selector in selectors {
        match ensure_selector_resolves(selector, &roots) {
            Ok(()) => {}
            Err(SelectorRejection::Missing { canonical, .. }) => {
                if !authorize.contains(&canonical) {
                    authorize.push(canonical);
                }
            }
            Err(rejection) => return Err(rejection.into_error()),
        }
    }
    if authorize.len() > MAX_CONTEXT_CREATION_SELECTORS {
        return Err(OrbitError::InvalidInput(format!(
            "allow_missing_context accepts at most {MAX_CONTEXT_CREATION_SELECTORS} \
             not-yet-created selectors per task; this write names {}",
            authorize.len()
        )));
    }
    Ok(ContextCreationAuthorization {
        authorize,
        relied_on: None,
    })
}

/// Reject context selectors whose filesystem anchor does not exist in the
/// workspace the task write will use.
///
/// This is an operator-surface guard: the screened add
/// ([`crate::app::task::add_task_screened`]) behind `orbit task add`, the
/// `orbit.task.add` tool and the dashboard `POST /api/tasks` runs it so a
/// mistyped selector cannot ship a task whose context is dead on arrival.
/// Existence is the filesystem anchor only: a `symbol:` name and kind are
/// parsed and stored, but not looked up. Every surface exposes an
/// explicit `allow_missing_context` escape for the deliberate
/// not-yet-created target, and the rejection names it. `add_task` and
/// `update_task` themselves stay permissive so internal callers are
/// unaffected.
#[cfg(test)]
pub(crate) fn ensure_context_selectors_exist(
    rt: &Base,
    selectors: &[String],
) -> Result<(), OrbitError> {
    if selectors.is_empty() {
        return Ok(());
    }

    let roots = context_selector_roots(rt)?;

    selectors.iter().try_for_each(|selector| {
        ensure_selector_resolves(selector, &roots).map_err(SelectorRejection::into_error)
    })
}

/// Authorize missing files with an existing parent while retaining strict
/// validation for every other selector.
pub(crate) fn authorize_files_with_existing_parents(
    rt: &Base,
    selectors: &[String],
) -> Result<ContextCreationAuthorization, OrbitError> {
    let mut authorization = ContextCreationAuthorization::default();
    if selectors.is_empty() {
        return Ok(authorization);
    }
    let roots = context_selector_roots(rt)?;
    for selector in selectors {
        match ensure_selector_resolves(selector, &roots) {
            Ok(()) => {}
            Err(SelectorRejection::Missing { canonical, .. })
                if missing_file_has_parent(&canonical, &roots) =>
            {
                if !authorization.authorize.contains(&canonical) {
                    authorization.authorize.push(canonical);
                }
            }
            Err(rejection) => return Err(rejection.into_error()),
        }
    }
    Ok(authorization)
}

/// Screen selectors for a task update,
/// relaxed for the worker that owns the task.
///
/// A managed run's worker declares the files it is about to create before
/// they exist, and the audit behind [ORB-12731] showed that is the common
/// case behind this guard firing — not typos. When the caller is bound to
/// `owner_run_id`, runs inside a linked worktree of the workspace, and
/// that run admitted `task_id` (the task's `job_run_id` binding worktree
/// setup stamps and a resume re-stamps), a selector whose only fault is a
/// missing anchor is accepted for that task and returned so the write
/// response can report it as unverified. Malformed, unsupported,
/// out-of-workspace, and wrong-kind selectors are still rejected, and a
/// task the run does not own gets the strict check with its escape hint.
///
/// A missing selector the task holds a durable creation grant for is
/// accepted for any caller, so re-sending a declared creation target
/// needs no new opt-out; the returned authorization pins that grant.
pub(crate) fn ensure_context_selectors_exist_for_task_write(
    rt: &Stored,
    task_id: &str,
    owner_run_id: Option<&str>,
    selectors: &[String],
) -> Result<(Vec<String>, ContextCreationAuthorization), OrbitError> {
    let mut authorization = ContextCreationAuthorization::default();
    if selectors.is_empty() {
        return Ok((Vec::new(), authorization));
    }

    let roots = context_selector_roots(rt.base())?;
    let relax_missing = roots.caller_worktree.is_some()
        && match owner_run_id {
            Some(run_id) => run_owns_task(rt, run_id, task_id)?,
            None => false,
        };
    let grant = match task::get_task(rt, task_id) {
        Ok(task) => context_creation_state(rt, &task)?,
        Err(OrbitError::NotFound { .. }) => ContextCreationState::Absent,
        Err(error) => return Err(error),
    };

    let mut unverified = Vec::new();
    for selector in selectors {
        match ensure_selector_resolves(selector, &roots) {
            Ok(()) => {}
            Err(SelectorRejection::Missing { canonical, .. })
                if grant.selectors().contains(&canonical) =>
            {
                authorization.relied_on = grant.identity();
            }
            Err(SelectorRejection::Missing { canonical, .. })
                if missing_file_has_parent(&canonical, &roots) =>
            {
                if !authorization.authorize.contains(&canonical) {
                    authorization.authorize.push(canonical);
                }
            }
            Err(SelectorRejection::Missing { canonical, .. }) if relax_missing => {
                unverified.push(canonical);
            }
            Err(SelectorRejection::Missing { canonical, error })
                if matches!(grant, ContextCreationState::Void) =>
            {
                return Err(OrbitError::InvalidInput(format!(
                    "{error} The task's earlier creation authorization no longer applies \
                     because its context_files changed without it, so `{canonical}` must be \
                     re-declared explicitly."
                )));
            }
            Err(rejection) => return Err(rejection.into_error()),
        }
    }
    Ok((unverified, authorization))
}

/// Whether the managed run `run_id` admitted `task_id`: the task carries
/// that run as its `job_run_id`. An unknown task is not owned; the write
/// that follows reports it as not found.
fn run_owns_task(rt: &Stored, run_id: &str, task_id: &str) -> Result<bool, OrbitError> {
    match task::get_task(rt, task_id) {
        Ok(task) => Ok(task.job_run_id.as_deref() == Some(run_id)),
        Err(OrbitError::NotFound { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Resolve the checkouts this call may validate selectors against.
fn context_selector_roots(rt: &Base) -> Result<ContextSelectorRoots, OrbitError> {
    let paths = rt.paths();
    if unbound_explicit_data_dir(paths, rt.workspace_runtime_binding().is_some()) {
        return Err(OrbitError::InvalidInput(format!(
            "context selectors cannot be validated because this call has no checkout binding; \
             the current directory is not inside a registered workspace of Orbit root '{}'. \
             Supply a workspace selector (name, id, or checkout path) so selectors can be \
             checked against the workspace the task is stored in",
            paths.orbit_dir.display()
        )));
    }

    let repo_root = &paths.repo_root;
    let canonical_repo_root = repo_root.canonicalize().map_err(|error| {
        OrbitError::InvalidInput(format!(
            "failed to resolve repository root '{}': {error}",
            repo_root.display()
        ))
    })?;

    let caller_worktree = rt
        .working_directory()
        .ok()
        .and_then(|cwd| find_linked_worktree_root(rt.env(), &cwd, &canonical_repo_root))
        .and_then(|worktree| worktree.canonicalize().ok())
        .filter(|worktree| worktree.is_dir());

    Ok(ContextSelectorRoots {
        workspace: canonical_repo_root,
        caller_worktree,
        base_commit: task::fetched_base_commit(rt),
    })
}

pub(crate) fn context_workspace_root(repo_root: &Path, workspace_path: Option<&str>) -> PathBuf {
    workspace_path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.to_path_buf())
}

/// Build the history entry recording an explicit, evidence-backed restoration.
pub(super) fn context_files_restored_history_entry(
    actor: &str,
    restored: &[String],
) -> TaskHistoryEntry {
    TaskHistoryEntry::new(Utc::now(), actor.to_string(), CONTEXT_FILES_RESTORED_EVENT).with_note(
        Some(format!(
            "restored: {} (recorded by an earlier `{CONTEXT_FILES_PRUNED_EVENT}` entry)",
            restored.join(", ")
        )),
    )
}

/// Canonicalize context selectors for a task write, leaving selectors that do
/// not exist yet in place.
///
/// The core write path stays permissive on purpose: task-pilot apply,
/// automation seeding, and runtime host updates legitimately record targets the
/// task is about to create, and no read path drops a declaration for a missing
/// target ([ORB-12490]). Operator surfaces guard typos separately through
/// [`crate::app::task::add_task_screened`] and its update counterparts.
pub(crate) fn normalize_context_files_for_write(
    candidates: Vec<String>,
    workspace_root: &Path,
) -> Result<Vec<String>, OrbitError> {
    candidates
        .into_iter()
        .map(|entry| {
            canonical_selector_in_workspace(entry.as_str(), workspace_root)
                .map_err(|error| OrbitError::InvalidInput(error.to_string()))
        })
        .collect()
}

/// True when this runtime opened an explicit data directory with no checkout
/// to validate against. `repo_root` is the data dir itself, not a repository,
/// so selector checks must refuse rather than treat Orbit state files as
/// in-workspace targets.
fn unbound_explicit_data_dir(paths: &WorkspacePaths, has_checkout_binding: bool) -> bool {
    if has_checkout_binding {
        return false;
    }
    same_path(&paths.repo_root, &paths.orbit_dir) && same_path(&paths.orbit_dir, &paths.global_dir)
}

fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Check only canonical file selectors, against the same checkouts used for
/// selector resolution. Canonicalization has already enforced containment.
fn missing_file_has_parent(selector: &str, roots: &ContextSelectorRoots) -> bool {
    let Some(path) = selector.strip_prefix("file:") else {
        return false;
    };
    let Some(parent) = Path::new(path).parent() else {
        return false;
    };
    std::iter::once(roots.workspace.as_path())
        .chain(roots.caller_worktree.as_deref())
        .any(|root| root.join(parent).is_dir())
        || roots.base_entry_kind(&format!("dir:{}", parent.display())) == Some(TreeEntryKind::Dir)
}

/// Check one operator-supplied selector against the checkouts this call may
/// use: it must be a supported kind, name an existing anchor, and match that
/// target's file/directory kind.
///
/// The registered checkout answers first, so its message is the one an
/// operator sees for a genuinely dead selector. The caller's worktree answers
/// second: a file created there does not exist in the registered checkout yet,
/// and declaring it must not require turning the guard off for the whole call.
/// A worktree that finds the anchor with the wrong kind outranks a registered
/// checkout that merely lacks it, so the relaxation cannot wave through a
/// selector the caller's own checkout contradicts. The fetched base tip answers
/// last for missing or wrong-kind anchors: the owner checkout may lag
/// `origin/<base>`, where a path can exist or have a different kind.
fn ensure_selector_resolves(
    entry: &str,
    roots: &ContextSelectorRoots,
) -> Result<(), SelectorRejection> {
    let trimmed = entry.trim_start();
    if trimmed.trim().is_empty() {
        return Err(SelectorRejection::Invalid(OrbitError::InvalidInput(
            "selector input must not be empty".to_string(),
        )));
    }

    if trimmed.starts_with("module:") || trimmed.starts_with("command:") {
        return Err(SelectorRejection::Invalid(unsupported_selector_kind(entry)));
    }

    let checkouts = match resolve_selector_in(entry, trimmed, &roots.workspace) {
        Ok(()) => Ok(()),
        Err(registered_failure) => match roots.caller_worktree.as_deref() {
            Some(worktree) => {
                resolve_selector_in(entry, trimmed, worktree).map_err(|worktree_failure| {
                    match worktree_failure {
                        SelectorRejection::Invalid(_) | SelectorRejection::WrongKind { .. } => {
                            worktree_failure
                        }
                        SelectorRejection::Missing { .. } => registered_failure,
                    }
                })
            }
            None => Err(registered_failure),
        },
    };
    match checkouts {
        Err(SelectorRejection::Missing { canonical, error }) => {
            let expected = if canonical.starts_with("dir:") {
                TreeEntryKind::Dir
            } else {
                TreeEntryKind::File
            };
            match roots.base_entry_kind(&canonical) {
                Some(kind) if kind == expected => Ok(()),
                Some(_) => Err(SelectorRejection::Invalid(OrbitError::InvalidInput(
                    format!("selector `{entry}` does not match the target's file/directory kind"),
                ))),
                None => Err(SelectorRejection::Missing { canonical, error }),
            }
        }
        Err(SelectorRejection::WrongKind { canonical, error }) => {
            let expected = if canonical.starts_with("dir:") {
                TreeEntryKind::Dir
            } else {
                TreeEntryKind::File
            };
            if roots.base_entry_kind(&canonical) == Some(expected) {
                Ok(())
            } else {
                Err(SelectorRejection::WrongKind { canonical, error })
            }
        }
        other => other,
    }
}

/// Resolve one already-screened selector against a single canonicalized
/// checkout root.
fn resolve_selector_in(
    entry: &str,
    trimmed: &str,
    canonical_workspace: &Path,
) -> Result<(), SelectorRejection> {
    let canonical =
        canonical_selector_in_workspace(trimmed, canonical_workspace).map_err(|error| {
            SelectorRejection::Invalid(OrbitError::InvalidInput(format!(
                "selector `{entry}` is invalid: {error}"
            )))
        })?;

    if canonical.starts_with("module:") || canonical.starts_with("command:") {
        return Err(SelectorRejection::Invalid(unsupported_selector_kind(entry)));
    }

    if !exists_in_workspace(&canonical, canonical_workspace) {
        return Err(SelectorRejection::Missing {
            error: Box::new(OrbitError::InvalidInput(format!(
                "selector `{entry}` does not resolve to an existing in-workspace target; \
                 only the filesystem anchor is verified, not a `symbol:` name or kind. \
                 {MISSING_CONTEXT_ESCAPE_HINT}"
            ))),
            canonical,
        });
    }

    let anchor = anchor_path(&canonical).map_err(|error| {
        SelectorRejection::Invalid(OrbitError::InvalidInput(format!(
            "selector `{entry}` has no filesystem anchor: {error}"
        )))
    })?;
    let resolved = canonical_workspace.join(anchor);
    let matches_target_kind = if canonical.starts_with("dir:") {
        resolved.is_dir()
    } else {
        resolved.is_file()
    };

    if !matches_target_kind {
        return Err(SelectorRejection::WrongKind {
            canonical,
            error: Box::new(OrbitError::InvalidInput(format!(
                "selector `{entry}` does not match the target's file/directory kind"
            ))),
        });
    }

    Ok(())
}

fn unsupported_selector_kind(entry: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "selector `{entry}` must use file:, dir:, or symbol:"
    ))
}

/// Compute advisory warnings for a screened task add from the raw
/// `context_files` values the caller supplied and the created task. Warnings
/// are purely response-time signals; they do not block creation or mutate the
/// stored task.
pub(crate) fn compute_task_add_warnings(context_files: &[String], task: &Task) -> Vec<String> {
    let mut warnings = Vec::new();

    if missing_context_blocks_readiness(task) {
        warnings.push(
            "task created without context_files: it holds no file lock, so a drain will not approve it, and once promoted it can conflict with concurrent work. Add selectors for the files/dirs/symbols it will modify (a task update with context_files), or let the task pilot prepare it before promoting it".to_string(),
        );
    }

    let over: Vec<String> = context_files
        .iter()
        .filter(|e| is_over_inclusion_selector(e))
        .cloned()
        .collect();
    if !over.is_empty() {
        let listed = over.join(", ");
        warnings.push(format!(
            "context_files contains entries that look like reference material rather than modification targets: {}. Cite reference docs in the description; reserve context_files for files the task will modify or delete.",
            listed
        ));
    }

    warnings.extend(unlinked_friction_warning(task));
    warnings
}

/// Say that `task` names frictions its landing will not resolve, since only a
/// `resolves` relation does that. The shown update carries the task's existing
/// relations because the list it sends replaces them.
pub(crate) fn unlinked_friction_warning(task: &Task) -> Option<String> {
    let texts = [task.title.as_str(), task.description.as_str()]
        .into_iter()
        .chain(task.acceptance_criteria.iter().map(String::as_str));
    let unlinked = unlinked_friction_mentions(&task.relations, texts);
    if unlinked.is_empty() {
        return None;
    }
    let relations: Vec<Value> = task
        .relations
        .iter()
        .map(|relation| json!(relation))
        .chain(
            unlinked
                .iter()
                .map(|id| json!({ "type": "resolves", "target": id })),
        )
        .collect();
    let update = json!({ "id": task.id, "relations": relations });
    let ids = unlinked.into_iter().collect::<Vec<_>>().join(", ");
    Some(format!(
        "task '{}' names {ids} without a `resolves` relation, so landing it will not resolve \
         what it names. To resolve a friction of this workspace when the task lands, add the \
         relation with `orbit.task.update` (CLI: `orbit tool run orbit.task.update --input \
         '{update}'`), leaving out any friction cited only as background. `relations` replaces \
         the task's whole list",
        task.id
    ))
}

/// Whether readiness holds `task` on a blocking missing-context gap. The
/// warning follows that gap rather than the task type, so a defaulted chore is
/// warned like any other task. A backlog task's gap is advisory, and its
/// backlog footprint warning already says so, so it gets no second warning.
fn missing_context_blocks_readiness(task: &Task) -> bool {
    task.status == TaskStatus::Proposed
        && task_readiness(task, TaskPilotState::Enabled).is_some_and(|readiness| {
            readiness
                .gaps
                .iter()
                .any(|gap| gap.code == ReadinessGapCode::MissingContextFiles && gap.is_blocking())
        })
}

/// Returns true for entries that match the over-inclusion patterns (repo-root
/// convention docs, docs/design-patterns/**, .claude/**/CLAUDE.md). Feature
/// design docs under docs/design/<feature>/ are deliberately excluded per
/// CLAUDE.md "Same-PR updates".
fn is_over_inclusion_selector(entry: &str) -> bool {
    let raw = entry.trim();
    if raw.is_empty() {
        return false;
    }
    let Some((path_part, _)) = orbit_common::fs::selector::selector_path(raw) else {
        return false;
    };
    let p = path_part.trim();

    // docs/design-patterns/** (including bare dir)
    if p == "docs/design-patterns" || p.starts_with("docs/design-patterns/") {
        return true;
    }

    // repo-root convention files (exact match)
    if matches!(
        p,
        "ARCHITECTURE.md" | "CLAUDE.md" | "RELEASING.md" | "CHANGELOG.md" | "README.md"
    ) {
        return true;
    }

    // .claude/CLAUDE.md or .claude/**/CLAUDE.md
    if p == ".claude/CLAUDE.md" || (p.starts_with(".claude/") && p.ends_with("/CLAUDE.md")) {
        return true;
    }

    false
}

/// Whether a token names a pattern, a placeholder, or a host location rather
/// than a path inside the checkout: globs (`.orbit/**`), `<repo>/README.md`
/// placeholders, and `~/` home-relative host paths (`~/.orbit/config.toml`).
/// A description names these legitimately, and they are never in the checkout,
/// so reading them as missing repository files misleads. Absolute host paths
/// (such as `/tmp/u.json`) are filtered by workspace root rather than token
/// shape so that absolute paths inside the checkout are still checked.
fn is_non_repository_token(token: &str) -> bool {
    token.contains(['*', '?', '[', ']', '<', '>']) || token.starts_with('~')
}

pub(super) fn is_path_under_workspace(path: &Path, workspace_root: &Path) -> bool {
    if path.starts_with(workspace_root) {
        return true;
    }
    let canonical_root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| canonicalize_existing_prefix(workspace_root));
    if path.starts_with(&canonical_root) {
        return true;
    }
    let canonical_path = canonicalize_existing_prefix(path);
    canonical_path.starts_with(&canonical_root)
}

pub(super) fn normalize_path_token(token: &str) -> Option<String> {
    if token.is_empty() || token.contains("://") {
        return None;
    }

    let token = token.trim_matches('`').trim_end_matches('/');
    if token.is_empty() || is_non_repository_token(token) {
        return None;
    }
    let anchored = anchor_path(token)
        .ok()
        .map(|path| path.to_string_lossy().replace('\\', "/"));
    let path_token = anchored.as_deref().unwrap_or(token).to_string();

    let standalone_files = [
        "Cargo.toml",
        "Cargo.lock",
        "Makefile",
        "README.md",
        "AGENTS.md",
        "CLAUDE.md",
    ];
    let has_known_prefix = [
        "./",
        "../",
        "crates/",
        "src/",
        "tests/",
        "scripts/",
        "docs/",
        "examples/",
        ".orbit/",
    ]
    .iter()
    .any(|prefix| path_token.starts_with(prefix));
    let last_segment_looks_like_file = path_token
        .rsplit('/')
        .next()
        .is_some_and(|segment| segment.contains('.'));

    if has_known_prefix
        || standalone_files.contains(&path_token.as_str())
        || (path_token.contains('/') && last_segment_looks_like_file)
    {
        return Some(anchored.unwrap_or(path_token));
    }

    None
}

pub(super) fn task_path_exists(workspace_root: &Path, raw_path: &str) -> bool {
    exists_in_workspace(raw_path, workspace_root)
}
