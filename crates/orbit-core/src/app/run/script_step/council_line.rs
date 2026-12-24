//! A `free_form` line a council approved (operator acts §5, rule 5).
//!
//! Code runs outside the script profile only on the operator's consent, and
//! a council's approval is not his. A line whose approver is the council
//! therefore runs under the script profile at the host's
//! `[acts.council_ceiling]`: its directory read-only unless a ceiling write
//! root holds it, the ceiling's write roots, the ceiling's network, and
//! only the `env` names the ceiling passes. Orbit's own state (the
//! checkout's `.orbit/`, that of every checkout registered on the host, the
//! workspace's and the global root) is masked, so the line can edit neither
//! the table that approved it nor a grant, and a write root inside that
//! state is refused. A host that cannot apply the
//! profile refuses the line with nothing run. `acts.council_runs = "host"`
//! is the operator's opt-in to run it as his own press does.

use orbit_common::env_vars;
use orbit_common::process::Launch;
use orbit_config::CouncilCeiling;
use orbit_exec::{
    ScriptRootAccess, ScriptSandboxNetwork, ScriptSandboxRequest, ScriptSandboxRun,
    ScriptSandboxSpec,
};
use orbit_types::task::CouncilRuns;
use orbit_types::workflow::activity_job::{
    FREE_FORM_SHELL, ScriptExecutionRecord, ScriptGrantLimits, script_refusal,
};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::execution::{SCRIPT_FIXED_ENV, ScriptScratch, script_launcher_env};
use super::line::registered_state_trees;
use super::step::{MACOS_STRICT_REFUSAL, Refusal, refuse, script_masked_trees};
use crate::app::run::{ScriptScopeLauncher, script_containment_is_strict, script_scope_launcher};
use crate::app::task;
use crate::runtime::Base;

/// What a council-approved line runs with on this host.
pub(super) enum CouncilLineRuns {
    /// `acts.council_runs = "host"`: as the operator's press runs it.
    Host,
    /// The script profile, at this ceiling.
    Sandbox(CouncilCeiling),
}

/// One council-approved line to run under the profile.
pub(super) struct CouncilLine<'a> {
    pub(super) run_id: &'a str,
    pub(super) step_id: &'a str,
    pub(super) command: &'a str,
    /// The line's directory, on its physical path.
    pub(super) cwd: &'a Path,
    pub(super) timeout: Duration,
    /// The asked `env` names this process holds, with their values.
    pub(super) passed: &'a [(String, String)],
    pub(super) launch: Launch<'a>,
}

/// What a council-approved line runs with, read now from the host's global
/// `[acts]` table. A table that cannot be read runs nothing.
pub(super) fn council_line_runs(rt: &Base) -> Result<CouncilLineRuns, Refusal> {
    let acts = task::host_acts(rt).map_err(|error| {
        refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!("the host's [acts] table could not be read: {error}; nothing was run"),
        )
    })?;
    Ok(match acts.council_runs {
        CouncilRuns::Host => CouncilLineRuns::Host,
        CouncilRuns::Sandbox => CouncilLineRuns::Sandbox(acts.council_ceiling),
    })
}

/// The first of `names` the ceiling does not pass to a council-approved
/// line.
pub(super) fn name_above_ceiling<'a>(
    ceiling: &CouncilCeiling,
    names: &'a [String],
) -> Option<&'a str> {
    names
        .iter()
        .find(|name| !ceiling.env_pass.contains(name))
        .map(String::as_str)
}

/// Run `line` under the script profile at `ceiling`, or refuse it before
/// anything is spawned. The caller has checked the run's binding, the
/// directory and the checkout's head.
pub(super) fn run_council_line(
    rt: &Base,
    ceiling: &CouncilCeiling,
    line: &CouncilLine<'_>,
    record: &mut ScriptExecutionRecord,
) -> Result<ScriptSandboxRun, Refusal> {
    let env = rt.env();
    let home = env.home();
    let masked = council_masked_trees(rt, line.cwd).map_err(|error| {
        refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!(
                "the host's workspace registry could not be read or validated: {error}; \
                 nothing was run"
            ),
        )
    })?;
    let write_roots = ceiling_write_roots(env, ceiling, &masked, home)?;
    let cwd_writable = write_roots.iter().any(|root| line.cwd.starts_with(root));
    record.capabilities = Vec::new();
    record.cwd_mode = Some(
        if cwd_writable {
            "write_root"
        } else {
            "read_only_root"
        }
        .to_string(),
    );
    record.network = ceiling.network;
    record.write_roots = write_roots.clone();

    if cfg!(target_os = "macos")
        && script_containment_is_strict(env, rt.settings().worker_containment())
    {
        return Err(refuse(
            script_refusal::SANDBOX_UNAVAILABLE,
            MACOS_STRICT_REFUSAL,
        ));
    }
    let profile = orbit_exec::probe_script_sandbox().map_err(|reason| {
        refuse(
            script_refusal::SANDBOX_UNAVAILABLE,
            format!(
                "a council-approved line runs only under the script profile, which this host \
                 cannot apply: {reason}; nothing was run"
            ),
        )
    })?;
    record.profile = Some(profile.to_string());
    let network = ScriptSandboxNetwork::for_grant(ceiling.network);
    orbit_exec::probe_script_sandbox_network(network).map_err(|reason| {
        refuse(
            script_refusal::SANDBOX_UNAVAILABLE,
            format!(
                "acts.council_ceiling.network is `{}`, which this host cannot give a line: \
                 {reason}; nothing was run",
                ceiling.network
            ),
        )
    })?;

    // A line has no grant: it takes the default limits, under the same host
    // ceilings as a granted script.
    let limits = ScriptGrantLimits::default();
    let ceilings = rt.settings().script_ceilings();
    let mut launcher_env = script_launcher_env(env);
    let scope = script_scope_launcher(
        env,
        line.run_id,
        line.step_id,
        rt.settings().worker_containment(),
        &limits,
        &launcher_env,
    )
    .map_err(|reason| {
        refuse(
            script_refusal::SANDBOX_UNAVAILABLE,
            format!(
                "machine.worker_containment is strict and the line's own scope is unavailable: \
                 {reason}"
            ),
        )
    })?;
    let launcher = match scope {
        ScriptScopeLauncher::Scoped { unit, argv } => {
            record.scope_unit = Some(unit);
            argv
        }
        ScriptScopeLauncher::Uncontained { reason } => {
            tracing::warn!(
                target: "orbit.core.job_run",
                run_id = line.run_id,
                step_id = line.step_id,
                reason,
                "a council-approved line runs without its own systemd scope",
            );
            launcher_env = orbit_common::security::child_env::allowlisted_child_env(env, &[], &[]);
            Vec::new()
        }
    };

    let scratch = ScriptScratch::create(rt, line.run_id, line.step_id)?;
    let mount = orbit_exec::script_scratch_path_in_sandbox(&scratch.path);
    let argv = [
        FREE_FORM_SHELL.to_string(),
        "-c".to_string(),
        line.command.to_string(),
    ];
    let run = orbit_exec::run_script_sandboxed(
        env,
        ScriptSandboxRequest {
            sandbox: ScriptSandboxSpec {
                cwd: line.cwd,
                cwd_writable,
                scratch: &scratch.path,
                readable: &[PathBuf::from(FREE_FORM_SHELL)],
                writable: &write_roots,
                masked: &masked,
                home,
                inputs: &[],
                network,
            },
            argv: &argv,
            env: &line_env_in_profile(env, &mount, line.passed),
            launcher: &launcher,
            launcher_env: &launcher_env,
            stdin: Vec::new(),
            timeout: line
                .timeout
                .min(Duration::from_secs(ceilings.timeout_max_seconds)),
            scratch_cap_bytes: limits.scratch_max_bytes.min(ceilings.scratch_max_bytes),
            launch: line.launch,
        },
    )
    .map_err(|error| {
        refuse(
            script_refusal::SANDBOX_UNAVAILABLE,
            format!("the script profile could not start the line: {error}"),
        )
    });
    scratch.remove();
    run
}

/// The trees a council-approved line at `cwd` must not see: the script
/// profile's own, and the `.orbit/` state of every checkout registered on
/// this host and of every directory enclosing `cwd`.
pub(crate) fn council_masked_trees(
    rt: &Base,
    cwd: &Path,
) -> Result<Vec<PathBuf>, orbit_common::OrbitError> {
    let mut masked = script_masked_trees(rt, cwd);
    for tree in registered_state_trees(rt, cwd)? {
        if !masked.contains(&tree) {
            masked.push(tree);
        }
    }
    Ok(masked)
}

/// The ceiling's write roots on their physical paths. A root that does not
/// resolve, that this process cannot write, or that is or lies inside
/// Orbit's own state runs nothing: no council-approved line writes the
/// global root or a workspace's `.orbit/`.
fn ceiling_write_roots(
    env: &orbit_common::EnvSnapshot,
    ceiling: &CouncilCeiling,
    masked: &[PathBuf],
    home: Option<&OsStr>,
) -> Result<Vec<PathBuf>, Refusal> {
    let mut roots = Vec::with_capacity(ceiling.write_roots.len());
    for root in &ceiling.write_roots {
        orbit_exec::probe_script_root(env, root, ScriptRootAccess::Write, home).map_err(
            |reason| {
                refuse(
                    script_refusal::ROOT_UNAVAILABLE,
                    format!("acts.council_ceiling.write_roots: {reason}; nothing was run"),
                )
            },
        )?;
        let physical = root.canonicalize().map_err(|error| {
            refuse(
                script_refusal::ROOT_UNAVAILABLE,
                format!(
                    "acts.council_ceiling.write_roots entry {} is unavailable: {error}; nothing \
                     was run",
                    root.display()
                ),
            )
        })?;
        let protected = masked.iter().find_map(|tree| {
            let tree = tree.canonicalize().unwrap_or_else(|_| tree.clone());
            physical.starts_with(&tree).then_some(tree)
        });
        if let Some(tree) = protected {
            return Err(refuse(
                script_refusal::ROOT_UNAVAILABLE,
                format!(
                    "acts.council_ceiling.write_roots entry {} is inside Orbit's own state at {}, \
                     which no council-approved line writes; nothing was run",
                    physical.display(),
                    tree.display()
                ),
            ));
        }
        roots.push(physical);
    }
    Ok(roots)
}

/// [`ceiling_write_roots`] with its refusal as the message a card shows.
#[cfg(test)]
pub(crate) fn ceiling_write_roots_or_message(
    env: &orbit_common::EnvSnapshot,
    ceiling: &CouncilCeiling,
    masked: &[PathBuf],
    home: Option<&OsStr>,
) -> Result<Vec<PathBuf>, String> {
    ceiling_write_roots(env, ceiling, masked, home).map_err(|refusal| refusal.message)
}

/// The line's complete environment inside the profile: the profile's fixed
/// names, then the passed names. A passed name never replaces a fixed one.
fn line_env_in_profile(
    env: &orbit_common::EnvSnapshot,
    mount: &Path,
    passed: &[(String, String)],
) -> Vec<(String, String)> {
    let mut vars = vec![
        (env_vars::PATH.to_string(), "/usr/bin:/bin".to_string()),
        (
            env_vars::HOME.to_string(),
            mount.join("home").display().to_string(),
        ),
        (
            env_vars::TMPDIR.to_string(),
            mount.join("tmp").display().to_string(),
        ),
        (env_vars::LANG.to_string(), "C.UTF-8".to_string()),
        (
            env_vars::TZ.to_string(),
            env.tz()
                .and_then(OsStr::to_str)
                .unwrap_or("UTC")
                .to_string(),
        ),
    ];
    vars.extend(
        passed
            .iter()
            .filter(|(name, _)| !SCRIPT_FIXED_ENV.contains(&name.as_str()))
            .cloned(),
    );
    vars
}
