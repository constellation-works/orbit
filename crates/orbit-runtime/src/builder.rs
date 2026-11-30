//! `RuntimeKernel` assembly wiring stores, policy, tools, plugins, and workspace bindings; imports `context`, `plugin`, `task`, and lower workspace crates.

use orbit_common::OrbitError;
use orbit_config::ResolvedConfig;
use orbit_engine::PrConfig;
use orbit_policy::PolicyEngine;
use orbit_search::LexicalIndex;
use orbit_store::FileStore;
use orbit_store::Store;
use orbit_store::compose::{
    CoordinatedWorkspaceBackends, global_executor_def_store, global_policy_def_store,
    layered_policy_def_store, workspace_coordinated_backends, workspace_observational_backends,
    workspace_policy_def_store,
};
use orbit_store::maintenance::task_registry::{
    BindWorkspaceParams, RegisterWorkspaceParams, TaskRegistryStore, WorkspaceConfig,
    read_workspace_config_optional, task_registry_path, write_workspace_config,
};
use orbit_store::skill_store::SkillDirs;
use orbit_tools::ToolRegistry;
use orbit_tools::external::ExternalTool;
use orbit_types::policy::DEFAULT_POLICY_NAME;
use orbit_types::workspace::WorkspacePaths;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::base::actor::ActorIdentity;
use crate::base::config::{
    CrewRuntimeSettings, DeliveryRuntimeSettings, HostRuntimeSettings, OrbitRuntimeSettings,
    PathPolicySettings, WorkflowRuntimeSettings,
};
use crate::base::policy::OrbitPolicyContext;
use crate::host::OrbitExecutionAssets;
use crate::host::context::OrbitContext;
use crate::stored::stores::OrbitStores;
use crate::{HostLifetime, OrbitRuntimeRoots, WorkspaceRuntimeBinding};

/// Job-run partition used when an explicit `--root` data directory is opened
/// without a selected checkout. Never written to `config.yaml` and never
/// inserted as a `workspace_checkout_bindings` row.
///
/// Public because it is the one partition id no registry ever claims: host
/// maintenance that decides whether a task-store partition is orphaned must
/// recognize it rather than delete the tasks every `--root` write lands in
/// [ORB-12119].
///
/// A write-free read from an unregistered checkout has no partition and is
/// refused: it must not observe this shared id, which an unrelated explicit
/// `--root` data directory writes to [ORB-19676].
pub const UNBOUND_DATA_DIR_PARTITION_ID: &str = "ws_unbound-data-dir";

/// How much state a runtime may write while it is being composed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StateAccess {
    /// An ordinary command: initializes whatever state it needs.
    Write,
    /// An observation-only command admitted to its own generation. Incidental
    /// persistence is best-effort, and it never initializes a task partition
    /// only to read it.
    ReadOnly,
    /// A read-only join of a foreign generation: no operational state writes.
    /// Tool dispatch may append audit telemetry through its separate,
    /// migration-free connection without widening these state handles.
    WriteFree,
}

pub(crate) type TempDir = tempfile::TempDir;

/// Runtime builder. Global root provides activities, jobs, executors, policies,
/// config and global skills; `store` is the SQLite handle composition opened.
/// Shared root provides existing workspace state. Local root is carried for
/// per-worktree artifact phases.
pub(crate) fn build_context_from_roots(
    roots: &OrbitRuntimeRoots,
    binding: Option<&WorkspaceRuntimeBinding>,
    runtime_config: &ResolvedConfig,
    _host_lifetime: HostLifetime,
    access: StateAccess,
    task_prefix: Option<&str>,
    store: Store,
) -> Result<OrbitContext, OrbitError> {
    let env = runtime_config.execution_env.process_env();
    let global_root = roots.global_root.as_path();
    let workspace_root = roots.shared_root.as_path();
    let local_root = roots.local_root.as_path();
    let write_free = access == StateAccess::WriteFree;
    let persistence = &runtime_config.persistence;

    // The host's GitHub quota guard reserves come from the machine config; the
    // guard itself is on only in the `orbit` binary.
    orbit_tools::github_quota::configure_host_policy(
        orbit_tools::github_quota::GithubQuotaPolicy {
            agent_reserve_percent: runtime_config
                .snapshot
                .machine_github_quota_agent_reserve_percent,
            background_reserve_percent: runtime_config
                .snapshot
                .machine_github_quota_background_reserve_percent,
            refresh_interval: std::time::Duration::from_secs(u64::from(
                runtime_config
                    .snapshot
                    .machine_github_quota_refresh_interval_seconds,
            )),
        },
    );

    // Every footprint-overlap check this handle makes (reservations, claims,
    // owner admission) applies the owner's `workflow.lock_modes`.
    let footprint_lock_modes = runtime_config.snapshot.footprint_lock_modes()?;
    let store = store.with_footprint_lock_modes(footprint_lock_modes.clone());

    // workspace_root IS the .orbit dir. A cwd checkout binding is authoritative.
    // Without one, an explicit data dir must not mint parent(orbit-dir) as a
    // synthetic repository: that root is not the workspace tasks are stored in,
    // so every consumer of `repo_root` (including the context-selector guard)
    // would validate against the wrong tree. Recover the stored checkout, and
    // if none exists keep paths inside the data dir itself.
    let repo_root = repo_root_for_runtime(global_root, workspace_root, binding, write_free)?;
    let paths = WorkspacePaths::new_with_local(
        repo_root,
        workspace_root.to_path_buf(),
        local_root.to_path_buf(),
        global_root.to_path_buf(),
    );

    let coordinated = build_v2_task_backends(
        global_root,
        &paths,
        binding,
        store.clone(),
        access,
        task_prefix,
    )?;
    let task_backends = coordinated.task;
    let task_reservation_store = coordinated.reservation;
    let configured = read_workspace_config_optional(&paths.orbit_dir)?;
    let workspace_id = selected_explicit_root_workspace_id(global_root, &paths.orbit_dir, binding)
        .map(str::to_owned)
        .or_else(|| {
            configured
                .as_ref()
                .map(|config| config.workspace_id.clone())
        })
        .unwrap_or_else(|| UNBOUND_DATA_DIR_PARTITION_ID.to_string());
    let lexical_index = if write_free {
        LexicalIndex::open_read_only(&persistence.semantic_db)?
    } else {
        LexicalIndex::open(&persistence.semantic_db)?
    };
    let job_runs = crate::stored::job_runs::JobRuns::shared(store.clone(), workspace_id);

    // Executors and policies are global-only. Jobs always persist run state
    // under the workspace state directory.
    let executor_def_store = global_executor_def_store(persistence.executor_dir.clone());
    let global_policy_store = global_policy_def_store(persistence.policy_dir.clone());
    let workspace_policy_store = workspace_policy_def_store(paths.policies_dir.clone());
    let policy_def_store = layered_policy_def_store(workspace_policy_store, global_policy_store);
    let active_policy = policy_def_store
        .read()
        .policy_def()
        .get(DEFAULT_POLICY_NAME)?
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "default policy `{DEFAULT_POLICY_NAME}` was not found after seeding"
            ))
        })?;

    let skill_dirs = SkillDirs::layered(persistence.skill_dir.clone(), global_root.join("skills"));
    if !write_free && let Err(error) = skill_dirs.ensure_layout() {
        if error.is_readonly_or_access_failure() {
            tracing::warn!(
                target: "orbit.core.bootstrap",
                root = %global_root.display(),
                error = %error,
                "skipped incidental skill-catalog layout persistence"
            );
        } else {
            return Err(error);
        }
    }

    let skill_catalog = FileStore::new(skill_dirs);

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    load_external_tools(&store, &mut registry)?;
    // Plugins register after the builtins so a namespace collision is caught
    // against the real surface, and each plugin fails closed on its own.
    // The workspace `[plugin_enablement]` toggles narrow the host state for
    // this runtime only; every surface below reads the narrowed load.
    let plugin_load = crate::host::plugin::host::load_workspace_plugins(
        env,
        global_root,
        &paths.orbit_dir,
        &store,
        &mut registry,
        &runtime_config.plugins,
        &runtime_config.plugin_enablement,
    );
    for namespace in runtime_config.plugin_enablement.keys() {
        if !plugin_load
            .registered
            .iter()
            .any(|entry| &entry.name == namespace)
        {
            tracing::warn!(
                target: "orbit.core.plugin",
                plugin = %namespace,
                "[plugin_enablement] names plugin '{namespace}', which is not installed on this \
                 host; the toggle is ignored"
            );
        }
    }
    // Config admission needs the installed plugins' schemas to tell a declared
    // `plugins.<ns>.<key>` from a typo, and a `[plugins.<ns>]` section with no
    // plugin behind it is a warning, never a failed build (§3). A plugin
    // switched off in this workspace still owns its section.
    crate::host::plugin::config::publish_plugin_config_contracts(
        &plugin_load
            .registered
            .iter()
            .filter(|entry| {
                entry.status == orbit_types::plugin::PluginStatus::Active
                    || entry.disabled_by
                        == Some(orbit_types::plugin::PluginDisabledLayer::Workspace)
            })
            .filter_map(|entry| entry.loaded.as_deref())
            .collect::<Vec<_>>(),
        &runtime_config.plugins,
    );
    for diagnostic in &plugin_load.diagnostics {
        tracing::warn!(
            target: "orbit.core.plugin",
            plugin = %diagnostic.plugin,
            status = diagnostic.status.as_str(),
            "{}",
            diagnostic.message
        );
    }

    let execution_env_policy = runtime_config.execution_env.clone();
    let codex_execution_policy = runtime_config.codex_execution.clone();
    let persistence = runtime_config.persistence.clone();
    let actor = ActorIdentity::from_env(env);
    // Config owns PR settings as plain data; Core is the composition layer
    // that translates them into the execution engine's shape.
    let pr_config = PrConfig {
        task_url_template: runtime_config.pr.task_url_template.clone(),
        close_superseded: orbit_types::workflow::PR_CLOSE_ON_TERMINAL,
        delivery_authors: runtime_config.pr.delivery_authors.clone(),
        ci_infrastructure_signatures: runtime_config.pr.ci_infrastructure_signatures.clone(),
        ci_infrastructure_retry: runtime_config.pr.ci_infrastructure_retry,
        ci_handoff_steps: runtime_config.pr.ci_handoff_steps.clone(),
        conventions: runtime_config.pr.conventions.clone(),
    };
    let workflow_base_branch = runtime_config.workflow_base_branch.clone();
    let workflow_required_validation_commands = runtime_config
        .snapshot
        .workflow_required_validation_commands
        .clone();
    let workflow_distributed_completion = runtime_config
        .snapshot
        .workflow_distributed_completion
        .clone();
    // Config admitted the PATH entries and output variables; the probe,
    // PATH mode and CARGO_INCREMENTAL handling are fixed [ORB-22808].
    let validation_env = orbit_exec::ValidationEnvPolicy {
        login_shell: orbit_exec::VALIDATION_LOGIN_SHELL,
        interactive: orbit_exec::VALIDATION_INTERACTIVE_PROBE,
        path: runtime_config.snapshot.workflow_validation_env_path.clone(),
        build_output_env: runtime_config
            .snapshot
            .workflow_validation_env_build_output_env
            .clone(),
        cargo_incremental: orbit_exec::VALIDATION_CARGO_INCREMENTAL,
        path_mode: orbit_exec::VALIDATION_PATH_MODE,
    };
    let crews = runtime_config.crews.clone();
    let default_crew = runtime_config.default_crew.clone();
    let operation = runtime_config.operation.clone();
    let lease_policy = crate::base::config::lease_policy::LeasePolicy::admit(&paths.orbit_dir);

    Ok(OrbitContext::new(
        paths,
        OrbitStores::new(
            task_backends,
            lexical_index,
            task_reservation_store,
            job_runs,
            executor_def_store,
            policy_def_store,
            store,
        ),
        OrbitExecutionAssets::new(Arc::new(registry), skill_catalog, plugin_load),
        OrbitPolicyContext::new(
            PolicyEngine::from_def(&active_policy)?,
            execution_env_policy,
            codex_execution_policy,
        ),
        OrbitRuntimeSettings::new(
            HostRuntimeSettings {
                persistence,
                actor,
                machine_task_prefix: runtime_config
                    .snapshot
                    .machine()
                    .task_prefix
                    .unwrap_or_else(|| "ORB".to_string()),
                machine_labels: runtime_config.snapshot.machine_labels.clone(),
                resource_throttle: runtime_config.resource_throttle.clone(),
                auto_concurrency: runtime_config.auto_concurrency.clone(),
                worker_containment: runtime_config.snapshot.worker_containment(),
                worktree_reclaim: runtime_config.snapshot.worktree_reclaim.clone(),
                worktree_reclaim_below_free_mib: runtime_config
                    .snapshot
                    .worktree_reclaim_below_free_mib,
            },
            CrewRuntimeSettings {
                crews,
                human_crews: runtime_config.human_crews.clone(),
                default_crew,
                complexity_crews: runtime_config.complexity_crews.clone(),
                final_recovery_crews: runtime_config.snapshot.final_recovery_crews().to_vec(),
                purpose_crews: runtime_config.snapshot.purpose_crews(),
                type_complexity_crews: runtime_config.snapshot.type_complexity_crews(),
                auto_effort: runtime_config.snapshot.auto_effort(),
                provider_limit: runtime_config.snapshot.provider_limit_policy(),
            },
            WorkflowRuntimeSettings {
                workflow_base_branch,
                workflow_required_validation_commands,
                review_baseline_commands: runtime_config.snapshot.review_baseline_commands.clone(),
                validation_env,
                workflow_distributed_completion,
                task_pilot_freshness: runtime_config.snapshot.task_pilot_freshness(),
                operation,
                mid_run_steering: runtime_config.snapshot.mid_run_steering(),
                tag_instructions: runtime_config.tag_instructions.clone(),
                legacy_pilot_corpus_mapping: runtime_config.legacy_pilot_corpus_mapping.clone(),
                pilot_notes: runtime_config.pilot_notes.clone(),
                review_skip_tags: runtime_config.review_skip_tags.clone(),
                tag_label_requirements: runtime_config
                    .snapshot
                    .workflow_tag_requires_labels
                    .clone(),
                activity_timeouts: runtime_config.snapshot.workflow_activity_timeouts.clone(),
                task_types: runtime_config.snapshot.task_types().to_vec(),
                regression_layers: runtime_config.snapshot.regression_layers().to_vec(),
            },
            DeliveryRuntimeSettings {
                pr_config,
                pr_settings: runtime_config.pr.clone(),
                light_delivery_paths: runtime_config
                    .snapshot
                    .workflow_light_delivery_paths
                    .clone(),
                completion_hold: runtime_config.snapshot.completion_hold.clone(),
                decision_channel_enabled: runtime_config.snapshot.decision_channel_enabled,
                decision_channel_notice_after: runtime_config
                    .snapshot
                    .decision_channel_notice_after,
                experiments: runtime_config.snapshot.experiments(),
            },
            PathPolicySettings {
                unlocked_context_paths: crate::base::config::unlocked::UnlockedContextPaths::new(
                    &runtime_config.snapshot.workflow_unlocked_context_paths,
                )?,
                footprint_lock_modes,
                unlocked_path_validation_commands: runtime_config
                    .snapshot
                    .workflow_unlocked_path_validation_commands
                    .clone(),
                generated_paths: runtime_config.snapshot.workflow_generated_paths.clone(),
                diff_test_paths: orbit_common::fs::path_filter::PathFilter::new(
                    "workflow.test_paths",
                    &runtime_config.snapshot.workflow_test_paths,
                )?,
                diff_non_code_paths: orbit_common::fs::path_filter::PathFilter::new(
                    "workflow.non_code_paths",
                    &runtime_config.snapshot.workflow_non_code_paths,
                )?,
                diff_non_reviewable_paths: orbit_common::fs::path_filter::PathFilter::new(
                    "workflow.non_reviewable_paths",
                    &runtime_config.snapshot.workflow_non_reviewable_paths,
                )?,
                lease_policy,
            },
        ),
    ))
}

/// Resolve the task-store partition this runtime reads and writes task
/// bundles in.
///
/// The partition id is the task registry's own namespace
/// (`workspace_bindings.workspace_id`, the directory name under
/// `tasks/workspaces/`), not the workspace-registry `ws_*` id: a checkout
/// bound before `workspace init` supplied an id keeps a minted
/// `<slug>-<hash>` partition, and an unselected `--root` data directory lands
/// in [`UNBOUND_DATA_DIR_PARTITION_ID`]. An unbound write-free read from an
/// unregistered checkout is refused rather than opening the shared unbound
/// id [ORB-19676]. Only `binding.logical_workspace_id` names a
/// workspace-registry row.
fn build_v2_task_backends(
    global_root: &Path,
    paths: &WorkspacePaths,
    runtime_binding: Option<&WorkspaceRuntimeBinding>,
    store: Store,
    access: StateAccess,
    task_prefix: Option<&str>,
) -> Result<CoordinatedWorkspaceBackends, OrbitError> {
    let write_free = access == StateAccess::WriteFree;
    let registry = if write_free {
        TaskRegistryStore::open_read_only(&task_registry_path(global_root))?
    } else {
        TaskRegistryStore::open(&task_registry_path(global_root))?
    };
    // Composition hands in the machine's task prefix. Apply it on this handle
    // instead of opening the registry only to project the prefix. Read-only
    // and write-free opens do not project one: a read must not adopt a prefix,
    // and a foreign-generation join has no writable registry handle.
    if access == StateAccess::Write
        && let Some(task_prefix) = task_prefix
    {
        registry.set_task_prefix(task_prefix)?;
    }
    let config = read_workspace_config_optional(&paths.orbit_dir)?;
    // Several registered repositories may intentionally share one explicit
    // Orbit root. That root has only one compatibility config.yaml and cannot
    // represent every selected workspace. Workspace init has already created
    // each logical task-registry partition, so route directly by the selected
    // registry identity and omit a checkout-local projection that would itself
    // be shared by every repository.
    if is_explicit_data_dir(global_root, &paths.orbit_dir)
        && let Some(binding) = runtime_binding
    {
        if !write_free {
            ensure_explicit_root_task_binding(&registry, paths, binding)?;
        }
        return compose_task_backends(
            registry,
            binding.logical_workspace_id.clone(),
            store,
            access,
        );
    }
    let partition_id_hint = runtime_binding.map(|binding| binding.task_partition_id.as_str());
    // An explicit `--root` data directory is not a checkout. Binding
    // `parent(data-dir)` as `repo_root` mints a synthetic workspace (e.g.
    // `tmp-XXXXXX` for `/tmp`) that later `workspace init --force` cannot
    // reclaim. Skip that mint unless a selected checkout supplied a hint.
    if partition_id_hint.is_none() && is_explicit_data_dir(global_root, &paths.orbit_dir) {
        let partition_id = config
            .as_ref()
            .map(|config| config.workspace_id.clone())
            .unwrap_or_else(|| UNBOUND_DATA_DIR_PARTITION_ID.to_string());
        return compose_task_backends(registry, partition_id, store, access);
    }
    let configured_partition_id = config.as_ref().map(|config| config.workspace_id.as_str());
    if let (Some(hint), Some(configured)) = (partition_id_hint, configured_partition_id)
        && configured != hint
    {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace binding id '{hint}' does not match configured workspace id '{configured}'"
        )));
    }
    // A checkout whose `config.yaml` identity drifted from the registry row for
    // its orbit dir still keeps its task state under the bound id. Adopt that
    // row instead of asking `bind_workspace` for the drifted id, which fails
    // closed and takes every command in the checkout down (ORB-10985). The
    // config write below reconciles the checkout identity back onto it.
    let partition_id = match registry.find_checkout_by_orbit_dir(&paths.orbit_dir)? {
        Some(bound) => {
            if configured_partition_id.is_some_and(|configured| configured != bound.partition_id) {
                tracing::warn!(
                    target: "orbit.core.bootstrap",
                    orbit_dir = %paths.orbit_dir.display(),
                    bound_partition_id = %bound.partition_id,
                    configured_partition_id = configured_partition_id,
                    "checkout identity diverged from its task-registry binding; adopting the bound partition"
                );
            }
            Some(bound.partition_id)
        }
        None => match configured_partition_id.or(partition_id_hint) {
            Some(id) => Some(id.to_string()),
            None if write_free => None,
            None => rebind_candidate_partition_id(&registry, paths)?,
        },
    };
    if write_free {
        // Host-scoped reads open through the explicit `--root` branch above
        // and never reach this fallback. A task-scoped read from an
        // unregistered checkout has no partition and must not observe the
        // shared unbound data-dir id that an unrelated explicit `--root`
        // data directory writes to, so refuse with the registration hint
        // instead of opening it [ORB-19676].
        let Some(partition_id) = partition_id else {
            return Err(OrbitError::WorkspaceError(format!(
                "current directory is not inside a registered workspace ({}); run `orbit workspace init` first or pass `--workspace <name>` or `--root <path/to/.orbit>`",
                paths.repo_root.display()
            )));
        };
        return compose_task_backends(registry, partition_id, store, access);
    }
    let binding = registry.bind_workspace(BindWorkspaceParams {
        partition_id,
        slug: workspace_slug(&paths.repo_root),
        repo_root: paths.repo_root.clone(),
        workspace_path: paths.repo_root.clone(),
        orbit_dir: paths.orbit_dir.clone(),
        repo_fingerprint: None,
    })?;
    if !write_free
        && config
            .as_ref()
            .is_none_or(|config| config.workspace_id != binding.partition_id)
        && let Err(error) = write_workspace_config(
            &paths.orbit_dir,
            &WorkspaceConfig {
                schema_version: 1,
                workspace_id: binding.partition_id.clone(),
            },
        )
    {
        // Reads must still work from a read-only mount; the identity file is
        // reconciled the next time the checkout is writable.
        if error.is_readonly_or_access_failure() {
            tracing::warn!(
                target: "orbit.core.bootstrap",
                orbit_dir = %paths.orbit_dir.display(),
                error = %error,
                "skipped incidental workspace-identity reconciliation"
            );
        } else {
            return Err(error);
        }
    }

    compose_task_backends(registry, binding.partition_id, store, access)
}

fn compose_task_backends(
    registry: TaskRegistryStore,
    workspace_id: String,
    store: Store,
    access: StateAccess,
) -> Result<CoordinatedWorkspaceBackends, OrbitError> {
    if access == StateAccess::WriteFree {
        return workspace_observational_backends(registry, workspace_id, store);
    }
    // Opening the commit boundary initializes the partition: its directory,
    // lock file and journal marker. A read must not mint a partition, and an
    // absent one has no bundles and no pending commit to settle, so the
    // observation handle reads exactly the same (empty) state.
    let partition_dir = registry.workspace_partition_dir(&workspace_id)?;
    let partition_exists = partition_dir.try_exists()?;
    if access == StateAccess::ReadOnly && !partition_exists {
        return workspace_observational_backends(registry, workspace_id, store);
    }
    match workspace_coordinated_backends(registry.clone(), workspace_id.clone(), store.clone()) {
        Ok(backends) => Ok(backends),
        // A partition on storage this process cannot write: the
        // setup writes are incidental, and the storage itself refuses any
        // real write, naming its path. Reads stay available, as they were
        // before the boundary existed. CLI tool dispatch can open a writable
        // runtime even for a read, so an absent partition must also open as
        // empty. A real mutation still fails when it tries to write there.
        Err(error) if error.is_readonly_or_access_failure() => {
            tracing::warn!(
                target: "orbit.core.bootstrap",
                partition_dir = %partition_dir.display(),
                error = %error,
                "skipped incidental task-partition coordination setup; opening it observationally"
            );
            workspace_observational_backends(registry, workspace_id, store)
        }
        Err(error) => Err(error),
    }
}

/// Recreate the selected checkout's task-registry binding after its index was
/// lost. An explicit root has no checkout-local bootstrap path, so the
/// registry binding supplied by the workspace catalog is the authoritative
/// identity to restore.
fn ensure_explicit_root_task_binding(
    registry: &TaskRegistryStore,
    paths: &WorkspacePaths,
    binding: &WorkspaceRuntimeBinding,
) -> Result<(), OrbitError> {
    if registry
        .find_workspace_binding(&binding.logical_workspace_id)?
        .is_some()
    {
        return Ok(());
    }
    // Like `workspace init`, a follow-on workspace sharing this root restores
    // only its logical partition: the root's one orbit-dir row already belongs
    // to the first checkout restored after the registry was lost.
    if registry
        .find_checkout_by_orbit_dir(&paths.orbit_dir)?
        .is_some()
    {
        registry.register_workspace(RegisterWorkspaceParams {
            partition_id: binding.logical_workspace_id.clone(),
            slug: workspace_slug(&binding.repo_root),
            repo_fingerprint: None,
        })?;
        return Ok(());
    }

    registry.bind_workspace(BindWorkspaceParams {
        partition_id: Some(binding.logical_workspace_id.clone()),
        slug: workspace_slug(&binding.repo_root),
        repo_root: binding.repo_root.clone(),
        workspace_path: binding.repo_root.clone(),
        orbit_dir: paths.orbit_dir.clone(),
        repo_fingerprint: None,
    })?;
    Ok(())
}

fn rebind_candidate_partition_id(
    registry: &TaskRegistryStore,
    paths: &WorkspacePaths,
) -> Result<Option<String>, OrbitError> {
    let candidates =
        registry.find_rebind_candidates(&paths.repo_root, &paths.repo_root, &paths.orbit_dir)?;
    match candidates.as_slice() {
        [] => Ok(None),
        [candidate] => Ok(Some(candidate.partition_id.clone())),
        _ => Err(OrbitError::WorkspaceError(format!(
            "workspace config is missing and multiple task artifact bindings match '{}'; restore .orbit/config.yaml or choose a workspace binding",
            paths.orbit_dir.display()
        ))),
    }
}

/// Resolve `paths.repo_root` for this runtime open.
///
/// Repo-local `.orbit` directories still fall back to their parent. Explicit
/// `--root` data directories do not: `parent(data-dir)` is not a checkout.
fn repo_root_for_runtime(
    global_root: &Path,
    workspace_root: &Path,
    binding: Option<&WorkspaceRuntimeBinding>,
    write_free: bool,
) -> Result<PathBuf, OrbitError> {
    if let Some(binding) = binding {
        return Ok(binding.repo_root.clone());
    }
    if is_explicit_data_dir(global_root, workspace_root) {
        if let Some(repo_root) = stored_checkout_repo_root(global_root, workspace_root, write_free)?
        {
            return Ok(repo_root);
        }
        return Ok(workspace_root.to_path_buf());
    }
    Ok(workspace_root
        .parent()
        .unwrap_or(workspace_root)
        .to_path_buf())
}

/// Checkout `repo_root` for the workspace this explicit data dir already
/// stores tasks in (`config.yaml`), when a machine-local checkout exists.
fn stored_checkout_repo_root(
    global_root: &Path,
    workspace_root: &Path,
    write_free: bool,
) -> Result<Option<PathBuf>, OrbitError> {
    let Some(config) = read_workspace_config_optional(workspace_root)? else {
        return Ok(None);
    };
    let registry = if write_free {
        TaskRegistryStore::open_read_only(&task_registry_path(global_root))?
    } else {
        TaskRegistryStore::open(&task_registry_path(global_root))?
    };
    if let Some(checkout) = registry.find_workspace_checkout(&config.workspace_id)? {
        return Ok(Some(checkout.repo_root));
    }
    Ok(registry
        .find_checkout_by_orbit_dir(workspace_root)?
        .map(|checkout| checkout.repo_root))
}

/// A shared explicit root's compatibility config names only its first
/// workspace. The selected logical binding is authoritative there; ordinary
/// checkout roots retain their persisted partition identity.
pub(super) fn selected_explicit_root_workspace_id<'a>(
    global_root: &Path,
    orbit_dir: &Path,
    binding: Option<&'a WorkspaceRuntimeBinding>,
) -> Option<&'a str> {
    binding
        .filter(|_| is_explicit_data_dir(global_root, orbit_dir))
        .map(|binding| binding.logical_workspace_id.as_str())
}

fn is_explicit_data_dir(global_root: &Path, orbit_dir: &Path) -> bool {
    if global_root == orbit_dir {
        return true;
    }
    match (
        std::fs::canonicalize(global_root),
        std::fs::canonicalize(orbit_dir),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn workspace_slug(repo_root: &Path) -> String {
    repo_root
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("workspace")
        .to_string()
}

fn load_external_tools(store: &Store, registry: &mut ToolRegistry) -> Result<(), OrbitError> {
    let stored_tools = store.read().and_then(|snapshot| snapshot.tool().list())?;
    for tool in stored_tools {
        if !tool.builtin && tool.enabled && !registry.has(&tool.name) {
            registry.register(ExternalTool {
                name: tool.name,
                path: tool.path,
                description: tool.description,
                parameters: tool.parameters,
            });
        }
    }
    Ok(())
}
