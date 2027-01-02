use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_core::app::workspace::{self, CheckoutRegistration, WorkspacePreset};
use orbit_registry::workspace_registry;
use orbit_types::workspace::WorkspaceCheckoutRole;
use std::path::Path;

use super::WorkspaceInitArgs;
use super::WorkspaceInitResult;
use super::browser_kit::offer_browser_kit;
use super::report::{
    AppliedPresetOutcome, InitReportOptions, collect_init_report, format_workspace_init,
    workspace_init_json,
};
use crate::command::init::agent_detect::detect;
use crate::command::init::config_seed_from_detection;
use crate::command::{CommandOut, Payload};
use crate::entry::resolved::Resolved;

impl WorkspaceInitArgs {
    pub fn execute_without_runtime(
        self,
        root_override: Option<&Path>,
        env: &Env,
        resolved: &Resolved,
    ) -> CommandOut {
        let cwd = std::env::current_dir().map_err(|e| OrbitError::Io(e.to_string()))?;
        let roots =
            RegisteredRuntimeFactory::resolve_bootstrap_roots_for_cwd(env, &cwd, root_override)?;
        let orbit_dir = roots.shared_root;
        let global_root = roots.global_root;
        RegisteredRuntimeFactory::ensure_workspace_init_directory(
            env,
            &cwd,
            &orbit_dir,
            root_override,
        )?;

        // Registry path validation canonicalizes its parent before reading or
        // locking the registry. Create a fresh global root here so first-time
        // workspace initialization can reach that validation step.
        orbit_common::fs::io::create_private_dir_all(&global_root).map_err(|error| {
            OrbitError::Io(format!(
                "create global Orbit root '{}': {error}",
                global_root.display()
            ))
        })?;
        // First-run creation of the host scheduler store runs after
        // registration, so verify up front that a non-installed build would
        // not migrate an existing host store past the installed `orbit`.
        let canonical_global_root = std::fs::canonicalize(&global_root).map_err(|error| {
            OrbitError::Io(format!(
                "canonicalize global Orbit root '{}': {error}",
                global_root.display()
            ))
        })?;
        let routine_store = orbit_core::app::routine::RoutineStore {
            env,
            opener: orbit_core::app::workspace::store_opener(),
            global_root: &canonical_global_root,
        };
        routine_store.verify_installed_binary_keeps_store()?;

        let mcp = self.mcp;
        let inject_rules = self.inject_agent_rules;
        let task_id_start = self.task_id_start;
        let install_browser_kit = self.install_browser_kit;
        let non_interactive = self.non_interactive;
        if task_id_start.is_some_and(|start| start > 0)
            && workspace::first_task_id_needs_identity(&global_root)?
        {
            return Err(OrbitError::InvalidInput(
                "cannot use `--task-id-start` before this machine has an identity: the reserved \
                 IDs would use the historical 'ORB' prefix, and `orbit init --task-prefix \
                 <PREFIX>` could then no longer choose another. Run `orbit init` first."
                    .to_string(),
            ));
        }
        // The whole preset is validated against this workspace before init
        // writes anything.
        let preset = self
            .preset
            .as_deref()
            .map(WorkspacePreset::load)
            .transpose()?;
        if let Some(preset) = &preset {
            preset.validate_for_workspace(
                env,
                orbit_core::app::workspace::store_opener(),
                &global_root,
                &orbit_dir,
            )?;
        }

        let init_result =
            self.execute_at_path(&cwd, &orbit_dir, &global_root, preset.clone(), env)?;
        // First-run creation of the host scheduler store ensures `orbit doctor`
        // can open the runtime right after `workspace init`, even before
        // `orbit init` runs (matches `orbit init`).
        routine_store.ensure()?;
        let preset = preset
            .map(|preset| apply_preset_definitions(env, &global_root, &init_result, preset))
            .transpose()?;
        // Offered after registration, so a declined or failed install never
        // undoes the workspace.
        let browser_kit =
            offer_browser_kit(&init_result.root, install_browser_kit, non_interactive, env);
        let exit_code = i32::from(browser_kit.failed());
        let report = collect_init_report(
            init_result,
            &global_root,
            resolved.global_orbit_dir().ok(),
            InitReportOptions {
                task_id_start,
                mcp,
                inject_rules,
                browser_kit,
                preset,
            },
            env,
        )?;

        Ok(
            Payload::detail(workspace_init_json(&report), format_workspace_init(&report))
                .with_exit_code(exit_code)
                .into(),
        )
    }

    fn execute_at_path(
        self,
        cwd: &Path,
        orbit_dir: &Path,
        global_root: &Path,
        preset: Option<WorkspacePreset>,
        env: &Env,
    ) -> Result<WorkspaceInitResult, OrbitError> {
        // Host detection is a CLI concern: Core seeds config from the
        // families this adapter reports, never by probing PATH itself.
        let config_seed = || Some(config_seed_from_detection(&detect(env)));
        let registered = workspace::register_checkout(
            CheckoutRegistration {
                checkout: cwd,
                orbit_dir,
                global_root,
                id: None,
                name: self.name,
                retired_names: Vec::new(),
                base_branch: self.base_branch,
                ship_mode: self.ship_mode,
                role: self.role.map(WorkspaceCheckoutRole::from),
                owner: self.owner,
                force: self.force,
                preset,
                config_seed: &config_seed,
            },
            env,
        )?;
        Ok(WorkspaceInitResult {
            id: registered.id,
            name: registered.name,
            root: registered.root,
            orbit_dir: registered.orbit_dir,
            task_prefix: registered.task_prefix,
            role: registered.role,
            owner_machine_id: registered.owner_machine_id,
        })
    }
}

/// Enable the plugin-seeded definitions `preset` names through the registered
/// checkout's runtime, then record the preset as applied.
fn apply_preset_definitions(
    env: &Env,
    global_root: &Path,
    init_result: &WorkspaceInitResult,
    preset: WorkspacePreset,
) -> Result<AppliedPresetOutcome, OrbitError> {
    let mut enabled = Vec::new();
    if !preset.enable_routines.is_empty() || !preset.enable_auto_tasks.is_empty() {
        let registry = workspace_registry::load_registry_from(
            &workspace_registry::registry_path_for(global_root),
        )?;
        let checkout = registry
            .checkouts
            .iter()
            .find(|checkout| checkout.repo_root == init_result.root)
            .ok_or_else(|| {
                OrbitError::WorkspaceError(format!(
                    "workspace '{}' has no registered checkout at '{}'",
                    init_result.id,
                    init_result.root.display()
                ))
            })?;
        let workspace = workspace_registry::find_workspace_by_id(&registry, &init_result.id)
            .ok_or_else(|| {
                OrbitError::WorkspaceError(format!(
                    "workspace '{}' is not registered",
                    init_result.id
                ))
            })?;
        let core = RegisteredRuntimeFactory::open_registered_checkout_core_for(
            env,
            global_root,
            workspace,
            checkout,
        )?;
        enabled = orbit_core::app::workspace::enable_preset_definitions(&core, &preset)?;
    }
    preset.record_applied(&init_result.orbit_dir)?;
    Ok(AppliedPresetOutcome {
        name: preset.name,
        digest: preset.digest,
        enabled,
    })
}
