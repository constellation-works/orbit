use orbit_common::{Env, OrbitError};
use orbit_core::app::workspace::Opening;
use orbit_core::app::workspace::{WorkspaceAuthorityAdoption, adopt_workspace_layout_authority};
use orbit_registry::{inspect_machine_identity, workspace_registry};
use orbit_runtime::{OrbitRuntimeRoots, ResolvedOrbitRoots, WorkspaceRuntimeBinding};
use orbit_types::workspace::{Workspace, WorkspaceCheckout, WorkspaceRegistry, WorkspaceStatus};
use serde_json::Value;
use std::path::{Path, PathBuf};

use super::RegisteredRuntimeFactory;
use super::model::{CliToolWorkspaceBinding, ResolvedWorkspaceSelection};
use crate::registry::runtime;
use crate::registry::runtime::selection::{
    CliWorkspaceTarget, RuntimeOpenInputs, bootstrap_workspace_root_hint, canonical_path,
    cli_tool_bind_inputs, cli_workspace_selector, git_workdir_root, inactive_cli_workspace,
    load_registry_for_selector_resolution, registered_checkout_for_shared_root,
    resolve_cli_workspace_binding, resolve_cli_workspace_target, same_cli_checkout,
    set_input_workspace, workspace_root_hint,
};

impl RegisteredRuntimeFactory {
    pub fn resolve_roots_for_cwd(
        env: &Env,
        cwd: &Path,
        root_override: Option<&Path>,
    ) -> Result<OrbitRuntimeRoots, OrbitError> {
        let hint = workspace_root_hint(env, cwd);
        Opening::resolve_roots_for_cwd(env, cwd, root_override, hint.as_ref())
    }

    pub fn resolve_bootstrap_roots_for_cwd(
        env: &Env,
        cwd: &Path,
        root_override: Option<&Path>,
    ) -> Result<OrbitRuntimeRoots, OrbitError> {
        let hint = bootstrap_workspace_root_hint(env, cwd);
        Opening::resolve_bootstrap_roots_for_cwd(env, cwd, root_override, hint.as_ref())
    }

    /// Refuse `orbit workspace init` when no explicit root is set and `cwd` is
    /// outside a Git work tree or sits in a non-git subdirectory of an already
    /// initialized Git workspace. An already-initialized non-git workspace at
    /// `cwd` itself is exempt outside a Git work tree, so reconciliation
    /// (`--force`) and re-registration after `orbit workspace remove` work at
    /// its own root; an uninitialized `.orbit/` there is not exempt.
    pub fn ensure_workspace_init_directory(
        env: &Env,
        cwd: &Path,
        orbit_dir: &Path,
        root_override: Option<&Path>,
    ) -> Result<(), OrbitError> {
        let has_explicit_root = root_override.is_some()
            || env
                .orbit_root()
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|value| !value.trim().is_empty());
        if has_explicit_root {
            return Ok(());
        }
        let canonical_cwd = canonical_path(cwd);
        let canonical_orbit = canonical_path(orbit_dir);
        let Some(git_root) = git_workdir_root(cwd) else {
            if canonical_orbit == canonical_cwd.join(".orbit")
                && orbit_runtime::is_initialized_orbit_root(orbit_dir)
            {
                return Ok(());
            }
            return Err(OrbitError::InvalidInput(format!(
                "current directory '{}' is outside a Git work tree; run `orbit workspace init` inside a Git repository root or initialize Git first (`git init`)",
                cwd.display()
            )));
        };
        if canonical_cwd != git_root
            && canonical_orbit != canonical_cwd.join(".orbit")
            && orbit_runtime::is_initialized_orbit_root(orbit_dir)
        {
            return Err(OrbitError::InvalidInput(format!(
                "current directory '{}' is a subdirectory of '{}', which already has an Orbit workspace at '{}'; run `orbit workspace init` inside a Git repository root or initialize Git first (`git init`)",
                cwd.display(),
                git_root.display(),
                orbit_dir.display()
            )));
        }
        Ok(())
    }

    pub fn try_resolve_initialized_roots(
        env: &Env,
        cwd: &Path,
        root_override: Option<&Path>,
    ) -> Result<Option<ResolvedOrbitRoots>, OrbitError> {
        let hint = workspace_root_hint(env, cwd);
        orbit_runtime::try_resolve_initialized_roots_with_hint(
            env,
            cwd,
            root_override,
            hint.as_ref(),
        )
    }

    /// Initialized workspace named by an explicit root, if that path is one.
    ///
    /// `Ok(None)` does not relax [`Self::try_resolve_initialized_roots`]: that
    /// entry point still errors when the same explicit path is not initialized.
    pub fn try_initialized_explicit_root(
        env: &Env,
        cwd: &Path,
        raw: &str,
    ) -> Result<Option<PathBuf>, OrbitError> {
        orbit_runtime::initialized_explicit_workspace_root(env, raw, cwd)
    }

    /// Initialized workspace discovered from `cwd`, ignoring `--root` and `ORBIT_ROOT`.
    ///
    /// Uses the same catalog hint as [`Self::try_resolve_initialized_roots`].
    /// Returns `Ok(None)` when nothing initialized is found. A broken workspace
    /// config is still an error.
    pub fn try_resolve_initialized_cwd_roots(
        env: &Env,
        cwd: &Path,
    ) -> Result<Option<ResolvedOrbitRoots>, OrbitError> {
        let hint = workspace_root_hint(env, cwd);
        orbit_runtime::try_resolve_initialized_cwd_roots_with_hint(env, cwd, hint.as_ref())
    }

    /// Normalize an explicit CLI owner selector without changing the opened core.
    ///
    /// Registered names, logical IDs and paths must resolve to the selected
    /// checkout. The exact internal task-partition ID remains accepted too,
    /// including when it differs from the logical registry ID, provided it
    /// does not select another registered workspace. Core retains responsibility
    /// for operator admission and the owner partition guard.
    pub fn resolve_cli_owner_workspace_at(
        env: &Env,
        global_root: &Path,
        repo_root: &Path,
        owner: &str,
        selector: &str,
    ) -> Result<String, OrbitError> {
        let registry = Self::load_registry_for_selectors(global_root)?;
        if selector == owner && workspace_registry::find_workspace(&registry, selector)?.is_none() {
            return Ok(owner.to_string());
        }
        let selected = Self::resolve_selector_in(
            env,
            &registry,
            selector,
            inspect_machine_identity(global_root)?.id(),
        )?;
        if !same_cli_checkout(repo_root, &selected.checkout) {
            return Err(OrbitError::CapabilityDenied(
                "retry owner workspace must match the selected workspace".into(),
            ));
        }
        Ok(owner.to_string())
    }

    /// Bind a CLI `orbit tool run` invocation to the workspace named in `input`.
    ///
    /// This is the single local CLI resolver above the tools. A non-empty
    /// `workspace` either rebinds to a new [`orbit_core::Core`] for that
    /// registered checkout or fails closed naming the selector. MCP resolves
    /// selectors independently on the accepting server and never falls back to
    /// process cwd.
    pub fn bind_cli_tool_workspace_for_core(
        env: &Env,
        global_root: &Path,
        repo_root: &Path,
        composition_snapshot: Option<&(dyn std::any::Any + Send + Sync)>,
        input: &mut Value,
        tool: &str,
    ) -> Result<CliToolWorkspaceBinding, OrbitError> {
        let Some(selector) = cli_workspace_selector(input)? else {
            return Ok(CliToolWorkspaceBinding::default());
        };
        runtime::refuse_cli_callback_workspace(env, global_root, tool, &selector)?;
        let (identity, registry) = cli_tool_bind_inputs(global_root, composition_snapshot)?;
        match resolve_cli_workspace_target(env, &registry, repo_root, &selector, identity.id())? {
            CliWorkspaceTarget::CurrentRuntime => Ok(CliToolWorkspaceBinding::default()),
            CliWorkspaceTarget::Checkout {
                workspace,
                checkout,
                rewrite_to_repo_root,
                forwarded_from,
                ..
            } => {
                if workspace.status != WorkspaceStatus::Active {
                    return Err(inactive_cli_workspace(workspace, checkout));
                }
                if rewrite_to_repo_root {
                    set_input_workspace(input, &checkout.repo_root)?;
                }
                let forward_warning = forwarded_from.map(|retired| {
                    workspace_registry::workspace_forward_warning(retired, workspace)
                });
                if same_cli_checkout(repo_root, checkout) {
                    return Ok(CliToolWorkspaceBinding {
                        core: None,
                        forward_warning,
                    });
                }
                let core = Self::open_registered_checkout_with_identity(
                    env,
                    global_root,
                    workspace,
                    checkout,
                    &identity,
                    Some(&registry),
                )?
                .with_workspace_forward_warning(forward_warning.clone())
                .into_command_core();
                Ok(CliToolWorkspaceBinding {
                    core: Some(core),
                    forward_warning,
                })
            }
        }
    }

    /// Resolve a workspace selector against this machine's registry.
    ///
    /// This is the shared server/CLI bootstrap seam. It performs correctness
    /// checks needed to construct a runtime, but makes no transport,
    /// authorization, or cross-machine routing decision.
    ///
    /// Non-active workspaces (such as a workspace whose checkout directory was
    /// deleted without teardown) cannot be bound by any CLI verb, including
    /// read-only inspection commands (`task list`, `task show`, `workspace show`,
    /// `doctor`), even if the Orbit root is still readable. The command fails
    /// closed naming the status and recorded checkout path.
    pub fn resolve_workspace_selector(
        env: &Env,
        global_root: &Path,
        selector: &str,
    ) -> Result<ResolvedWorkspaceSelection, OrbitError> {
        let identity = inspect_machine_identity(global_root)?;
        let registry = load_registry_for_selector_resolution(
            &workspace_registry::registry_path_for(global_root),
            &identity,
        )?;
        Self::resolve_selector_in(env, &registry, selector, identity.id())
    }

    /// The registry read [`Self::resolve_workspace_selector`] performs, exposed
    /// so a caller resolving several selectors at once reads `workspaces.json`
    /// once rather than once per selector [DANI-10365].
    pub(crate) fn load_registry_for_selectors(
        global_root: &Path,
    ) -> Result<WorkspaceRegistry, OrbitError> {
        load_registry_for_selector_resolution(
            &workspace_registry::registry_path_for(global_root),
            &inspect_machine_identity(global_root)?,
        )
    }

    /// [`Self::resolve_workspace_selector`] against a registry already loaded.
    pub(crate) fn resolve_selector_in(
        env: &Env,
        registry: &WorkspaceRegistry,
        selector: &str,
        local_machine_id: Option<&str>,
    ) -> Result<ResolvedWorkspaceSelection, OrbitError> {
        let (workspace, checkout, local_root, forwarded_from) =
            resolve_cli_workspace_binding(env, registry, selector, local_machine_id)?;
        if workspace.status != WorkspaceStatus::Active {
            return Err(inactive_cli_workspace(workspace, checkout));
        }
        Ok(ResolvedWorkspaceSelection {
            workspace: workspace.clone(),
            checkout: checkout.clone(),
            local_root,
            forwarded_from: forwarded_from.map(str::to_string),
        })
    }

    /// Record `global_root`'s generation authority as the one protecting the
    /// workspace `.orbit` at `shared_root`, which has recorded none, for
    /// `orbit migrate --adopt-authority`. This authority's catalog supplies
    /// the registration Core requires as evidence of its claim; see
    /// [`adopt_workspace_layout_authority`] for what else is validated.
    pub fn adopt_workspace_authority(
        env: &Env,
        global_root: &Path,
        shared_root: &Path,
        claimed: &Path,
    ) -> Result<WorkspaceAuthorityAdoption, OrbitError> {
        let inputs = RuntimeOpenInputs::read(global_root)?;
        let registered =
            registered_checkout_for_shared_root(&inputs.registry, &canonical_path(shared_root))
                .is_some();
        adopt_workspace_layout_authority(env, global_root, shared_root, claimed, registered)
    }
}

/// Build Core's authoritative runtime binding for a registered checkout.
/// The runtime ID deliberately comes from config.yaml rather than the logical
/// registry record because legacy installations may validly differ (L-0098).
pub fn workspace_runtime_binding(
    workspace: &Workspace,
    checkout: &WorkspaceCheckout,
) -> Result<WorkspaceRuntimeBinding, OrbitError> {
    orbit_runtime::workspace_runtime_binding(workspace, checkout)
}
