//! Workspace and checkout lookup by selector, exact ID, and local path.

use orbit_common::OrbitError;
use orbit_types::workspace::{Workspace, WorkspaceCheckout, WorkspaceRegistry};
use std::path::Path;

/// Result of resolving a logical workspace selector, carrying whether it
/// matched a retired display name rather than the workspace's live id or name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedLogicalWorkspace<'a> {
    pub workspace: &'a Workspace,
    /// When `Some`, the selector matched this retired display name and
    /// forwarded to `workspace.name`.
    pub forwarded_from: Option<&'a str>,
}

/// Outcome of matching a workspace selector against a list of workspaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceSelectorMatch<'a> {
    /// Exactly one workspace matched, by live id or name, or else by one
    /// retired name.
    Found(ResolvedLogicalWorkspace<'a>),
    /// No workspace lists the selector as its id, name, or a retired name.
    NotFound,
    /// More than one workspace matched at the same precedence (live before
    /// retired); every match, in list order.
    Ambiguous(Vec<&'a Workspace>),
}

/// Standard operator and agent warning emitted when a retired workspace name
/// forwards to the workspace's current display name.
pub fn workspace_forward_warning(retired_name: &str, workspace: &Workspace) -> String {
    format!(
        "workspace '{}' was renamed to '{}' ({}); forwarding to '{}' — update references to use '{}'",
        retired_name, workspace.name, workspace.id, workspace.name, workspace.name
    )
}

/// Finds a workspace by id, live name, or retired name, rejecting ambiguous selectors.
pub fn find_workspace<'a>(
    registry: &'a WorkspaceRegistry,
    id_or_name: &str,
) -> Result<Option<&'a Workspace>, OrbitError> {
    find_workspace_with_forward(registry, id_or_name)
        .map(|resolved| resolved.map(|entry| entry.workspace))
}

/// Finds a workspace by id, live name, or retired name, reporting whether a
/// retired name forwarded the selector.
pub fn find_workspace_with_forward<'a>(
    registry: &'a WorkspaceRegistry,
    id_or_name: &str,
) -> Result<Option<ResolvedLogicalWorkspace<'a>>, OrbitError> {
    match match_workspace_selector(&registry.workspaces, id_or_name) {
        WorkspaceSelectorMatch::Found(resolved) => Ok(Some(resolved)),
        WorkspaceSelectorMatch::NotFound => Ok(None),
        WorkspaceSelectorMatch::Ambiguous(_) => Err(ambiguous_workspace_selector(id_or_name)),
    }
}

/// Finds a workspace by its exact catalog ID.
///
/// Checkout bindings and other persisted relations already store
/// `workspace_id`. Those lookups must not reuse [`find_workspace`], which
/// treats the argument as an id-or-name selector and fails closed when one
/// workspace's ID equals another's name.
pub fn find_workspace_by_id<'a>(
    registry: &'a WorkspaceRegistry,
    workspace_id: &str,
) -> Option<&'a Workspace> {
    registry
        .workspaces
        .iter()
        .find(|workspace| workspace.id == workspace_id)
}

/// Resolve a logical selector (registered name, `ws_*` id, or retired name) to
/// exactly one workspace.
///
/// The same fail-closed name/id grammar is used by the CLI `--workspace` flag
/// and MCP `resolve_workspace`. First-match is not
/// enough — two workspaces sharing a name must not silently pick one.
pub fn resolve_logical_workspace<'a>(
    registry: &'a WorkspaceRegistry,
    selector: &str,
) -> Result<&'a Workspace, OrbitError> {
    resolve_logical_workspace_with_forward(registry, selector).map(|resolved| resolved.workspace)
}

/// Resolve a logical selector to exactly one workspace and report whether a
/// retired name forwarded it.
pub fn resolve_logical_workspace_with_forward<'a>(
    registry: &'a WorkspaceRegistry,
    selector: &str,
) -> Result<ResolvedLogicalWorkspace<'a>, OrbitError> {
    match match_workspace_selector(&registry.workspaces, selector) {
        WorkspaceSelectorMatch::Found(resolved) => Ok(resolved),
        WorkspaceSelectorMatch::NotFound => Err(unknown_workspace_selector(selector)),
        WorkspaceSelectorMatch::Ambiguous(_) => Err(ambiguous_workspace_selector(selector)),
    }
}

/// Match `selector` against `workspaces` by live id or name, falling back to a
/// retired display name only when no live id or name matches.
///
/// This is the one id/name/retired-name grammar: the local catalog and the
/// federated `--host` lookup over a remote host's listed workspaces both call
/// it, so a selector resolves the same way on every surface. Matching more
/// than one workspace at the winning precedence is [`WorkspaceSelectorMatch::Ambiguous`];
/// callers fail closed rather than pick one.
pub fn match_workspace_selector<'a>(
    workspaces: &'a [Workspace],
    selector: &str,
) -> WorkspaceSelectorMatch<'a> {
    let live = workspaces
        .iter()
        .filter(|workspace| workspace.id == selector || workspace.name == selector)
        .map(|workspace| (workspace, None))
        .collect::<Vec<_>>();
    let mut matches = if live.is_empty() {
        workspaces
            .iter()
            .filter_map(|workspace| {
                workspace
                    .retired_names
                    .iter()
                    .find(|retired| retired.as_str() == selector)
                    .map(|retired| (workspace, Some(retired.as_str())))
            })
            .collect::<Vec<_>>()
    } else {
        live
    };
    match matches.len() {
        0 => WorkspaceSelectorMatch::NotFound,
        1 => {
            let (workspace, forwarded_from) = matches.remove(0);
            WorkspaceSelectorMatch::Found(ResolvedLogicalWorkspace {
                workspace,
                forwarded_from,
            })
        }
        _ => WorkspaceSelectorMatch::Ambiguous(
            matches
                .into_iter()
                .map(|(workspace, _)| workspace)
                .collect(),
        ),
    }
}

pub(crate) fn unknown_workspace_selector(selector: &str) -> OrbitError {
    OrbitError::unknown_workspace_selector(selector)
}

pub(crate) fn ambiguous_workspace_selector(selector: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "ambiguous workspace selector '{selector}'; it matches more than one registered workspace"
    ))
}

/// Finds the local checkout for an exact workspace ID.
///
/// Persisted relations and resolved bindings already store `workspace_id`.
/// Those lookups must not treat that stored id as an id-or-name selector:
/// doing so fails closed when one workspace's ID equals another's name.
pub fn find_checkout_by_id<'a>(
    registry: &'a WorkspaceRegistry,
    workspace_id: &str,
) -> Option<&'a WorkspaceCheckout> {
    registry
        .checkouts
        .iter()
        .find(|checkout| checkout.workspace_id == workspace_id)
}

/// Iterates logical workspaces that have a machine-local checkout binding.
pub fn local_workspaces(
    registry: &WorkspaceRegistry,
) -> impl Iterator<Item = (&Workspace, &WorkspaceCheckout)> {
    registry.checkouts.iter().filter_map(|checkout| {
        find_workspace_by_id(registry, &checkout.workspace_id)
            .map(|workspace| (workspace, checkout))
    })
}

/// Finds the local checkout for a path using longest-prefix matching across
/// its repository root and explicit path overrides.
///
/// The path matches as given and as the filesystem resolves it, with a tail
/// that no longer exists kept. A checkout is recorded at its resolved path, so
/// a spelling through a symlinked ancestor (macOS `/tmp` and `/var`, a
/// symlinked `~/workspace`) must still name a checkout whose directory has
/// since been deleted, where it can no longer be canonicalized whole. A tail
/// name that cannot be followed (a symlink loop) stays a missing name under the
/// resolved ancestor rather than discarding it. A dangling symlink whose target
/// is a recorded checkout root (the checkout directory is gone, the alias
/// remains) is followed to that target, so the alias and its descendants still
/// name the checkout.
pub fn find_checkout_by_path<'a>(
    registry: &'a WorkspaceRegistry,
    cwd: &Path,
) -> Option<&'a WorkspaceCheckout> {
    let resolved = orbit_common::fs::physical::physical_with_missing_tail(cwd);
    // Follows a dangling link to its stored target, which the per-component
    // resolution above leaves as a missing name under the link's own parent.
    let followed = orbit_common::fs::physical::canonicalize_existing_prefix(cwd);
    let mut best_match: Option<(&WorkspaceCheckout, usize)> = None;

    for checkout in &registry.checkouts {
        for candidate in std::iter::once(&checkout.repo_root).chain(&checkout.path_overrides) {
            if !cwd.starts_with(candidate)
                && !resolved.starts_with(candidate)
                && !followed.starts_with(candidate)
            {
                continue;
            }
            let candidate_len = candidate.as_os_str().len();
            if best_match.is_none_or(|(_, current_len)| candidate_len > current_len) {
                best_match = Some((checkout, candidate_len));
            }
        }
    }

    best_match.map(|(checkout, _)| checkout)
}

/// Finds the logical workspace for a path, but only through a machine-local
/// checkout binding. Checkoutless catalog entries can never match a path.
pub fn find_workspace_by_path<'a>(
    registry: &'a WorkspaceRegistry,
    cwd: &Path,
) -> Option<&'a Workspace> {
    let checkout = find_checkout_by_path(registry, cwd)?;
    find_workspace_by_id(registry, &checkout.workspace_id)
}

/// Finds a workspace by admin selector: a logical name, id, or retired name,
/// else an absolute checkout path.
///
/// The workspace admin verbs share this grammar. A logical match wins over
/// the path branch; a relative path never matches. The path branch is
/// [`find_workspace_by_path`], so a path matches only through a
/// machine-local checkout binding.
pub fn find_workspace_for_selector<'a>(
    registry: &'a WorkspaceRegistry,
    selector: &str,
) -> Result<Option<&'a Workspace>, OrbitError> {
    if let Some(workspace) = find_workspace(registry, selector)? {
        return Ok(Some(workspace));
    }
    if Path::new(selector).is_absolute() {
        return Ok(find_workspace_by_path(registry, Path::new(selector)));
    }
    Ok(None)
}
