use orbit_common::fs::physical::lexical_normalize;
use orbit_common::{Env, OrbitError};
use orbit_core::app::workspace::Opening;
use orbit_registry::{MachineIdentityState, inspect_machine_identity, workspace_registry};
use orbit_runtime::{OrbitRuntimeRoots, WorkspaceRootHint};
use orbit_types::identity::{MACHINE_ID_PREFIX, WORKSPACE_ID_PREFIX};
use orbit_types::tool::WorkerInvocation;
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry,
};
use serde_json::Value;
use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::ResolvedWorkspaceSelection;
use crate::workspace_catalog::attach as attach_workspace_catalog;

pub(super) enum CliWorkspaceTarget<'a> {
    CurrentRuntime,
    Checkout {
        workspace: &'a Workspace,
        checkout: &'a WorkspaceCheckout,
        rewrite_to_repo_root: bool,
        local_root: PathBuf,
        forwarded_from: Option<&'a str>,
    },
}

/// The two inputs every runtime open reads before it dispatches anything: the
/// global `config.toml` `[machine]` table, which classifies this machine for
/// the task-prefix projection, the automation identity, and registry
/// validation; and `workspaces.json`, which selects the checkout. Agents shell
/// out to `orbit` hundreds of times per run, so each is read once and threaded
/// through the open rather than re-read by every step that needs it
/// [DANI-10371].
pub(super) struct RuntimeOpenInputs {
    pub(super) global_root: PathBuf,
    pub(super) identity: MachineIdentityState,
    pub(super) registry: WorkspaceRegistry,
}

impl RuntimeOpenInputs {
    pub(super) fn read(global_root: &Path) -> Result<Self, OrbitError> {
        let identity = inspect_machine_identity(global_root)?;
        let registry = workspace_registry::load_registry_from_with_machine(
            &workspace_registry::registry_path_for(global_root),
            &identity,
        )?;
        Ok(Self {
            global_root: global_root.to_path_buf(),
            identity,
            registry,
        })
    }
}

/// Identity and workspace registry a runtime open already loaded.
///
/// The kernel stores this opaquely. Registry-owning callers downcast it
/// instead of reading `config.toml` and `workspaces.json` again.
#[derive(Clone)]
pub(crate) struct OpenedSelectorInputs {
    pub(crate) identity: MachineIdentityState,
    pub(crate) registry: WorkspaceRegistry,
}

/// Use one captured process environment for a workspace selector's Git lookups.
struct CheckoutGit(Env);

impl CheckoutGit {
    fn for_selection() -> Self {
        Self(orbit_core::app::host::composition_env())
    }

    /// The canonical Git common dir of `path`, or `None` when Git cannot say. A
    /// Git that timed out is logged and, like any `None`, matches no checkout.
    fn common_dir(&self, path: &Path) -> Option<PathBuf> {
        let common = orbit_common::fs::git::git_common_dir(&self.0, path)
            .inspect_err(|error| {
                if matches!(error, OrbitError::ProcessTimeout { .. }) {
                    tracing::warn!("cannot resolve the Git common dir: {error}");
                }
            })
            .ok()?;
        Some(canonical_path(&common))
    }
}

type WorkerCell = OnceCell<Result<Option<WorkerInvocation>, OrbitError>>;

/// The process's worker binding, read before any workspace opens, so the
/// workspace a command opens can depend on it.
///
/// The binding is restored from the host's protected invocation record on the
/// first ask for each root and never again: from the global root for a
/// claimed owner call, bootstrap and host routing, and from the generation
/// root, which `--root` and `ORBIT_ROOT` move, for the MCP server.
#[derive(Default)]
pub struct PreOpenWorkerBinding {
    global: WorkerCell,
    generation: WorkerCell,
}

impl PreOpenWorkerBinding {
    /// The worker binding in the global root.
    pub fn in_global_root(
        &self,
        env: &Env,
        global_root: Result<&Path, OrbitError>,
    ) -> Result<Option<&WorkerInvocation>, OrbitError> {
        restore_worker_binding(&self.global, global_root, env)
    }

    /// The worker binding as the MCP server reads it, in the generation root.
    pub fn in_generation_root(
        &self,
        env: &Env,
        generation_root: Result<&Path, OrbitError>,
    ) -> Result<Option<&WorkerInvocation>, OrbitError> {
        restore_worker_binding(&self.generation, generation_root, env)
    }

    /// Route a command to the workspace it opens. A claimed owner call
    /// (`claimed_owner_call`) from a worker whose execution machine is not its
    /// owner's takes the claimed-owner route; everything else opens
    /// `selection`. Only a claimed owner call reads the binding.
    pub fn route<'a>(
        &self,
        env: &Env,
        global_root: Result<&Path, OrbitError>,
        claimed_owner_call: bool,
        selection: Option<&'a str>,
    ) -> Result<PreOpenRoute<'a>, OrbitError> {
        if !claimed_owner_call {
            return Ok(PreOpenRoute::Selected(selection));
        }
        let claimed = self
            .in_global_root(env, global_root)?
            .is_some_and(|binding| binding.execution.machine_id != binding.owner_machine_id);
        Ok(if claimed {
            PreOpenRoute::ClaimedOwner
        } else {
            PreOpenRoute::Selected(selection)
        })
    }
}

/// Which workspace a command opens, decided before any is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreOpenRoute<'a> {
    /// A claimed worker's call to its owner. The follower's task registry
    /// has no copy of the owner's task, so the worker's bound checkout opens
    /// with a full runtime and Core carries the call over the run broker; a
    /// request selector never chooses this path.
    ClaimedOwner,
    /// Open the workspace this selection names, or the current directory's
    /// without one, as the command's runtime need says.
    Selected(Option<&'a str>),
}

pub(crate) fn retry_pipeline_worker_bootstrap<T>(
    mut bootstrap: impl FnMut() -> Result<T, OrbitError>,
    timeout: Duration,
    retry_interval: Duration,
) -> Result<T, OrbitError> {
    let deadline = Instant::now() + timeout;
    loop {
        match bootstrap() {
            Ok(runtime) => return Ok(runtime),
            Err(error) if error.sqlite_contention().is_some() && Instant::now() < deadline => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(retry_interval.min(remaining));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Read the common no-maintenance case without taking a write lock. If the
/// snapshot needs migration or checkout validation, re-read it under the lock
/// so a concurrent registration cannot be overwritten by the maintenance save.
pub(super) fn load_registry_for_selector_resolution(
    registry_path: &Path,
    identity: &MachineIdentityState,
) -> Result<WorkspaceRegistry, OrbitError> {
    workspace_registry::load_validated_registry_from_with_machine(
        registry_path,
        workspace_registry::WorkspaceValidationMode::BestEffort,
        identity,
    )
}

/// The host data directory a registry lookup reads: the `--root` override when
/// one was passed, the trusted managed registry locator for a managed child,
/// and `~/.orbit` otherwise. A relative `--root` is joined to the process
/// current directory, as workspace root resolution does, so the same relative
/// path names a different registry from each directory. An absolute `--root`,
/// the managed locator and the `~/.orbit` default are not derived from cwd, so
/// a registry-first command resolves them from any directory.
///
/// This is the single answer to "which registry does `--root` select?", shared
/// by every root-aware surface — including the dashboard, which used to load
/// the machine-global registry unconditionally (ORB-11388).
pub fn global_root_for(root_override: Option<&Path>) -> Result<PathBuf, OrbitError> {
    let root = match root_override {
        Some(root) if root.is_absolute() => Ok(root.to_path_buf()),
        Some(root) => std::env::current_dir()
            .map(|cwd| cwd.join(root))
            .map_err(|error| OrbitError::Io(error.to_string())),
        None => orbit_runtime::resolve_global_root(&orbit_core::app::host::composition_env()),
    }?;
    Ok(orbit_runtime::resolve_existing_root_traversal(root))
}

pub(super) fn cli_workspace_selector(input: &Value) -> Result<Option<String>, OrbitError> {
    match input.get("workspace") {
        None => Ok(None),
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(OrbitError::InvalidInput(
            "`workspace` must be a string".to_string(),
        )),
    }
}

pub(super) fn resolve_cli_workspace_target<'a>(
    registry: &'a WorkspaceRegistry,
    repo_root: &Path,
    selector: &str,
    local_machine_id: Option<&str>,
) -> Result<CliWorkspaceTarget<'a>, OrbitError> {
    let selector = local_workspace_selector(selector, local_machine_id)?;
    if selector_looks_like_path(selector) {
        return resolve_cli_workspace_path(registry, Some(repo_root), selector);
    }
    let (workspace, checkout, forwarded_from) = resolve_named_cli_checkout(registry, selector)?;
    Ok(CliWorkspaceTarget::Checkout {
        workspace,
        checkout,
        rewrite_to_repo_root: true,
        local_root: checkout.orbit_dir.clone(),
        forwarded_from,
    })
}

pub(super) fn resolve_cli_workspace_binding<'a>(
    registry: &'a WorkspaceRegistry,
    selector: &str,
    local_machine_id: Option<&str>,
) -> Result<
    (
        &'a Workspace,
        &'a WorkspaceCheckout,
        PathBuf,
        Option<&'a str>,
    ),
    OrbitError,
> {
    let selector = local_workspace_selector(selector, local_machine_id)?;
    match if selector_looks_like_path(selector) {
        resolve_cli_workspace_path(registry, None, selector)?
    } else {
        let (workspace, checkout, forwarded_from) = resolve_named_cli_checkout(registry, selector)?;
        CliWorkspaceTarget::Checkout {
            workspace,
            checkout,
            local_root: checkout.orbit_dir.clone(),
            rewrite_to_repo_root: true,
            forwarded_from,
        }
    } {
        CliWorkspaceTarget::Checkout {
            workspace,
            checkout,
            local_root,
            forwarded_from,
            ..
        } => Ok((workspace, checkout, local_root, forwarded_from)),
        CliWorkspaceTarget::CurrentRuntime => Err(unsupported_cli_workspace(selector)),
    }
}

/// Federation advertises `hm_*/ws_*` selectors. The local CLI can resolve
/// only this machine's member; a foreign host must not be treated as a path.
fn local_workspace_selector<'a>(
    selector: &'a str,
    local_machine_id: Option<&str>,
) -> Result<&'a str, OrbitError> {
    let Some((host, workspace)) = selector.split_once('/') else {
        return Ok(selector);
    };
    if !host.starts_with(MACHINE_ID_PREFIX)
        || !workspace.starts_with(WORKSPACE_ID_PREFIX)
        || workspace.contains('/')
    {
        return Ok(selector);
    }
    if local_machine_id == Some(host) {
        return Ok(workspace);
    }
    Err(OrbitError::InvalidInput(format!(
        "workspace selector '{selector}' belongs to host '{host}', not this local host{}",
        local_machine_id
            .map(|id| format!(" '{id}'"))
            .unwrap_or_default()
    )))
}

pub(super) fn resolve_named_cli_checkout<'a>(
    registry: &'a WorkspaceRegistry,
    selector: &str,
) -> Result<(&'a Workspace, &'a WorkspaceCheckout, Option<&'a str>), OrbitError> {
    let resolved = workspace_registry::resolve_logical_workspace_with_forward(registry, selector)?;
    let workspace = resolved.workspace;
    let checkout = registry
        .checkouts
        .iter()
        .find(|checkout| checkout.workspace_id == workspace.id)
        .ok_or_else(|| unsupported_cli_workspace(selector))?;
    Ok((workspace, checkout, resolved.forwarded_from))
}

pub(super) fn resolve_cli_workspace_path<'a>(
    registry: &'a WorkspaceRegistry,
    repo_root: Option<&Path>,
    selector: &str,
) -> Result<CliWorkspaceTarget<'a>, OrbitError> {
    let git = CheckoutGit::for_selection();
    let raw = Path::new(selector);
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(raw)
    };
    if let Ok(canonical) = candidate.canonicalize()
        && canonical.is_dir()
    {
        if let Some(checkout) = find_checkout_for_canonical_path(registry, &canonical)
            .or_else(|| find_checkout_for_git_common_dir(registry, &canonical, &git))
        {
            let workspace =
                workspace_registry::find_workspace_by_id(registry, &checkout.workspace_id)
                    .ok_or_else(|| unsupported_cli_workspace(selector))?;
            return Ok(CliWorkspaceTarget::Checkout {
                workspace,
                checkout,
                rewrite_to_repo_root: false,
                local_root: local_root_for_selected_path(checkout, &canonical),
                forwarded_from: None,
            });
        }
        if let Some(repo_root) = repo_root
            && path_is_inside(repo_root, &canonical)
        {
            return Ok(CliWorkspaceTarget::CurrentRuntime);
        }
    }
    if let Some(checkout) = find_checkout_for_raw_path(registry, &candidate) {
        let workspace = workspace_registry::find_workspace_by_id(registry, &checkout.workspace_id)
            .ok_or_else(|| unsupported_cli_workspace(selector))?;
        return Ok(CliWorkspaceTarget::Checkout {
            workspace,
            checkout,
            rewrite_to_repo_root: false,
            local_root: checkout.orbit_dir.clone(),
            forwarded_from: None,
        });
    }
    if let Some(owner) = unregistered_record_owner(&git.0, registry, &candidate) {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace path '{}' is unregistered; {owner}",
            candidate.display()
        )));
    }
    Err(unsupported_cli_workspace(selector))
}

pub(super) fn find_checkout_for_canonical_path<'a>(
    registry: &'a WorkspaceRegistry,
    canonical: &Path,
) -> Option<&'a WorkspaceCheckout> {
    registry.checkouts.iter().find(|checkout| {
        canonical_path(&checkout.repo_root) == canonical
            || canonical_path(&checkout.orbit_dir) == canonical
            || checkout
                .path_overrides
                .iter()
                .any(|override_path| canonical_path(override_path) == canonical)
    })
}

pub(super) fn find_checkout_for_raw_path<'a>(
    registry: &'a WorkspaceRegistry,
    candidate: &Path,
) -> Option<&'a WorkspaceCheckout> {
    let normalized = lexical_normalize(candidate);
    find_checkout_for_canonical_path(registry, &normalized)
        .or_else(|| workspace_registry::find_checkout_by_path(registry, &normalized))
}

fn find_checkout_for_git_common_dir<'a>(
    registry: &'a WorkspaceRegistry,
    selected: &Path,
    git: &CheckoutGit,
) -> Option<&'a WorkspaceCheckout> {
    let selected_common = git.common_dir(selected)?;
    let mut recorded = registry.checkouts.iter().filter(|checkout| {
        recorded_git_common_dir(checkout).is_some_and(|common| common == selected_common)
    });
    if let Some(first) = recorded.next() {
        return recorded.next().is_none().then_some(first);
    }
    // Recorded `.git` missed every checkout (for example a gitfile worktree
    // registered as the catalog checkout). Spawn only on that zero-hit path.
    let mut spawned = registry.checkouts.iter().filter(|checkout| {
        git.common_dir(&checkout.repo_root)
            .is_some_and(|common| common == selected_common)
    });
    let first = spawned.next()?;
    spawned.next().is_none().then_some(first)
}

/// The Git common dir recorded for a catalog checkout: `{orbit_dir}/../.git`
/// when that path is a directory. Linked-worktree gitfiles are not the common
/// dir and return `None` so the caller can fall back to a git spawn.
pub(super) fn recorded_git_common_dir(checkout: &WorkspaceCheckout) -> Option<PathBuf> {
    let git_dir = checkout.orbit_dir.parent()?.join(".git");
    git_dir.is_dir().then(|| canonical_path(&git_dir))
}

/// Keep registered/shared state on the catalog checkout while choosing the
/// Git-versioned local root of an explicitly selected linked checkout.
pub(super) fn local_root_for_selected_path(
    checkout: &WorkspaceCheckout,
    selected: &Path,
) -> PathBuf {
    if canonical_path(&checkout.orbit_dir) == selected {
        return checkout.orbit_dir.clone();
    }
    git_workdir_root(selected)
        .map(|root| root.join(".orbit"))
        .unwrap_or_else(|| checkout.orbit_dir.clone())
}

/// Runtime `local_root` for a selector open.
///
/// Standing in a Git-linked worktree of the selected checkout uses that
/// worktree's `.orbit` for Git-versioned definitions on both read-only and
/// writable opens, while `shared_root` stays the registered primary. Otherwise
/// read-only opens keep an explicit linked-path candidate root, and writable
/// opens keep the registered primary so a linked path selector from another
/// cwd cannot retarget mutations [ORB-12665].
pub(super) fn local_root_for_runtime_open(
    selected: &ResolvedWorkspaceSelection,
    cwd: &Path,
    read_only: bool,
) -> PathBuf {
    if let Some(local_root) = linked_worktree_local_root(&selected.checkout, cwd) {
        return local_root;
    }
    if read_only {
        selected.local_root.clone()
    } else {
        selected.checkout.orbit_dir.clone()
    }
}

/// `.orbit` of `cwd` when it is a Git-linked worktree of `checkout`.
///
/// Returns `None` when cwd is the registered checkout itself, outside Git, or
/// a checkout of another repository. Managed jrun worktrees live under
/// `<repo>/.orbit/state/worktrees/**`, so a path-prefix test is not enough;
/// Git's common directory is the identity.
pub(super) fn linked_worktree_local_root(
    checkout: &WorkspaceCheckout,
    cwd: &Path,
) -> Option<PathBuf> {
    let worktree = git_workdir_root(cwd)?;
    if canonical_path(&worktree) == canonical_path(&checkout.repo_root) {
        return None;
    }
    let git = CheckoutGit::for_selection();
    let worktree_common = git.common_dir(&worktree)?;
    let registered_common =
        recorded_git_common_dir(checkout).or_else(|| git.common_dir(&checkout.repo_root))?;
    (worktree_common == registered_common).then(|| worktree.join(".orbit"))
}

/// Worktree root of `path` from the filesystem `.git` marker, without spawning
/// git. A linked worktree's `.git` is a file; a primary checkout's is a directory.
pub(super) fn git_workdir_root(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|ancestor| {
        let git_marker = ancestor.join(".git");
        (git_marker.is_dir() || git_marker.is_file()).then(|| canonical_path(ancestor))
    })
}

pub(super) fn same_cli_checkout(repo_root: &Path, checkout: &WorkspaceCheckout) -> bool {
    canonical_path(repo_root) == canonical_path(&checkout.repo_root)
}

pub(super) fn path_is_inside(parent: &Path, child: &Path) -> bool {
    child.starts_with(canonical_path(parent))
}

pub(super) fn canonical_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Whether a workspace selector is a checkout path rather than a registered
/// name or logical ID. One owner for that classification: a bare name must
/// never be silently joined to cwd and prefix-matched (ORB-11388).
pub fn selector_looks_like_path(selector: &str) -> bool {
    let path = Path::new(selector);
    path.is_absolute()
        || selector == "."
        || selector == ".."
        || selector.contains('/')
        || selector.contains('\\')
}

pub(super) fn set_input_workspace(input: &mut Value, repo_root: &Path) -> Result<(), OrbitError> {
    let Some(object) = input.as_object_mut() else {
        return Err(OrbitError::InvalidInput(
            "tool input must be a JSON object".to_string(),
        ));
    };
    object.insert(
        "workspace".to_string(),
        Value::String(repo_root.to_string_lossy().into_owned()),
    );
    Ok(())
}

pub(super) fn unsupported_cli_workspace(selector: &str) -> OrbitError {
    OrbitError::unknown_workspace_selector(selector)
}

pub(super) fn inactive_cli_workspace(
    workspace: &Workspace,
    checkout: &WorkspaceCheckout,
) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "workspace '{}' ({}) is {} on this machine; recorded checkout path: {}",
        workspace.name,
        workspace.id,
        workspace.status,
        checkout.repo_root.display(),
    ))
}

/// The task prefix a present machine identity projects onto the allocator.
///
/// Absent identity leaves the allocator prefix untouched. Callers hand this
/// to the writable runtime build, which applies it on the `TaskRegistryStore`
/// that build already opens. This does not open a store: a separate open
/// only to project the prefix duplicated that one. A present identity must
/// still agree with ids already minted locally; that check now fails the
/// runtime open instead of a store open that ran before it.
pub(super) fn sync_task_prefix_for_identity(identity: &MachineIdentityState) -> Option<&str> {
    match identity {
        MachineIdentityState::Present(identity) => Some(identity.task_prefix.as_str()),
        MachineIdentityState::Absent => None,
    }
}

/// Identity and registry for a CLI tool bind.
///
/// A core this process already opened carries both in its composition snapshot.
/// Cloning that snapshot does not re-read `workspaces.json` or `config.toml`.
/// A core opened without the snapshot still reads both files.
pub(super) fn cli_tool_bind_inputs(
    global_root: &Path,
    composition_snapshot: Option<&(dyn std::any::Any + Send + Sync)>,
) -> Result<(MachineIdentityState, WorkspaceRegistry), OrbitError> {
    if let Some(opened) =
        composition_snapshot.and_then(|snapshot| snapshot.downcast_ref::<OpenedSelectorInputs>())
    {
        return Ok((opened.identity.clone(), opened.registry.clone()));
    }
    let identity = inspect_machine_identity(global_root)?;
    let registry = load_registry_for_selector_resolution(
        &workspace_registry::registry_path_for(global_root),
        &identity,
    )?;
    Ok((identity, registry))
}

pub(super) fn replica_owner_for_checkout(checkout: &WorkspaceCheckout) -> Option<String> {
    (checkout.role == Some(WorkspaceCheckoutRole::Replica))
        .then(|| checkout.owner_machine_id.clone())
        .flatten()
}

pub(super) fn replica_owner_for_binding(
    binding: &orbit_runtime::WorkspaceRuntimeBinding,
) -> Option<String> {
    (binding.checkout_role == Some(WorkspaceCheckoutRole::Replica))
        .then(|| binding.owner_machine_id.clone())
        .flatten()
}

pub(super) fn workspace_root_hint(
    env: &orbit_common::Env,
    cwd: &Path,
) -> Option<WorkspaceRootHint> {
    let registry = workspace_registry::load_registry(env).ok()?;
    checkout_root_hint(&registry, cwd)
}

/// The catalog hint for `cwd` from a registry the caller already loaded.
pub(super) fn checkout_root_hint(
    registry: &WorkspaceRegistry,
    cwd: &Path,
) -> Option<WorkspaceRootHint> {
    let checkout = workspace_registry::find_checkout_by_path(registry, cwd)?;
    Some(WorkspaceRootHint {
        orbit_dir: checkout.orbit_dir.clone(),
    })
}

/// Resolve a catalog hint for a bootstrap command without crossing into a
/// nested, independently rooted Git repository.
///
/// Ordinary runtime lookup keeps longest-prefix registry semantics. Bootstrap
/// is different because it is allowed to create a workspace: an ancestor
/// checkout must not capture a new child repository before Core's Git-bounded
/// walk-up gets a chance to select `<child>/.orbit`. An explicit path override
/// rooted inside the child repository remains authoritative.
pub(super) fn bootstrap_workspace_root_hint(
    env: &orbit_common::Env,
    cwd: &Path,
) -> Option<WorkspaceRootHint> {
    let registry = workspace_registry::load_registry(env).ok()?;
    let checkout = workspace_registry::find_checkout_by_path(&registry, cwd)?;
    if checkout_crosses_nested_git_boundary(checkout, cwd) {
        return None;
    }
    Some(WorkspaceRootHint {
        orbit_dir: checkout.orbit_dir.clone(),
    })
}

pub(super) fn checkout_crosses_nested_git_boundary(
    checkout: &WorkspaceCheckout,
    cwd: &Path,
) -> bool {
    let cwd = canonical_path(cwd);
    let Some(git_root) = cwd.ancestors().find(|ancestor| {
        let git_marker = ancestor.join(".git");
        git_marker.is_dir() || git_marker.is_file()
    }) else {
        return false;
    };
    let git_root = canonical_path(git_root);

    !std::iter::once(&checkout.repo_root)
        .chain(&checkout.path_overrides)
        .map(|root| canonical_path(root))
        .any(|root| cwd.starts_with(&root) && root.starts_with(&git_root))
}

/// Resolve the registered checkout represented by this cwd/root pair in a
/// registry the caller already loaded for `roots.global_root`.
///
/// Cwd is authoritative when several checkouts deliberately share one
/// explicit root. The historical orbit-dir fallback remains for ordinary and
/// linked-worktree roots, where the shared root is still a checkout identity.
pub(crate) fn select_workspace_for_cwd_and_roots(
    cwd: &Path,
    roots: &OrbitRuntimeRoots,
    registry: &WorkspaceRegistry,
) -> Result<Option<ResolvedWorkspaceSelection>, OrbitError> {
    let shared = canonical_path(&roots.shared_root);

    if let Some(checkout) = workspace_registry::find_checkout_by_path(registry, cwd)
        && canonical_path(&checkout.orbit_dir) == shared
        && let Some(workspace) =
            workspace_registry::find_workspace_by_id(registry, &checkout.workspace_id)
    {
        return Ok(Some(ResolvedWorkspaceSelection {
            workspace: workspace.clone(),
            checkout: checkout.clone(),
            local_root: roots.local_root.clone(),
            forwarded_from: None,
        }));
    }

    // An explicit --root pins global_root to shared_root. In that mode an
    // orbit-dir-only fallback would silently select the first unrelated
    // checkout registered under the shared data directory.
    if canonical_path(&roots.global_root) == shared {
        return Ok(None);
    }

    Ok(
        registered_checkout_for_shared_root(registry, &shared).map(|(workspace, checkout)| {
            ResolvedWorkspaceSelection {
                workspace: workspace.clone(),
                checkout: checkout.clone(),
                local_root: roots.local_root.clone(),
                forwarded_from: None,
            }
        }),
    )
}

/// The registered checkout whose `.orbit` is the canonical `shared`, with its
/// logical workspace. One canonicalization per checkout serves both the
/// runtime binding and the replica-owner lookup of an open.
pub(super) fn registered_checkout_for_shared_root<'a>(
    registry: &'a WorkspaceRegistry,
    shared: &Path,
) -> Option<(&'a Workspace, &'a WorkspaceCheckout)> {
    workspace_registry::local_workspaces(registry)
        .find(|(_, checkout)| canonical_path(&checkout.orbit_dir) == shared)
}

fn unregistered_record_owner(
    env: &Env,
    registry: &WorkspaceRegistry,
    checkout: &Path,
) -> Option<String> {
    if registry.workspaces.is_empty() {
        return None;
    }
    let origin =
        orbit_common::fs::git::run_git(env, checkout, &["remote", "get-url", "origin"]).ok()?;
    if !origin.success {
        return None;
    }
    let origin = origin.stdout.trim();
    let mut matches = registry
        .workspaces
        .iter()
        .filter(|workspace| workspace.git_remote.as_deref() == Some(origin));
    let owner = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(match &owner.owner_machine_id {
        Some(machine) => format!(
            "use registered owner workspace '{}' on '{machine}'",
            owner.name
        ),
        None => format!("use registered owner workspace '{}'", owner.name),
    })
}

/// Assemble registry-derived facts at the existing runtime composition
/// boundary, from the machine-identity classification the caller already read.
///
/// Only a complete identity names a machine: an uninitialized root leaves
/// automation unattributed rather than failing the open.
pub(super) fn attach_registry_context(
    runtime: Opening,
    global_root: &Path,
    identity: &MachineIdentityState,
    registry: Option<&WorkspaceRegistry>,
) -> Opening {
    let location = identity
        .id()
        .map(|machine_id| orbit_types::task::ExecutionLocation {
            machine_id: machine_id.to_string(),
            machine_name: identity.name().map(ToOwned::to_owned),
        });
    let mut runtime = runtime.with_automation_execution_location(location);
    if let Some(registry) = registry {
        // Core projects the workspace identity from this same load; it must
        // not read `workspaces.json` again after the binding is settled.
        let opened = workspace_registry::find_workspace_by_path(registry, runtime.repo_root())
            .map(|workspace| (workspace.id.clone(), workspace.name.clone()));
        if opened.is_none() {
            let owner = unregistered_record_owner(runtime.env(), registry, runtime.repo_root());
            runtime = runtime.with_unregistered_write_owner(owner);
        }
        runtime = runtime.with_opened_registered_workspace(opened);
        runtime = runtime.with_composition_snapshot(Arc::new(OpenedSelectorInputs {
            identity: identity.clone(),
            registry: registry.clone(),
        }));
    }
    let runtime = attach_workspace_catalog(runtime, global_root);
    // Creation-time crew draws on an owner may count a crew as runnable
    // when a host serving this workspace can run it, so declare the
    // registered hosts with their recorded operating systems, by machine
    // id. The runtime counts a registered host as serving only when this
    // workspace's own claim records show it pulled here recently;
    // registration alone never counts. Best-effort: an unreadable host
    // file leaves the list empty, which is exactly the single-host draw
    // behaviour, and never fails the open. Entries registered before
    // discovery reported an OS contribute nothing until re-added.
    // The caller already classified this machine; do not parse config.toml again.
    let registered = orbit_registry::hosts::load_host_registry_with_identity(global_root, identity)
        .map(|registry| {
            registry
                .hosts()
                .entries()
                .iter()
                .filter_map(|entry| entry.host_os.map(|os| (entry.machine_id.clone(), os)))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let runtime = runtime.with_registered_host_oses(registered);
    crate::worker_coordination::attach(runtime)
}

/// Read the worker binding under `root` once into `cell`.
fn restore_worker_binding<'a>(
    cell: &'a WorkerCell,
    root: Result<&Path, OrbitError>,
    env: &Env,
) -> Result<Option<&'a WorkerInvocation>, OrbitError> {
    let restored = cell.get_or_init(|| Opening::current_worker_invocation(env, root?));
    match restored {
        Ok(binding) => Ok(binding.as_ref()),
        Err(error) => Err(replay_refusal(error)),
    }
}

/// A refusal as stored is not `Clone`; a caller asking again for a value that
/// failed to resolve gets an equal error, with the variants root and binding
/// resolution raise kept as they are.
pub fn replay_refusal(error: &OrbitError) -> OrbitError {
    match error {
        OrbitError::InvalidInput(message) => OrbitError::InvalidInput(message.clone()),
        OrbitError::WorkspaceError(message) => OrbitError::WorkspaceError(message.clone()),
        OrbitError::PolicyDenied(message) => OrbitError::PolicyDenied(message.clone()),
        OrbitError::Io(message) => OrbitError::Io(message.clone()),
        other => OrbitError::Execution(other.to_string()),
    }
}
