use orbit_common::{EnvSnapshot, OrbitError};
use orbit_core::app::workspace::Opening;
use orbit_core::app::workspace::verify_workspace_layout_authority;
use orbit_registry::{MachineIdentityState, inspect_machine_identity, workspace_registry};
use orbit_runtime::context::ActorIdentity;
use orbit_runtime::{
    OrbitRuntimeRoots, WorkspaceRuntimeBinding, managed_workspace_selector_from_env,
};
use orbit_types::workspace::{Workspace, WorkspaceCheckout, WorkspaceRegistry};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::RegisteredRuntimeFactory;
use super::model::OpenAccess;
use super::resolve::workspace_runtime_binding;
#[cfg(feature = "test-support")]
use crate::registry::runtime::selection::registered_checkout_for_shared_root;
use crate::registry::runtime::selection::{
    RuntimeOpenInputs, attach_registry_context, canonical_path, checkout_root_hint,
    global_root_for, load_registry_for_selector_resolution, local_root_for_runtime_open,
    replica_owner_for_binding, replica_owner_for_checkout, retry_pipeline_worker_bootstrap,
    select_workspace_for_cwd_and_roots, sync_task_prefix_for_identity,
};

/// Admit retry attempts for fifteen seconds. An attempt already in SQLite may
/// consume its five-second busy timeout, so wall-clock bootstrap is bounded to
/// twenty seconds. The parent observer has no shorter kill deadline and keeps
/// supervising an unclaimed pending child throughout this recovery window.
const PIPELINE_WORKER_BOOTSTRAP_RETRY_DEADLINE: Duration = Duration::from_secs(15);

const PIPELINE_WORKER_BOOTSTRAP_RETRY_INTERVAL: Duration = Duration::from_millis(100);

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
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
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

    /// [`Self::initialize_read_only_with_overrides`] for a report that must not
    /// migrate (STD-01 §R31): a pending layout, task-registry or host-store
    /// migration is left in place and the open is write-free.
    pub fn initialize_report_with_overrides(
        env: &EnvSnapshot,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        actor: ActorIdentity,
    ) -> Result<orbit_core::Core, OrbitError> {
        Self::initialize_with_overrides_mode(
            env,
            root_override,
            workspace_selector,
            OpenAccess::Report,
            false,
        )
        .map(|opened| command_core(opened, actor))
    }

    /// Construct a workspace runtime for an inspection report that audits
    /// existing state without creating, migrating or repairing any of it
    /// first (`orbit doctor`, STD-01 §R31). A store that is missing fails the
    /// open, and the report names the setup step.
    pub fn initialize_observational_with_overrides(
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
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
    /// stale run is reconciled (STD-01 §R31). A store that is missing fails
    /// the open. The core is the caller's, never a
    /// server's cached writable runtime.
    pub fn open_resolved_checkout_observational_core(
        env: &EnvSnapshot,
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

    /// Open resolved roots with the registry context of their registered
    /// checkout, if any. Only downstream tests open this way.
    #[cfg(feature = "test-support")]
    pub(crate) fn open_resolved_roots(
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<Opening, OrbitError> {
        Self::open_registered_checkout_for(env, global_root, workspace, checkout)
    }

    /// Open a registered checkout for an observation command without stale-run
    /// reconciliation or other normal runtime-open writes.
    pub(crate) fn open_registered_checkout_read_only(
        env: &EnvSnapshot,
        global_root: &Path,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
    ) -> Result<Opening, OrbitError> {
        let identity = inspect_machine_identity(global_root)?;
        Self::open_registered_checkout_read_only_with_identity(
            env,
            OrbitRuntimeRoots {
                global_root: global_root.to_path_buf(),
                shared_root: checkout.orbit_dir.clone(),
                local_root: checkout.orbit_dir.clone(),
            },
            workspace,
            checkout,
            &identity,
            None,
            OpenAccess::ReadOnly,
        )
    }

    /// Open existing registered state for routine inspection with no incidental
    /// database or task-index writes. Scheduling keeps its normal writable open.
    pub(crate) fn open_registered_checkout_observational(
        env: &EnvSnapshot,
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

    /// [`Self::open_registered_checkout_for`] from a machine-identity
    /// classification the caller already read to resolve the selector
    /// [DANI-10371].
    ///
    /// `registry`, when the caller already loaded it, is the snapshot later
    /// CLI binds reuse. `None` leaves that fallback reading `workspaces.json`.
    pub(super) fn open_registered_checkout_with_identity(
        env: &EnvSnapshot,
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

    fn initialize_with_overrides_mode(
        env: &EnvSnapshot,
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
            let roots = if let Some(inputs) = host_root {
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
            // A host read without a registered checkout has no workspace pin
            // file, config or layout to answer for: it opens host state only.
            let runtime = if host_fallback && selection.is_none() {
                Opening::initialize_host_read_only(env, &global_root)
            } else if access == OpenAccess::Observational {
                Opening::initialize_observational(env, roots, binding)
            } else if access == OpenAccess::Report {
                Opening::initialize_report(env, roots, binding)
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
                OrbitRuntimeRoots {
                    global_root: global_root.clone(),
                    shared_root: selected.checkout.orbit_dir.clone(),
                    local_root,
                },
                &selected.workspace,
                &selected.checkout,
                &identity,
                Some(&registry),
                access,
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
        env: &EnvSnapshot,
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

    /// Open a registered checkout with an explicit Git-versioned `local_root`.
    ///
    /// Shared stores stay on `checkout.orbit_dir`. Callers that stand in a
    /// Git-linked worktree of this checkout pass that worktree's `.orbit` so
    /// tracked definitions (auto-task YAML) write there instead of the
    /// registered primary [ORB-12665].
    fn open_registered_checkout_with_identity_and_local_root(
        env: &EnvSnapshot,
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
        env: &EnvSnapshot,
        roots: OrbitRuntimeRoots,
        workspace: &Workspace,
        checkout: &WorkspaceCheckout,
        identity: &MachineIdentityState,
        registry: Option<&WorkspaceRegistry>,
        access: OpenAccess,
    ) -> Result<Opening, OrbitError> {
        crate::workspace_rebind::refuse_pending_checkout_rebind(
            &roots.global_root,
            &checkout.orbit_dir,
        )?;
        let binding = workspace_runtime_binding(workspace, checkout)?;
        let global_root = roots.global_root.clone();
        let opened = if access == OpenAccess::Report {
            Opening::initialize_report(env, roots, Some(binding))
        } else {
            Opening::bound_read_only(env, &roots, binding)
        };
        opened.map(|runtime| {
            attach_registry_context(
                runtime
                    .with_coordination_write_owner(replica_owner_for_checkout(checkout))
                    .with_workspace_explicitly_selected(true),
                &global_root,
                identity,
                registry,
            )
        })
    }

    fn open_resolved_checkout_for(
        env: &EnvSnapshot,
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

/// The `Core` of a one-command process, attributed to `actor`.
fn command_core(opened: Opening, actor: ActorIdentity) -> orbit_core::Core {
    opened.with_actor(actor).into_command_core()
}
