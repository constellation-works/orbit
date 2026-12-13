use orbit_common::{Env, OrbitError};
use orbit_core::app::plugin::host_plugin_rows;
use orbit_core::app::workspace::Opening;
use orbit_core::app::workspace::{
    WorkspaceAuthorityAdoption, adopt_workspace_layout_authority, verify_workspace_layout_authority,
};
use orbit_registry::{MachineIdentityState, inspect_machine_identity, workspace_registry};
use orbit_runtime::context::ActorIdentity;
use orbit_runtime::{
    OrbitRuntimeRoots, ResolvedOrbitRoots, WorkspaceRuntimeBinding,
    managed_workspace_selector_from_env,
};
use orbit_store::maintenance::task_registry::workspace_config_path;
use orbit_types::plugin::InstalledPlugin;
use orbit_types::workspace::{Workspace, WorkspaceCheckout, WorkspaceRegistry, WorkspaceStatus};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::selection::{
    CliWorkspaceTarget, RuntimeOpenInputs, attach_registry_context, bootstrap_workspace_root_hint,
    canonical_path, checkout_root_hint, cli_tool_bind_inputs, cli_workspace_selector,
    global_root_for, inactive_cli_workspace, load_registry_for_selector_resolution,
    local_root_for_runtime_open, registered_checkout_for_shared_root, replica_owner_for_binding,
    replica_owner_for_checkout, resolve_cli_workspace_binding, resolve_cli_workspace_target,
    retry_pipeline_worker_bootstrap, same_cli_checkout, select_workspace_for_cwd_and_roots,
    set_input_workspace, sync_task_prefix_for_identity, workspace_root_hint,
};

/// The layered runtime configuration file, read from both `global_root` and
/// the checkout's `.orbit` directory (`orbit_config::ConfigRoots`).
const CONFIG_TOML_FILE: &str = "config.toml";

/// Admit retry attempts for fifteen seconds. An attempt already in SQLite may
/// consume its five-second busy timeout, so wall-clock bootstrap is bounded to
/// twenty seconds. The parent observer has no shorter kill deadline and keeps
/// supervising an unclaimed pending child throughout this recovery window.
const PIPELINE_WORKER_BOOTSTRAP_RETRY_DEADLINE: Duration = Duration::from_secs(15);

const PIPELINE_WORKER_BOOTSTRAP_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// One server-local workspace selected from the registry, before Core opens a
/// runtime for it.
#[derive(Debug, Clone)]
pub struct ResolvedWorkspaceSelection {
    pub workspace: Workspace,
    pub checkout: WorkspaceCheckout,
    /// Definition/artifact root for the specifically selected checkout.
    ///
    /// A logical name or ID selects the registered primary checkout. An
    /// explicit linked-worktree path keeps shared stores on that registered
    /// checkout while using the linked checkout's `.orbit` for Git-versioned
    /// local definitions.
    pub local_root: PathBuf,
    /// Retired workspace name that forwarded to `workspace.name`, when the
    /// selector resolved through a retired forward rather than a live id/name.
    pub forwarded_from: Option<String>,
}

impl ResolvedWorkspaceSelection {
    /// Standard warning message when this selection resolved via a retired name.
    pub fn forward_warning(&self) -> Option<String> {
        self.forwarded_from
            .as_deref()
            .map(|retired| workspace_registry::workspace_forward_warning(retired, &self.workspace))
    }
}

/// Runtime selection and forwarding warning for one CLI tool invocation.
#[derive(Default)]
pub struct CliToolWorkspaceBinding {
    /// Runtime to use when the selected workspace differs from the current checkout.
    pub core: Option<orbit_core::Core>,
    /// Warning to print when the input selected a retired workspace name.
    pub forward_warning: Option<String>,
}

/// Stat-based fingerprint of the layered `config.toml` files a runtime's
/// settings are resolved from: the global `config.toml` and the workspace
/// `.orbit/config.toml`.
///
/// This is the config-only slice of [`RegisteredRuntimeStamp`], split out so
/// a long-lived host that keeps a built runtime (the dashboard) can notice a
/// config edit with only `stat` calls — no registry, plugin-store or audit
/// reads per request. Size and modification time, not content, so a
/// same-length edit inside one mtime tick is missed, as with the other
/// stamps here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLayerStamp {
    global_config: FileStamp,
    workspace_config: FileStamp,
}

impl ConfigLayerStamp {
    /// Stamp the config layers for a workspace rooted at `workspace_root`
    /// (its `.orbit` directory) under `global_root`. An absent or unreadable
    /// file stamps as nothing, so a file that later appears or disappears is
    /// itself a change.
    ///
    /// The paths mirror `ConfigRoots::new(global_root, workspace_root)` in
    /// Core's composition.
    pub fn read(global_root: &Path, workspace_root: &Path) -> Self {
        Self {
            global_config: FileStamp::read(&global_root.join(CONFIG_TOML_FILE)),
            workspace_config: FileStamp::read(&workspace_root.join(CONFIG_TOML_FILE)),
        }
    }
}

/// Freshness stamp for the inputs [`RegisteredRuntimeFactory`] reads while it
/// composes a runtime for one registered checkout.
///
/// Size and modification time, not content: the point is for a long-lived host
/// that keeps a built runtime to notice an edit without re-opening anything. A
/// caller that also compares the registry records it resolved (as the MCP
/// server does) covers same-size edits to those records; the stamp covers the
/// remaining composition inputs — the rest of the workspace registry file,
/// the host registry that supplies serving-host operating systems, the
/// checkout's own `config.yaml` task binding, and both `config.toml` layers
/// the runtime settings (crews, default crew, execution policy, this
/// machine's `[machine]` identity, and the workspace `[plugin_enablement]`
/// toggles) are resolved from at open — plus the host plugin rows, which
/// decide the plugin tool surface and live in the plugin store, not a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredRuntimeStamp {
    registry: FileStamp,
    host_registry: FileStamp,
    workspace_binding: FileStamp,
    pending_rebind: FileStamp,
    config: ConfigLayerStamp,
    /// The host plugin rows. A host `orbit plugin enable|disable` writes the
    /// plugin store, not a config file, so without this a cached runtime would
    /// keep serving the tool surface it was built with. A workspace toggle
    /// lives in `workspace_config` and is covered there. A store that cannot
    /// be read yet (a fresh host before its first open migrates it) serves no
    /// plugins, so it stamps as empty rather than forcing a reopen.
    host_plugins: Vec<InstalledPlugin>,
}

impl RegisteredRuntimeStamp {
    /// Stamp the composition inputs for `checkout`. An absent or unreadable
    /// file stamps as nothing, so a file that later appears or disappears is
    /// itself a change.
    ///
    /// The `config.toml` paths mirror `ConfigRoots::new(global_root,
    /// shared_root)` in Core's composition, where a registered checkout's
    /// shared root is its own `.orbit` directory.
    pub fn read(global_root: &Path, checkout: &WorkspaceCheckout) -> Self {
        let host_plugins =
            host_plugin_rows(orbit_core::app::workspace::store_opener(), global_root)
                .unwrap_or_default();
        Self::read_with_host_plugins(global_root, checkout, host_plugins)
    }

    /// Stamp composition inputs using host plugin rows already read by a
    /// long-lived host, avoiding a second config resolution and store open.
    pub fn read_with_host_plugins(
        global_root: &Path,
        checkout: &WorkspaceCheckout,
        host_plugins: Vec<InstalledPlugin>,
    ) -> Self {
        Self {
            registry: FileStamp::read(&workspace_registry::registry_path_for(global_root)),
            host_registry: FileStamp::read(&orbit_registry::hosts::hosts_path(global_root)),
            workspace_binding: FileStamp::read(&workspace_config_path(&checkout.orbit_dir)),
            pending_rebind: FileStamp::read(
                &global_root.join(crate::workspace_rebind::PENDING_REBIND),
            ),
            config: ConfigLayerStamp::read(global_root, &checkout.orbit_dir),
            host_plugins,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp(Option<(SystemTime, u64)>);

impl FileStamp {
    fn read(path: &Path) -> Self {
        Self(
            std::fs::metadata(path)
                .and_then(|metadata| Ok((metadata.modified()?, metadata.len())))
                .ok(),
        )
    }
}

/// How much state opening a runtime may write.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenAccess {
    /// An ordinary command.
    Write,
    /// An observation command: no stale-run reconciliation on open.
    ReadOnly,
    /// An inspection report: no store, registry or layout creation or
    /// migration on open.
    Observational,
}

/// Registry-aware runtime factory. Registered checkouts carry an explicit
/// Core workspace binding.
pub struct RegisteredRuntimeFactory;

impl RegisteredRuntimeFactory {
    /// The handle a server passes to an app's `exec` for one request, derived
    /// from the `Core` it keeps for the request's workspace and the session
    /// the request arrived on. Opens nothing.
    pub fn core_for_request(
        workspace: &orbit_core::Core,
        session: orbit_core::app::Session,
    ) -> orbit_core::Core {
        orbit_core::app::workspace::core_for_request(workspace, session)
    }

    /// Bootstrap the hidden detached worker with lock-only bounded recovery.
    pub fn initialize_pipeline_worker_with_overrides(
        env: &Env,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        actor: ActorIdentity,
    ) -> Result<orbit_core::Core, OrbitError> {
        retry_pipeline_worker_bootstrap(
            || {
                Self::initialize_with_overrides_mode(
                    env,
                    root_override,
                    workspace_selector,
                    OpenAccess::Write,
                    false,
                )
            },
            PIPELINE_WORKER_BOOTSTRAP_RETRY_DEADLINE,
            PIPELINE_WORKER_BOOTSTRAP_RETRY_INTERVAL,
        )
        .map(|opened| command_core(opened, actor))
    }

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

    /// Bootstrap a CLI runtime from `--root` and/or `--workspace`.
    ///
    /// `--workspace` is the workspace selector (name, `ws_*` id, or absolute
    /// checkout path). `--root` stays a data-directory override and is never
    /// overloaded as a selector. When `--root` is omitted, omitting
    /// `--workspace` uses the trusted managed `ORBIT_WORKSPACE` envelope when
    /// present, otherwise the cwd walk. An explicit `--root` instead owns the
    /// complete registry and workspace-resolution context, so a managed
    /// selector inherited from the parent cannot escape that root. An unknown
    /// or mismatched explicit selector fails closed and does not fall back to
    /// cwd.
    ///
    /// When cwd is a Git-linked worktree of the selected workspace, Git-versioned
    /// local definitions use that worktree's `.orbit` while shared task/runtime
    /// state stays on the registered primary. A logical selector from a cwd that
    /// is not such a worktree still opens the primary as `local_root`.
    pub fn initialize_with_overrides(
        env: &Env,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        actor: ActorIdentity,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::initialize_with_overrides_mode(
            env,
            root_override,
            workspace_selector,
            OpenAccess::Write,
            false,
        )
        .map(|opened| command_core(opened, actor))
    }

    /// Open a writable CLI runtime with the owner's admitted job defaults.
    /// Claimed-owner calls and detached workers keep their launch environment.
    pub fn initialize_cli_with_overrides(
        env: &Env,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        actor: ActorIdentity,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::initialize_with_overrides_mode(
            env,
            root_override,
            workspace_selector,
            OpenAccess::Write,
            false,
        )
        .map(|opened| {
            command_core(
                opened.with_clock_env(orbit_config::OwnerJobOrigin::Cli),
                actor,
            )
        })
    }

    /// Construct a workspace runtime for an observation command without the
    /// usual stale-run reconciliation performed during normal runtime open.
    pub fn initialize_read_only_with_overrides(
        env: &Env,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        actor: ActorIdentity,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::initialize_with_overrides_mode(
            env,
            root_override,
            workspace_selector,
            OpenAccess::ReadOnly,
            false,
        )
        .map(|opened| command_core(opened, actor))
    }

    /// Construct a workspace runtime for an inspection report that audits
    /// existing state without creating, migrating or repairing any of it
    /// first (`orbit doctor`, STD-01 §R31). A store that is missing or needs
    /// migration fails the open, and the report names the setup step.
    pub fn initialize_observational_with_overrides(
        env: &Env,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        actor: ActorIdentity,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::initialize_with_overrides_mode(
            env,
            root_override,
            workspace_selector,
            OpenAccess::Observational,
            false,
        )
        .map(|opened| command_core(opened, actor))
    }

    /// Host-scoped and plugin inspection use a registered checkout when one is
    /// selected by cwd or `--workspace`, otherwise they read host state from
    /// the global root. An unregistered cwd must never become a workspace as a
    /// side effect, and a foreign-generation join must not open the shared
    /// unbound task partition for it [ORB-19676].
    pub fn initialize_host_read_only_with_overrides(
        env: &Env,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        actor: ActorIdentity,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::initialize_with_overrides_mode(
            env,
            root_override,
            workspace_selector,
            OpenAccess::ReadOnly,
            true,
        )
        .map(|opened| command_core(opened, actor))
    }

    /// Open a registered checkout as a long-lived service [`orbit_core::Core`].
    ///
    /// This open does not read `clock.env`. `orbit mcp serve` uses
    /// [`Self::open_mcp_serve_checkout_core_for`].
    pub fn open_registered_checkout_core_for(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::open_registered_checkout_for(env, global_root, workspace, checkout)
            .map(Opening::into_service_core)
    }

    /// Open a registered checkout as the core `orbit mcp serve` keeps.
    ///
    /// Owner jobs this core starts receive the same `clock.env` child
    /// defaults a clock tick would give them. A missing file changes nothing.
    /// A refused file is logged and the open still returns the core.
    pub fn open_mcp_serve_checkout_core_for(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::open_registered_checkout_for(env, global_root, workspace, checkout).map(|opened| {
            opened
                .with_clock_env(orbit_config::OwnerJobOrigin::Mcp)
                .into_service_core()
        })
    }

    /// Open an explicitly selected registered checkout for observational
    /// service reads as an [`orbit_core::Core`].
    pub fn open_registered_checkout_observational_core(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::open_registered_checkout_observational(env, global_root, workspace, checkout).map(
            |opened| {
                opened
                    .with_workspace_explicitly_selected(true)
                    .into_service_core()
            },
        )
    }

    /// Open a resolved checkout as the [`orbit_core::Core`] a long-lived
    /// server keeps for it.
    ///
    /// Dashboard jobs this core starts receive the same `clock.env` child
    /// defaults a clock tick would give them. A missing file changes nothing.
    /// A refused file is logged and the open still returns the core.
    pub fn open_resolved_checkout_core_for(
        env: &Env,
        global_root: &Path,
        shared_root: &Path,
        local_root: &Path,
        binding: WorkspaceRuntimeBinding,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::open_resolved_checkout_for(env, global_root, shared_root, local_root, binding).map(
            |opened| {
                opened
                    .with_clock_env(orbit_config::OwnerJobOrigin::Service)
                    .into_service_core()
            },
        )
    }

    /// Open a resolved checkout write-free, as an inspection report needs it:
    /// no store, registry or layout is created, migrated or upgraded and no
    /// stale run is reconciled (STD-01 §R31). A store that is missing or
    /// needs migration fails the open. The core is the caller's, never a
    /// server's cached writable runtime.
    pub fn open_resolved_checkout_observational_core(
        env: &Env,
        global_root: &Path,
        shared_root: &Path,
        binding: WorkspaceRuntimeBinding,
    ) -> Result<orbit_core::Core, OrbitError> {
        crate::workspace_rebind::refuse_pending_checkout_rebind(global_root, shared_root)?;
        let identity = inspect_machine_identity(global_root)?;
        let replica_owner = replica_owner_for_binding(&binding);
        Opening::bound_observational(env, global_root, shared_root, binding)
            .map(|runtime| {
                attach_registry_context(
                    runtime.with_coordination_write_owner(replica_owner),
                    global_root,
                    &identity,
                    None,
                )
            })
            .map(|opened| opened.into_service_core())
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
        super::refuse_cli_callback_workspace(env, global_root, tool, &selector)?;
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

    /// Open resolved roots with the registry context of their registered
    /// checkout, if any. Only downstream tests open this way.
    #[cfg(feature = "test-support")]
    pub(crate) fn open_resolved_roots(
        env: &Env,
        roots: OrbitRuntimeRoots,
    ) -> Result<Opening, OrbitError> {
        crate::workspace_rebind::refuse_pending_checkout_rebind(
            &roots.global_root,
            &roots.shared_root,
        )?;
        let inputs = RuntimeOpenInputs::read(&roots.global_root)?;
        let registered = registered_checkout_for_shared_root(
            &inputs.registry,
            &canonical_path(&roots.shared_root),
        );
        let binding = registered
            .map(|(workspace, checkout)| workspace_runtime_binding(workspace, checkout))
            .transpose()?;
        verify_workspace_layout_authority(env, &roots.global_root, &roots.shared_root)?;
        let task_prefix = sync_task_prefix_for_identity(&inputs.identity);
        let replica_owner =
            registered.and_then(|(_, checkout)| replica_owner_for_checkout(checkout));
        let runtime = match binding {
            Some(binding) => Opening::bound(env, &roots, binding, task_prefix),
            None => Opening::unbound(env, &roots, task_prefix),
        }?;
        Ok(attach_registry_context(
            runtime.with_coordination_write_owner(replica_owner),
            &roots.global_root,
            &inputs.identity,
            Some(&inputs.registry),
        ))
    }

    pub(crate) fn open_registered_checkout(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<Opening, OrbitError> {
        Self::open_registered_checkout_for(env, global_root, workspace, checkout)
    }

    /// Open a registered checkout for an observation command without stale-run
    /// reconciliation or other normal runtime-open writes.
    pub(crate) fn open_registered_checkout_read_only(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<Opening, OrbitError> {
        let identity = inspect_machine_identity(global_root)?;
        Self::open_registered_checkout_read_only_with_identity(
            env,
            global_root,
            workspace,
            checkout,
            &checkout.orbit_dir,
            &identity,
            None,
        )
    }

    /// Open existing registered state for routine inspection with no incidental
    /// database or task-index writes. Scheduling keeps its normal writable open.
    pub(crate) fn open_registered_checkout_observational(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<Opening, OrbitError> {
        crate::workspace_rebind::refuse_pending_checkout_rebind(global_root, &checkout.orbit_dir)?;
        let identity = inspect_machine_identity(global_root)?;
        Opening::bound_observational(
            env,
            global_root,
            &checkout.orbit_dir,
            workspace_runtime_binding(workspace, checkout)?,
        )
        .map(|runtime| {
            attach_registry_context(
                runtime.with_coordination_write_owner(replica_owner_for_checkout(checkout)),
                global_root,
                &identity,
                None,
            )
        })
    }

    fn initialize_with_overrides_mode(
        env: &Env,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        access: OpenAccess,
        host_fallback: bool,
    ) -> Result<Opening, OrbitError> {
        let read_only = access != OpenAccess::Write;
        let explicit_selector = workspace_selector
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        let selector = explicit_selector.or_else(|| {
            if root_override.is_some() {
                None
            } else {
                managed_workspace_selector_from_env(env)
            }
        });
        let Some(selector) = selector else {
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            // Without `--root`, the roots resolve against `resolve_global_root`,
            // so one read of that registry serves both the catalog hint and
            // the selection below. A failed read keeps the hint absent, as
            // before; the error surfaces from the re-read once roots resolve.
            let preloaded = match root_override {
                Some(_) => None,
                None => orbit_runtime::resolve_global_root(env)
                    .and_then(|global_root| RuntimeOpenInputs::read(&global_root))
                    .ok(),
            };
            let hint = preloaded
                .as_ref()
                .and_then(|inputs| checkout_root_hint(&inputs.registry, &cwd));
            // A host read launched from HOME has no workspace root to resolve.
            // Keep the ordinary resolver's refusal to adopt ~/.orbit for every
            // workspace operation; only this existing host-fallback route lends it.
            let host_root = preloaded.as_ref().filter(|inputs| {
                host_fallback
                    && hint.is_none()
                    && canonical_path(&cwd.join(".orbit")) == canonical_path(&inputs.global_root)
            });
            let mut roots = if let Some(inputs) = host_root {
                OrbitRuntimeRoots {
                    global_root: inputs.global_root.clone(),
                    shared_root: inputs.global_root.clone(),
                    local_root: inputs.global_root.clone(),
                }
            } else {
                Opening::resolve_roots_for_cwd(env, &cwd, root_override, hint.as_ref())?
            };
            let inputs = match preloaded {
                Some(inputs) if inputs.global_root == roots.global_root => inputs,
                _ => RuntimeOpenInputs::read(&roots.global_root)?,
            };
            crate::workspace_rebind::refuse_pending_checkout_rebind(
                &roots.global_root,
                &roots.shared_root,
            )?;
            let selection = select_workspace_for_cwd_and_roots(&cwd, &roots, &inputs.registry)?;
            if host_fallback && selection.is_none() {
                // A plugin inspection without a registered checkout has no
                // workspace pin file or workspace config to read. Keep every
                // runtime path at the host root, including the local root.
                roots.shared_root = roots.global_root.clone();
                roots.local_root = roots.global_root.clone();
            }
            let binding = selection
                .as_ref()
                .map(|selection| {
                    workspace_runtime_binding(&selection.workspace, &selection.checkout)
                })
                .transpose()?;
            if !read_only {
                // A discovered workspace may belong to another generation
                // authority: refuse before this open writes anything.
                verify_workspace_layout_authority(env, &roots.global_root, &roots.shared_root)?;
            }
            let replica_owner = selection
                .as_ref()
                .and_then(|selection| replica_owner_for_checkout(&selection.checkout));
            let global_root = roots.global_root.clone();
            let runtime = if access == OpenAccess::Observational {
                Opening::initialize_observational(env, roots, binding)
            } else if read_only {
                Opening::initialize_read_only(env, roots, binding)
            } else {
                Opening::initialize(
                    env,
                    roots,
                    binding,
                    sync_task_prefix_for_identity(&inputs.identity),
                )
            };
            return runtime.map(|runtime| {
                attach_registry_context(
                    runtime.with_coordination_write_owner(replica_owner),
                    &global_root,
                    &inputs.identity,
                    Some(&inputs.registry),
                )
            });
        };

        let global_root = global_root_for(env, root_override)?;
        let identity = inspect_machine_identity(&global_root)?;
        let registry = load_registry_for_selector_resolution(
            &workspace_registry::registry_path_for(&global_root),
            &identity,
        )?;
        let selected = Self::resolve_selector_in(env, &registry, &selector, identity.id())?;
        let forward_warning = selected.forward_warning();
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let local_root = local_root_for_runtime_open(env, &selected, &cwd, read_only);
        let opened = if access == OpenAccess::Observational {
            Self::open_registered_checkout_observational(
                env,
                &global_root,
                &selected.workspace,
                &selected.checkout,
            )
        } else if read_only {
            Self::open_registered_checkout_read_only_with_identity(
                env,
                &global_root,
                &selected.workspace,
                &selected.checkout,
                &local_root,
                &identity,
                Some(&registry),
            )
        } else {
            Self::open_registered_checkout_with_identity_and_local_root(
                env,
                &global_root,
                &selected.workspace,
                &selected.checkout,
                &local_root,
                &identity,
                Some(&registry),
            )
        };
        opened.map(|opening| opening.with_workspace_forward_warning(forward_warning))
    }

    fn open_registered_checkout_for(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<Opening, OrbitError> {
        // One identity read serves both the task-prefix projection and the
        // automation machine identity; a long-lived host opens enough runtimes
        // for a second resolution of the same global config to be pure overhead.
        let identity = inspect_machine_identity(global_root)?;
        Self::open_registered_checkout_with_identity(
            env,
            global_root,
            workspace,
            checkout,
            &identity,
            None,
        )
    }

    /// [`Self::open_registered_checkout_for`] from a machine-identity
    /// classification the caller already read to resolve the selector
    /// [DANI-10371].
    ///
    /// `registry`, when the caller already loaded it, is the snapshot later
    /// CLI binds reuse. `None` leaves that fallback reading `workspaces.json`.
    fn open_registered_checkout_with_identity(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
        identity: &MachineIdentityState,
        registry: Option<&WorkspaceRegistry>,
    ) -> Result<Opening, OrbitError> {
        Self::open_registered_checkout_with_identity_and_local_root(
            env,
            global_root,
            workspace,
            checkout,
            &checkout.orbit_dir,
            identity,
            registry,
        )
    }

    /// Open a registered checkout with an explicit Git-versioned `local_root`.
    ///
    /// Shared stores stay on `checkout.orbit_dir`. Callers that stand in a
    /// Git-linked worktree of this checkout pass that worktree's `.orbit` so
    /// tracked definitions (auto-task YAML) write there instead of the
    /// registered primary [ORB-12665].
    fn open_registered_checkout_with_identity_and_local_root(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
        local_root: &Path,
        identity: &MachineIdentityState,
        registry: Option<&WorkspaceRegistry>,
    ) -> Result<Opening, OrbitError> {
        crate::workspace_rebind::refuse_pending_checkout_rebind(global_root, &checkout.orbit_dir)?;
        verify_workspace_layout_authority(env, global_root, &checkout.orbit_dir)?;
        let binding = workspace_runtime_binding(workspace, checkout)?;
        Opening::bound(
            env,
            &OrbitRuntimeRoots {
                global_root: global_root.to_path_buf(),
                shared_root: checkout.orbit_dir.clone(),
                local_root: local_root.to_path_buf(),
            },
            binding,
            sync_task_prefix_for_identity(identity),
        )
        .map(|runtime| {
            attach_registry_context(
                runtime
                    .with_coordination_write_owner(replica_owner_for_checkout(checkout))
                    .with_workspace_explicitly_selected(true),
                global_root,
                identity,
                registry,
            )
        })
    }

    fn open_registered_checkout_read_only_with_identity(
        env: &Env,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
        local_root: &Path,
        identity: &MachineIdentityState,
        registry: Option<&WorkspaceRegistry>,
    ) -> Result<Opening, OrbitError> {
        crate::workspace_rebind::refuse_pending_checkout_rebind(global_root, &checkout.orbit_dir)?;
        let binding = workspace_runtime_binding(workspace, checkout)?;
        Opening::bound_read_only(
            env,
            &OrbitRuntimeRoots {
                global_root: global_root.to_path_buf(),
                shared_root: checkout.orbit_dir.clone(),
                local_root: local_root.to_path_buf(),
            },
            binding,
        )
        .map(|runtime| {
            attach_registry_context(
                runtime
                    .with_coordination_write_owner(replica_owner_for_checkout(checkout))
                    .with_workspace_explicitly_selected(true),
                global_root,
                identity,
                registry,
            )
        })
    }

    fn open_resolved_checkout_for(
        env: &Env,
        global_root: &Path,
        shared_root: &Path,
        local_root: &Path,
        binding: WorkspaceRuntimeBinding,
    ) -> Result<Opening, OrbitError> {
        crate::workspace_rebind::refuse_pending_checkout_rebind(global_root, shared_root)?;
        let identity = inspect_machine_identity(global_root)?;
        let replica_owner = replica_owner_for_binding(&binding);
        Opening::bound(
            env,
            &OrbitRuntimeRoots {
                global_root: global_root.to_path_buf(),
                shared_root: shared_root.to_path_buf(),
                local_root: local_root.to_path_buf(),
            },
            binding,
            sync_task_prefix_for_identity(&identity),
        )
        .map(|runtime| {
            attach_registry_context(
                runtime.with_coordination_write_owner(replica_owner),
                global_root,
                &identity,
                None,
            )
        })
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

/// The `Core` of a one-command process, attributed to `actor`.
fn command_core(opened: Opening, actor: ActorIdentity) -> orbit_core::Core {
    opened.with_actor(actor).into_command_core()
}
