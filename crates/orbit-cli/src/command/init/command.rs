use clap::Args;
use orbit_common::OrbitError;
use orbit_common::fs::generation::{Access, GenerationGuard, ParticipantRole};
use orbit_common::{Env, env_vars};
use orbit_core::app::workspace::{
    InitOptions, allocated_task_prefix, ensure_exclusive_maintenance_root, init_global_tx,
    init_global_tx_locked, prepare_destructive_init_root,
};
use orbit_registry::{
    MachineIdentityOutcome, MachineIdentityState, NewMachineIdentity, ensure_machine_identity,
    inspect_machine_identity, os_hostname,
};
use orbit_types::identity::{validate_machine_name, validate_new_task_prefix};
use serde_json::json;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use super::collect_config_seed_for_init;
use super::human_crew::{self, HumanCrewReport};
use super::prompt_stdin;
use super::registered_workspaces::{WorkspaceSeed, seed_registered_workspaces};
use crate::command::{CommandOut, CommandOutput, Payload};
use crate::entry::resolved::Resolved;
use crate::output::common::sink;

const MAX_MACHINE_NAME_ATTEMPTS: usize = 4;

const MAX_TASK_PREFIX_ATTEMPTS: usize = 4;

#[derive(Args)]
#[command(
    about = "Set up Orbit: create its root directory (~/.orbit)",
    after_help = "On Linux, sandbox preparation failures warn and initialization continues. \
                  linux-bwrap dispatch stays blocked until `orbit doctor providers` reports \
                  the sandbox ready. Fix the cause named in the warning, then retry with \
                  `orbit init --host-prerequisites-only`.",
    after_long_help = "--force resets shipped defaults (config outside [machine], skills, \
                       activities, jobs, executors, and policies) atomically. It replaces \
                       shipped files you customized and keeps definitions you added beside \
                       them, bin/, tasks/, hosts.toml, workspaces.json, orbit.db, plugins, \
                       and [machine] identity.\n\n\
                       --wipe-all deletes all state in ~/.orbit/ via a staged swap, reads no \
                       stdin, and always requires --confirm, --machine-name, and \
                       --task-prefix.\n\n\
                       On Linux, sandbox preparation failures warn and initialization \
                       continues. linux-bwrap dispatch stays blocked until `orbit doctor \
                       providers` reports the sandbox ready. Fix the cause named in the \
                       warning, then retry with `orbit init --host-prerequisites-only`.\n\n\
                       JSON output includes `linux_sandbox.status` (`ready`, `skipped` or \
                       `not_ready`) and its reason. What each status means: installed \
                       orbit-setup skill `references/linux-sandbox.md`."
)]
pub struct InitCommand {
    /// Reset shipped defaults, edited or not; keeps added definitions and state
    #[arg(long)]
    pub force: bool,

    /// Delete all state in ~/.orbit/ and re-initialize (requires --confirm)
    #[arg(long)]
    pub wipe_all: bool,

    /// Confirm a destructive --wipe-all reset
    #[arg(long)]
    pub confirm: bool,

    /// Only prepare the Linux host; write no identity or Orbit state
    #[arg(long)]
    pub host_prerequisites_only: bool,

    /// Skip Linux sandbox setup
    #[arg(
        long,
        env = env_vars::ORBIT_SKIP_HOST_PREREQUISITES,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub skip_host_prerequisites: bool,

    /// Skip interactive prompts and never wait on stdin
    #[arg(long)]
    pub non_interactive: bool,

    /// Display name for this machine
    #[arg(long)]
    pub machine_name: Option<String>,

    /// Immutable task-id namespace for this machine (2-5 uppercase letters)
    #[arg(long, value_name = "PREFIX")]
    pub task_prefix: Option<String>,

    /// Seed the local task-id allocator so the next task id is N
    #[arg(long, value_name = "N")]
    pub task_id_start: Option<u32>,

    /// Name of your human crew, for operator work no drain or pilot picks up
    #[arg(long, value_name = "NAME")]
    pub human_name: Option<String>,
}

impl InitCommand {
    /// Prepare the Linux sandbox prerequisites unless the operator opted out.
    #[cfg(target_os = "linux")]
    fn prepare_linux_host(
        &self,
        env: &Env,
        non_interactive: bool,
    ) -> Result<LinuxSandboxReadiness, OrbitError> {
        if self.skip_host_prerequisites {
            Ok(LinuxSandboxReadiness::skipped(
                "host preparation skipped; `orbit doctor providers` reports readiness",
            ))
        } else {
            let can_prompt = !non_interactive && sink::stderr_is_terminal();
            orbit_cmd::linux_host::prepare(non_interactive, can_prompt, env).map(|reason| {
                LinuxSandboxReadiness {
                    status: LinuxSandboxStatus::Ready,
                    reason,
                }
            })
        }
    }

    pub fn execute_without_runtime(
        self,
        root_override: Option<&Path>,
        env: &Env,
        resolved: &Resolved,
        generation: &mut Option<GenerationGuard>,
    ) -> CommandOut {
        self.run(root_override, env, resolved, generation)
    }

    fn run(
        mut self,
        root_override: Option<&Path>,
        env: &Env,
        resolved: &Resolved,
        generation: &mut Option<GenerationGuard>,
    ) -> CommandOut {
        if self.host_prerequisites_only {
            if root_override.is_some()
                || self.force
                || self.wipe_all
                || self.confirm
                || self.machine_name.is_some()
                || self.task_prefix.is_some()
                || self.task_id_start.is_some()
                || self.human_name.is_some()
            {
                return Err(OrbitError::InvalidInput(
                    "--host-prerequisites-only cannot be combined with --root, --force, \
                     --wipe-all, --confirm, --machine-name, --task-prefix, --task-id-start, \
                     or --human-name"
                        .to_string(),
                ));
            }
            #[cfg(target_os = "linux")]
            let notice = format!(
                "Linux sandbox: {}",
                self.prepare_linux_host(env, self.non_interactive)?.reason
            );
            #[cfg(not(target_os = "linux"))]
            let notice = format!(
                "Linux sandbox preparation is a no-op on {}; this host has no Linux sandbox prerequisites to prepare.",
                std::env::consts::OS
            );
            eprintln!("{notice}");
            return Ok(CommandOutput::Silent);
        }
        if self.force && self.wipe_all {
            return Err(OrbitError::InvalidInput(
                "`--force` cannot be combined with `--wipe-all`. Use `--force` to reset shipped \
                 defaults while preserving operator state, or `--wipe-all --confirm` to delete \
                 all state."
                    .to_string(),
            ));
        }
        if self.confirm && !self.wipe_all {
            return Err(OrbitError::InvalidInput(
                "--confirm requires --wipe-all".to_string(),
            ));
        }
        let global_root_for_preflight = resolve_global_root(root_override, resolved)?;
        if self.wipe_all && !self.confirm {
            return Err(OrbitError::InvalidInput(
                "`--wipe-all` requires `--confirm` (permanently deletes bin/, tasks/, \
                 hosts.toml, workspaces.json, orbit.db, plugins, and [machine] identity). \
                 Use `--force` to reset shipped defaults while preserving operator state."
                    .to_string(),
            ));
        }
        let global_root_for_preflight = if self.force || self.wipe_all {
            prepare_destructive_init_root(&global_root_for_preflight)?
        } else {
            crate::entry::validate_explicit_root_for_command(env, resolved, root_override)?;
            global_root_for_preflight
        };
        let effective_root_override = if self.force || self.wipe_all {
            Some(global_root_for_preflight.as_path())
        } else {
            root_override
        };
        // `--wipe-all` never reads stdin (STD-01 R5) and requires explicit
        // `--machine-name` and `--task-prefix` upfront. `--force` never reads
        // stdin after the swap and never triggers interactive host auth.
        let wipe_non_interactive = self.non_interactive || self.wipe_all;
        let no_post_swap_stdin = self.non_interactive || self.force || self.wipe_all;
        let requested_machine_name = self.machine_name.clone();
        let requested_task_prefix = self.task_prefix.clone();
        // Reject a malformed or (non-interactively / under --wipe-all / when
        // --force would need a fresh identity) missing --machine-name/
        // --task-prefix before anything is written: skills, activities, jobs,
        // executors, and config.toml all seed ahead of the machine identity
        // [ORB-12112]. Only `--wipe-all` discards an existing identity;
        // `--force` resets shipped defaults while preserving `[machine]`.
        let needs_fresh_identity = reject_invalid_fresh_identity_inputs(
            effective_root_override,
            resolved,
            self.wipe_all,
            no_post_swap_stdin,
            self.machine_name.as_deref(),
            self.task_prefix.as_deref(),
        )?;
        human_crew::reject_unusable_human_name(
            &global_root_for_preflight.join("config.toml"),
            self.force || self.wipe_all,
            no_post_swap_stdin,
            self.human_name.as_deref(),
            env,
        )?;
        let config_seed = collect_config_seed_for_init(
            effective_root_override,
            resolved,
            self.force || self.wipe_all,
            wipe_non_interactive,
            env,
        )?;
        // Collect any missing interactive identity answers before pinning the
        // generation or seeding the root, so a closed, stalled, or invalid
        // stdin leaves an empty root untouched.
        let (machine_name, task_prefix) = if needs_fresh_identity && !no_post_swap_stdin {
            let machine_name = match self.machine_name.take() {
                Some(name) => Some(name),
                None => Some(prompt_machine_name()?),
            };
            let task_prefix = match self.task_prefix.take() {
                Some(prefix) => Some(prefix),
                None => Some(prompt_task_prefix()?),
            };
            reject_prefix_contradicting_minted_ids(
                &resolve_global_root(effective_root_override, resolved)?,
                task_prefix.as_deref(),
            )?;
            (machine_name, task_prefix)
        } else {
            (self.machine_name.take(), self.task_prefix.take())
        };
        // Hold exclusive maintenance locks over `.generation-admission.lock`
        // and `.generation.lock` across host prerequisite preparation and the
        // entire `--force` / `--wipe-all` transaction — including when the
        // root is initially absent — so concurrent participants cannot observe
        // mixed state or split lock inodes. Ordinary init joins the shared
        // generation only after every pre-write check and prompt succeeds.
        let maintenance_guard = if self.force || self.wipe_all {
            let (guard, _) = ensure_exclusive_maintenance_root(&global_root_for_preflight)?;
            Some(guard)
        } else {
            *generation = Some(crate::entry::pin_command_generation(
                env,
                resolved,
                root_override,
                Access::Write,
                ParticipantRole::Command,
                None,
            )?);
            None
        };
        // A custom root is used for isolated fixtures and does not authorize
        // changes to the machine's package/security policy. Normal init and
        // the shell installer share this preparation path. For `--force` and
        // `--wipe-all`, this runs strictly AFTER exclusive maintenance is held
        // and with forced non-interactive auth (no interactive `sudo -v`).
        #[cfg(target_os = "linux")]
        let linux_sandbox = if root_override.is_some() {
            LinuxSandboxReadiness::skipped("host preparation skipped for a custom Orbit root")
        } else {
            self.prepare_linux_host(env, no_post_swap_stdin)
                .unwrap_or_else(|error| LinuxSandboxReadiness {
                    status: LinuxSandboxStatus::NotReady,
                    reason: error.to_string(),
                })
        };
        #[cfg(target_os = "linux")]
        linux_sandbox.report();
        // Refuse before seeding defaults or swapping backups when this build is
        // not the installed `orbit` and would migrate an existing host store
        // past what it supports. `--wipe-all` replaces the store instead.
        if !self.wipe_all
            && let Ok(global_root) = std::fs::canonicalize(&global_root_for_preflight)
        {
            orbit_core::app::routine::RoutineStore {
                env,
                opener: orbit_core::app::workspace::store_opener(),
                global_root: &global_root,
            }
            .verify_installed_binary_keeps_store()?;
        }
        let init_options = InitOptions {
            force: self.force,
            wipe_all: self.wipe_all,
            refresh_defaults: true,
            config_seed: Some(config_seed),
            ..Default::default()
        };
        let (result, reset_tx) = match maintenance_guard {
            Some(guard) => {
                init_global_tx_locked(env, effective_root_override, init_options, guard)?
            }
            None => init_global_tx(env, root_override, init_options)?,
        };
        // Hold any `--force` / `--wipe-all` backup live until identity,
        // human-crew, routine-store, and optional allocator seeding succeed.
        let post_init: Result<
            (IdentityReport, HumanCrewReport, Option<InitAllocatorReport>),
            OrbitError,
        > = (|| {
            let identity = ensure_machine_identity_for_init(
                env,
                effective_root_override,
                resolved,
                no_post_swap_stdin,
                IdentityInputs {
                    machine_name,
                    task_prefix,
                    requested_name: requested_machine_name,
                    requested_prefix: requested_task_prefix,
                },
            )?;
            let human_crew = human_crew::ensure_human_crew_for_init(
                &resolve_global_root(effective_root_override, resolved)?.join("config.toml"),
                no_post_swap_stdin,
                self.human_name,
                env,
            )?;
            // First-run creation of the scheduler store belongs to init, so the
            // routine reads that follow find it (STD-01 R31). The store rejects
            // parent-relative paths, so it takes the canonical root.
            let global_root =
                std::fs::canonicalize(resolve_global_root(effective_root_override, resolved)?)?;
            orbit_core::app::routine::RoutineStore {
                env,
                opener: orbit_core::app::workspace::store_opener(),
                global_root: &global_root,
            }
            .ensure()?;
            let allocator = match self.task_id_start {
                Some(start) => {
                    let outcome = orbit_core::app::workspace::seed_task_id_start(
                        &global_root,
                        Some(&identity.task_prefix),
                        start,
                    )?;
                    Some(InitAllocatorReport {
                        next: format!("{}-{:05}", identity.task_prefix, outcome.next),
                        changed: outcome.changed,
                    })
                }
                None => None,
            };
            Ok((identity, human_crew, allocator))
        })();
        let (identity, human_crew, allocator, commit_warnings) = match post_init {
            Ok((identity, human_crew, allocator)) => {
                let commit_warnings = reset_tx
                    .map(orbit_core::app::workspace::GlobalResetTx::commit)
                    .unwrap_or_default();
                (identity, human_crew, allocator, commit_warnings)
            }
            Err(error) => {
                if let Some(tx) = reset_tx {
                    return Err(tx.rollback(format!("post-init step failed: {error}")));
                }
                return Err(error);
            }
        };
        // A release that ships a workspace routine or auto-task must reach
        // every registered workspace here, not only at the next `workspace sync`.
        let registered = seed_registered_workspaces(
            &resolve_global_root(effective_root_override, resolved)?,
            &identity.id,
        );
        let mut managed_asset_warnings = result.managed_asset_warnings;
        managed_asset_warnings.extend(commit_warnings);
        managed_asset_warnings.extend(registered.warnings);
        let paths = reported_init_paths(root_override, env);
        Ok(init_payload(
            &identity,
            &human_crew,
            InitOutput {
                skills_root: paths.skills_root,
                refreshed_skill_files: result.refreshed_skill_files,
                created_skills_symlink: result.created_skills_symlink,
                config_path: paths.config_path,
                created_config: result.created_config,
                refreshed_default_activities: result.refreshed_default_activities,
                retired_default_activities: result.retired_default_activities,
                refreshed_default_jobs: result.refreshed_default_jobs,
                retired_default_jobs: result.retired_default_jobs,
                managed_asset_warnings,
                refreshed_default_executors: result.refreshed_default_executors,
                refreshed_default_policies: result.refreshed_default_policies,
                workspace_seeds: registered.seeds,
                allocator,
                #[cfg(target_os = "linux")]
                linux_sandbox,
            },
        ))
    }
}

/// The machine identity as `orbit init` reports it.
struct IdentityReport {
    outcome: &'static str,
    name: String,
    id: String,
    task_prefix: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InitAllocatorReport {
    next: String,
    changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InitOutput {
    skills_root: &'static str,
    refreshed_skill_files: usize,
    created_skills_symlink: bool,
    config_path: &'static str,
    created_config: bool,
    refreshed_default_activities: usize,
    retired_default_activities: usize,
    refreshed_default_jobs: usize,
    retired_default_jobs: usize,
    managed_asset_warnings: Vec<String>,
    refreshed_default_executors: usize,
    refreshed_default_policies: usize,
    workspace_seeds: Vec<WorkspaceSeed>,
    allocator: Option<InitAllocatorReport>,
    #[cfg(target_os = "linux")]
    linux_sandbox: LinuxSandboxReadiness,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum LinuxSandboxStatus {
    Ready,
    Skipped,
    NotReady,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct LinuxSandboxReadiness {
    status: LinuxSandboxStatus,
    reason: String,
}

#[cfg(target_os = "linux")]
impl LinuxSandboxReadiness {
    fn skipped(reason: &str) -> Self {
        Self {
            status: LinuxSandboxStatus::Skipped,
            reason: reason.to_string(),
        }
    }

    fn report(&self) {
        if self.status == LinuxSandboxStatus::NotReady {
            eprintln!(
                "warning: Linux sandbox is not ready: {}; initialization continues. \
                 Fix the cause named in the warning, then retry \
                 `orbit init --host-prerequisites-only`. linux-bwrap dispatch stays blocked \
                 until `orbit doctor providers` reports the sandbox ready.",
                self.reason
            );
        } else {
            eprintln!("Linux sandbox: {}", self.reason);
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct ReportedInitPaths {
    skills_root: &'static str,
    config_path: &'static str,
}

/// Resolved identity values (from flags or pre-write prompts) alongside the
/// original CLI flag values used for unchanged-identity warnings.
struct IdentityInputs {
    machine_name: Option<String>,
    task_prefix: Option<String>,
    requested_name: Option<String>,
    requested_prefix: Option<String>,
}

fn resolve_global_root(
    root_override: Option<&Path>,
    resolved: &Resolved,
) -> Result<PathBuf, OrbitError> {
    match root_override {
        Some(root) => Ok(root.to_path_buf()),
        None => resolved.global_orbit_dir().map(Path::to_path_buf),
    }
}

/// Validate operator-supplied `--machine-name`/`--task-prefix` inputs for a
/// fresh machine identity. Called both before `orbit init` writes anything (so
/// a rejected or, under `--non-interactive`, missing value leaves no partial
/// root [ORB-12112]) and again inside the identity-creation closure, which
/// stays self-sufficient against a racing concurrent create. A present
/// identity only reaches this function before a forced reset, which discards it.
fn validate_fresh_identity_flags(
    non_interactive: bool,
    machine_name: Option<&str>,
    task_prefix: Option<&str>,
) -> Result<(), OrbitError> {
    match machine_name {
        Some(name) if name.trim().is_empty() => {
            return Err(OrbitError::InvalidInput(
                "machine name must not be empty".to_string(),
            ));
        }
        // Checked as `ensure_machine_identity` stores it: trimmed.
        Some(name) => validate_machine_name(name.trim())?,
        None if non_interactive => {
            return Err(OrbitError::InvalidInput(
                "a fresh machine identity requires --machine-name and --task-prefix \
                 to initialize a fresh machine non-interactively"
                    .to_string(),
            ));
        }
        _ => {}
    }
    match task_prefix {
        Some(prefix) => {
            validate_new_task_prefix(prefix)?;
        }
        None if non_interactive => {
            return Err(OrbitError::InvalidInput(
                "a fresh machine identity requires --task-prefix <PREFIX> (2-5 uppercase ASCII letters) \
                 to initialize a fresh machine non-interactively"
                    .to_string(),
            ));
        }
        None => {}
    }
    Ok(())
}

/// Reject a malformed, or under `--non-interactive` missing, `--machine-name`/
/// `--task-prefix` before `orbit init` writes anything. These flags are only
/// consulted when the machine identity is absent or `--force` will discard it.
/// An ordinary re-init preserves a present identity and ignores these flags.
fn reject_invalid_fresh_identity_inputs(
    root_override: Option<&Path>,
    resolved: &Resolved,
    force: bool,
    non_interactive: bool,
    machine_name: Option<&str>,
    task_prefix: Option<&str>,
) -> Result<bool, OrbitError> {
    let global_root = resolve_global_root(root_override, resolved)?;
    let identity = inspect_machine_identity(&global_root)?;
    if !force && !matches!(identity, MachineIdentityState::Absent) {
        return Ok(false);
    }
    validate_fresh_identity_flags(non_interactive, machine_name, task_prefix)?;
    if force {
        // The reset deletes the task registry that holds the minted ids, so
        // they cannot contradict the replacement prefix; the identity-creation
        // closure re-checks against the reseeded root.
        return Ok(true);
    }
    reject_prefix_contradicting_minted_ids(&global_root, task_prefix)?;
    Ok(true)
}

/// Refuse to create an identity whose task prefix contradicts ids this machine
/// already minted. `orbit workspace init` (or any task command) on a machine
/// with no identity allocates under the historical `ORB` prefix; an identity
/// naming another prefix would then be written and every later command would
/// fail at the allocator. Checked before anything is written.
fn reject_prefix_contradicting_minted_ids(
    global_root: &Path,
    requested_prefix: Option<&str>,
) -> Result<(), OrbitError> {
    match minted_prefix_conflict(allocated_task_prefix(global_root)?, requested_prefix) {
        Some(message) => Err(OrbitError::InvalidInput(message)),
        None => Ok(()),
    }
}

/// The refusal for a requested prefix that cannot bind to the ids already
/// minted, or `None` when it can. Adopting exactly the prefix in use is fine.
fn minted_prefix_conflict(
    allocated: Option<(String, u32)>,
    requested_prefix: Option<&str>,
) -> Option<String> {
    let (minted_prefix, minted) = allocated?;
    if requested_prefix == Some(minted_prefix.as_str()) {
        return None;
    }
    let wanted = requested_prefix
        .map(|prefix| format!(" '{prefix}'"))
        .unwrap_or_default();
    let how = if validate_new_task_prefix(&minted_prefix).is_ok() {
        format!("pass --task-prefix {minted_prefix} to adopt it")
    } else {
        format!(
            "'{minted_prefix}' is the historical default and cannot be chosen for a new \
             identity, so this store cannot be given one"
        )
    };
    Some(format!(
        "task prefix{wanted} cannot be chosen: this machine already minted {minted} task id(s) \
         under '{minted_prefix}' before `orbit init` ran (tasks created without a machine \
         identity mint under the historical default, e.g. after `orbit workspace init` alone). A task \
         prefix is fixed once ids exist, and {how}. Nothing was written. To pick a prefix, run \
         `orbit init` before creating tasks on a machine whose task store is still empty."
    ))
}

/// Create this machine's identity in the global `config.toml`. Machine name
/// and task prefix are only consulted when the identity is absent (a fresh
/// create); a present identity is preserved unchanged.
fn ensure_machine_identity_for_init(
    env: &Env,
    root_override: Option<&Path>,
    resolved: &Resolved,
    non_interactive: bool,
    inputs: IdentityInputs,
) -> Result<IdentityReport, OrbitError> {
    let IdentityInputs {
        machine_name,
        task_prefix,
        requested_name,
        requested_prefix,
    } = inputs;
    let global_root = resolve_global_root(root_override, resolved)?;
    let closure_root = global_root.clone();
    let outcome = ensure_machine_identity(env, &global_root, move || {
        validate_fresh_identity_flags(
            non_interactive,
            machine_name.as_deref(),
            task_prefix.as_deref(),
        )?;
        let machine_name = match machine_name {
            Some(name) => name,
            None => prompt_machine_name()?,
        };
        let task_prefix = match task_prefix {
            Some(prefix) => prefix,
            None => prompt_task_prefix()?,
        };
        // Also under the identity lock, after any prompt: the answer may name
        // a prefix the pre-write check could not see.
        reject_prefix_contradicting_minted_ids(&closure_root, Some(&task_prefix))?;
        Ok(NewMachineIdentity {
            name: machine_name,
            task_prefix,
        })
    })?;

    let identity = outcome.identity();
    // The identity is immutable once created, so a differing flag would
    // otherwise be dropped without a word.
    if matches!(outcome, MachineIdentityOutcome::Unchanged(_)) {
        if let Some(name) = requested_name.filter(|name| name.trim() != identity.name) {
            eprintln!(
                "warning: --machine-name '{name}' ignored: this machine is already named '{}' \
                 (change it with `orbit config set --global machine.name`)",
                identity.name
            );
        }
        if let Some(prefix) = requested_prefix.filter(|prefix| *prefix != identity.task_prefix) {
            eprintln!(
                "warning: --task-prefix '{prefix}' ignored: the task prefix '{}' was fixed when \
                 this machine was initialized and cannot change",
                identity.task_prefix
            );
        }
    }
    Ok(IdentityReport {
        outcome: match outcome {
            MachineIdentityOutcome::Created(_) => "created",
            MachineIdentityOutcome::Unchanged(_) => "unchanged",
        },
        name: identity.name.clone(),
        id: identity.id.to_string(),
        task_prefix: identity.task_prefix.to_string(),
    })
}

fn prompt_machine_name() -> Result<String, OrbitError> {
    let default = os_hostname();
    let prompt = match default.as_deref() {
        Some(name) => format!("Machine name [{name}]: "),
        None => "Machine name: ".to_string(),
    };
    let stderr = sink::stderr();
    let mut output = stderr.lock();
    collect_machine_name(&prompt, default, &mut output, |prompt, output| {
        prompt_stdin::read_trimmed_line(prompt, output).map_err(prompt_io_to_orbit)
    })
}

fn collect_machine_name<W, F>(
    prompt: &str,
    default: Option<String>,
    output: &mut W,
    mut read_answer: F,
) -> Result<String, OrbitError>
where
    W: Write,
    F: FnMut(&str, &mut W) -> Result<String, OrbitError>,
{
    for _ in 0..MAX_MACHINE_NAME_ATTEMPTS {
        let answer = read_answer(prompt, output)?;
        let name = if answer.is_empty() {
            default.clone().ok_or_else(|| {
                OrbitError::InvalidInput(
                    "no machine name entered and the OS hostname is unavailable; \
                     re-run with --machine-name"
                        .to_string(),
                )
            })?
        } else {
            answer
        };
        match validate_machine_name(&name) {
            Ok(()) => return Ok(name),
            Err(error) => {
                writeln!(output, "{error}").map_err(|error| OrbitError::Io(error.to_string()))?;
            }
        }
    }

    Err(OrbitError::InvalidInput(format!(
        "machine name remained invalid after {MAX_MACHINE_NAME_ATTEMPTS} attempts; {}",
        prompt_stdin::PROMPT_REMEDY
    )))
}

fn prompt_task_prefix() -> Result<String, OrbitError> {
    let stderr = sink::stderr();
    let mut output = stderr.lock();
    collect_task_prefix(&mut output, |prompt, output| {
        prompt_stdin::read_trimmed_line(prompt, output).map_err(prompt_io_to_orbit)
    })
}

fn collect_task_prefix<W, F>(output: &mut W, mut read_answer: F) -> Result<String, OrbitError>
where
    W: Write,
    F: FnMut(&str, &mut W) -> Result<String, OrbitError>,
{
    for _ in 0..MAX_TASK_PREFIX_ATTEMPTS {
        let answer = read_answer("Task prefix (2-5 uppercase ASCII letters): ", output)?;
        match validate_new_task_prefix(&answer) {
            Ok(prefix) => return Ok(prefix),
            Err(error) => {
                writeln!(output, "{error}").map_err(|error| OrbitError::Io(error.to_string()))?;
            }
        }
    }

    Err(OrbitError::InvalidInput(format!(
        "task prefix remained invalid after {MAX_TASK_PREFIX_ATTEMPTS} attempts; {}",
        prompt_stdin::PROMPT_REMEDY
    )))
}

fn prompt_io_to_orbit(error: io::Error) -> OrbitError {
    let error = prompt_stdin::with_remedy(error, prompt_stdin::PROMPT_REMEDY);
    match error.kind() {
        ErrorKind::UnexpectedEof | ErrorKind::TimedOut => {
            OrbitError::InvalidInput(error.to_string())
        }
        _ => OrbitError::Io(error.to_string()),
    }
}

fn init_payload(
    identity: &IdentityReport,
    human_crew: &HumanCrewReport,
    output: InitOutput,
) -> CommandOutput {
    let mut text = format!(
        "machine identity ({}): name=\"{}\", id={}, task_prefix={}\n\
         skills: root={}, refreshed={}, symlink_created={}; config: path={}, created={}; default_activities_refreshed={}, retired={}; default_jobs_refreshed={}, retired={}; default_executors_refreshed={}; default_policies_refreshed={}",
        identity.outcome,
        identity.name,
        identity.id,
        identity.task_prefix,
        output.skills_root,
        output.refreshed_skill_files,
        output.created_skills_symlink,
        output.config_path,
        output.created_config,
        output.refreshed_default_activities,
        output.retired_default_activities,
        output.refreshed_default_jobs,
        output.retired_default_jobs,
        output.refreshed_default_executors,
        output.refreshed_default_policies,
    );
    text.push_str(&format!(
        "\nhuman crew ({}): name={}",
        human_crew.outcome, human_crew.name
    ));
    if let Some(allocator) = &output.allocator {
        if allocator.changed {
            text.push_str(&format!(
                "\nid_start: allocator seeded to {}",
                allocator.next
            ));
        } else {
            text.push_str(&format!(
                "\nid_start: allocator already at {} (unchanged)",
                allocator.next
            ));
        }
    }
    for seed in &output.workspace_seeds {
        text.push_str(&format!(
            "\nworkspace {}: created={}",
            seed.workspace,
            seed.created.len()
        ));
        for path in &seed.created {
            text.push_str(&format!("\n  created {}", path.display()));
        }
    }
    for warning in &output.managed_asset_warnings {
        eprintln!("warning: {warning}");
    }
    let mut doc = json!({
        "machine": {
            "outcome": identity.outcome,
            "name": identity.name,
            "id": identity.id,
            "task_prefix": identity.task_prefix,
        },
        "human_crew": {
            "outcome": human_crew.outcome,
            "name": human_crew.name,
        },
        "skills": {
            "root": output.skills_root,
            "refreshed": output.refreshed_skill_files,
            "symlink_created": output.created_skills_symlink,
        },
        "config": {
            "path": output.config_path,
            "created": output.created_config,
        },
        "defaults": {
            "activities_refreshed": output.refreshed_default_activities,
            "activities_retired": output.retired_default_activities,
            "jobs_refreshed": output.refreshed_default_jobs,
            "jobs_retired": output.retired_default_jobs,
            "executors_refreshed": output.refreshed_default_executors,
            "policies_refreshed": output.refreshed_default_policies,
        },
        "workspaces": output.workspace_seeds.iter().map(|seed| json!({
            "workspace": seed.workspace,
            "orbit_root": seed.orbit_root,
            "created": seed.created,
        })).collect::<Vec<_>>(),
        "warnings": output.managed_asset_warnings,
    });
    if let Some(allocator) = &output.allocator {
        doc["allocator"] = json!({
            "next": allocator.next,
            "changed": allocator.changed,
        });
    }
    #[cfg(target_os = "linux")]
    {
        doc["linux_sandbox"] = json!(output.linux_sandbox);
    }
    Payload::detail(doc, text).into()
}

fn reported_init_paths(root_override: Option<&Path>, env: &Env) -> ReportedInitPaths {
    if root_override
        .is_some_and(|path| !orbit_core::app::workspace::is_global_orbit_root(env, path))
    {
        ReportedInitPaths {
            skills_root: "<custom orbit root>/skills",
            config_path: "<custom orbit root>/config.toml",
        }
    } else {
        ReportedInitPaths {
            skills_root: "~/.orbit/skills",
            config_path: "~/.orbit/config.toml",
        }
    }
}
