//! `free_form` acts (operator acts §4.2): one command line the operator
//! approves, run as an unsaved script.
//!
//! The line has no manifest in the catalogue and no standing grant. Its
//! grant is the approval: one run, bound to the act's digest by the durable
//! action key of the run the approval started. The operator's press puts
//! the `host` capability on that one-run grant, so the line runs under no
//! profile, as a pasted command did. Nothing else reaches that capability:
//! [`run_script_line`] is called only by the act step, for a line this
//! module loaded from an approved request, and it checks the run's binding
//! again before it spawns. A catalogue script's standing grant
//! ([`orbit_types::workflow::activity_job::ScriptGrant`]) has no field that
//! names it.
//!
//! The raise checks what only this host can: the directory resolves, on its
//! physical path, inside a checkout or linked worktree registered here, and
//! every `env` name is in the host's global `acts.env_pass`. The step reads
//! both again, with the checkout's head, before anything is spawned.
//!
//! The shell is `/bin/sh -c <line>`, never a login shell. Its environment
//! is cleared and set to the allowlisted baseline plus the act's `env`
//! names; every `ORBIT_*` name is dropped, so the child holds no Orbit
//! authority, session or envelope. It has no stdin and no terminal. Passed
//! values are redacted from the log and the recorded line.
//!
//! A line a pre-approved `[[acts.allow]]` entry settled (operator acts
//! §5.1) never meets a shell: its words run directly, with the same
//! environment and supervision. The step reads the entry again before it
//! spawns, and runs nothing when the entry no longer releases the line.
//! A `by = "resident"` entry also runs nothing unless the stored citation
//! records that a resident raised the act.
//!
//! A line a council approved never gets the `host` capability on the
//! council's word: it runs under the script profile at the host's
//! `[acts.council_ceiling]` ([`super::council_line`]), unless the operator
//! set `acts.council_runs = "host"`.

use orbit_common::fs::git::{CheckoutGit, CurrentBranchStatus, current_branch, run_git};
use orbit_common::process::Launch;
use orbit_common::security::redaction::{
    argv_redactor, redact_all_and_home, redact_secret_values_text,
    redact_secret_values_with_redactor,
};
use orbit_common::{EnvSnapshot, env_vars};
use orbit_config::AllowBy;
use orbit_engine::{
    ScriptStepEnd, ScriptStepLine, ScriptStepOutputs, ScriptStepRan, ScriptStepRun,
};
use orbit_exec::{HostLine, HostLineEnd, HostLineRequest, ScriptRunEnd};
use orbit_registry::workspace_registry::{
    self, WorkspaceListSelection, WorkspaceValidationMode, workspace_list_rows,
};
use orbit_types::task::{ACT_COUNCIL_ACTOR, ActAllowCitation, FreeFormAct};
use orbit_types::workflow::activity_job::{
    FREE_FORM_SHELL, SCRIPT_CAPABILITY_HOST, ScriptExecutionRecord, ScriptNetwork, script_refusal,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::act::{ScriptActStart, script_act_key};
use super::council_line::{
    CouncilLine, CouncilLineRuns, council_line_runs, name_above_ceiling, run_council_line,
};
use super::step::{Refusal, refuse};
use crate::app::task::live_allowed_line;
use crate::runtime::{Base, Stored};

/// What the card says the `host` capability gives a line.
const RUNS_WITH_DETAIL: &str = "No sandbox profile: the line runs as this host's Orbit user, \
     with a cleared environment, no stdin and no terminal.";

/// A line's complete environment, and the asked names this process does
/// not hold.
struct LineEnv {
    vars: Vec<(String, String)>,
    /// The asked names that reached the line, with a value.
    passed: Vec<(String, String)>,
    unset: Vec<String>,
}

/// A directory inside a checkout or linked worktree registered on this
/// host.
struct RegisteredCwd {
    /// The physical path.
    path: PathBuf,
    /// The workspace whose checkout or worktree holds it.
    workspace: String,
}

/// One root a line's directory may sit under, with the workspace it
/// belongs to.
struct RegisteredRoot {
    root: PathBuf,
    workspace: String,
    /// The repository checkout the root belongs to, as registered.
    repo_root: PathBuf,
}

/// One checkout registered on this host: this runtime's own, then each
/// checkout binding of the host's registry.
struct RegisteredCheckout {
    repo_root: PathBuf,
    orbit_dir: PathBuf,
    workspace: String,
    /// Extra roots the binding names.
    path_overrides: Vec<PathBuf>,
}

/// The checkout of `repo_root` and its linked worktrees under `orbit_dir`,
/// each on its physical path. A worktrees directory that resolves outside
/// its `.orbit` is left out, so a planted link cannot enlarge the set.
fn checkout_roots(repo_root: &Path, orbit_dir: &Path, workspace: &str) -> Vec<RegisteredRoot> {
    let mut roots = Vec::new();
    let named = |root: PathBuf| RegisteredRoot {
        root,
        workspace: workspace.to_string(),
        repo_root: repo_root.to_path_buf(),
    };
    if let Ok(root) = repo_root.canonicalize() {
        roots.push(named(root));
    }
    if let (Ok(orbit_dir), Ok(worktrees)) = (
        orbit_dir.canonicalize(),
        orbit_dir.join("state").join("worktrees").canonicalize(),
    ) && worktrees.is_dir()
        && worktrees.starts_with(&orbit_dir)
    {
        roots.push(named(worktrees));
    }
    roots
}

/// Every checkout registered on this host: the workspace this runtime is
/// open on, then each checkout binding of the host's registry.
fn registered_checkouts(rt: &Base) -> Result<Vec<RegisteredCheckout>, orbit_common::OrbitError> {
    let paths = rt.paths();
    let mut checkouts = vec![RegisteredCheckout {
        repo_root: paths.repo_root.clone(),
        orbit_dir: paths.orbit_dir.clone(),
        workspace: rt.workspace_label(),
        path_overrides: Vec::new(),
    }];
    let registry_path = workspace_registry::registry_path_for(&rt.global_root());
    let registry = workspace_registry::load_validated_registry_from(
        &registry_path,
        WorkspaceValidationMode::ReadOnly,
    )?;
    for row in workspace_list_rows(&registry, WorkspaceListSelection::CheckoutBindings) {
        let Some(checkout) = row.checkout else {
            continue;
        };
        checkouts.push(RegisteredCheckout {
            repo_root: checkout.repo_root.clone(),
            orbit_dir: checkout.orbit_dir.clone(),
            workspace: row.workspace.name.clone(),
            path_overrides: checkout.path_overrides.clone(),
        });
    }
    Ok(checkouts)
}

/// Every checkout and linked-worktree root registered on this host.
fn registered_roots(rt: &Base) -> Vec<RegisteredRoot> {
    let mut roots = Vec::new();
    let checkouts = registered_checkouts(rt).unwrap_or_else(|error| {
        tracing::debug!(%error, "the host's workspace registry could not be read");
        vec![RegisteredCheckout {
            repo_root: rt.paths().repo_root.clone(),
            orbit_dir: rt.paths().orbit_dir.clone(),
            workspace: rt.workspace_label(),
            path_overrides: Vec::new(),
        }]
    });
    for checkout in checkouts {
        roots.extend(checkout_roots(
            &checkout.repo_root,
            &checkout.orbit_dir,
            &checkout.workspace,
        ));
        for extra in &checkout.path_overrides {
            if let Ok(root) = extra.canonicalize() {
                roots.push(RegisteredRoot {
                    root,
                    workspace: checkout.workspace.clone(),
                    repo_root: checkout.repo_root.clone(),
                });
            }
        }
    }
    roots
}

/// The `.orbit/` state directory of every checkout registered on this host
/// and of every directory enclosing `cwd`, each on its physical path: the
/// trees a sandboxed line must not see whichever workspace holds its
/// request.
pub(super) fn registered_state_trees(
    rt: &Base,
    cwd: &Path,
) -> Result<Vec<PathBuf>, orbit_common::OrbitError> {
    let mut trees = Vec::new();
    let mut add = |tree: PathBuf| {
        if let Ok(tree) = tree.canonicalize()
            && tree.is_dir()
            && !trees.contains(&tree)
        {
            trees.push(tree);
        }
    };
    for checkout in registered_checkouts(rt)? {
        add(checkout.orbit_dir);
        add(checkout.repo_root.join(".orbit"));
        for extra in &checkout.path_overrides {
            add(extra.join(".orbit"));
        }
    }
    for dir in cwd.ancestors() {
        add(dir.join(".orbit"));
    }
    Ok(trees)
}

/// `requested` on its physical path, when it is a directory inside a
/// registered checkout or linked worktree; otherwise why it is not.
fn registered_cwd(rt: &Base, requested: &str) -> Result<RegisteredCwd, String> {
    let path = Path::new(requested);
    if !path.is_absolute() {
        return Err(format!("`cwd` must be an absolute path; got '{requested}'"));
    }
    let physical = path
        .canonicalize()
        .map_err(|error| format!("`cwd` '{requested}' is not readable: {error}"))?;
    if !physical.is_dir() {
        return Err(format!("`cwd` '{requested}' is not a directory"));
    }
    // The innermost root names the workspace: a linked worktree sits inside
    // its checkout's `.orbit`.
    registered_roots(rt)
        .into_iter()
        .filter(|registered| physical.starts_with(&registered.root))
        .max_by_key(|registered| registered.root.components().count())
        .map(|registered| RegisteredCwd {
            path: physical.clone(),
            workspace: registered.workspace,
        })
        .ok_or_else(|| {
            format!(
                "`cwd` '{}' is outside every checkout and linked worktree registered on this host; a line runs only inside a registered checkout (`orbit workspace list` names them)",
                physical.display()
            )
        })
}

/// Whether the physical directory `requested` sits in this runtime's own
/// checkout or one of its linked worktrees: the innermost registered root
/// holding it is one of this workspace's, compared by path, so a checkout
/// nested inside this one belongs to its own workspace.
pub(crate) fn free_form_cwd_in_own_checkout(rt: &Base, requested: &str) -> Result<bool, String> {
    let physical = Path::new(requested)
        .canonicalize()
        .map_err(|error| format!("`cwd` '{requested}' is not readable: {error}"))?;
    let paths = rt.paths();
    let own: Vec<PathBuf> = checkout_roots(&paths.repo_root, &paths.orbit_dir, "")
        .into_iter()
        .map(|registered| registered.root)
        .collect();
    Ok(registered_roots(rt)
        .into_iter()
        .filter(|registered| physical.starts_with(&registered.root))
        .max_by_key(|registered| registered.root.components().count())
        .is_some_and(|innermost| own.contains(&innermost.root)))
}

/// The checkout the physical directory `requested` sits in, verified as a
/// checkout of the repository registered for the innermost root holding it
/// ([`CheckoutGit::verify`]); or why it could not be.
pub(crate) fn free_form_checkout_git(rt: &Base, requested: &str) -> Result<CheckoutGit, String> {
    let physical = Path::new(requested)
        .canonicalize()
        .map_err(|error| format!("`cwd` '{requested}' is not readable: {error}"))?;
    let registered = registered_roots(rt)
        .into_iter()
        .filter(|registered| physical.starts_with(&registered.root))
        .max_by_key(|registered| registered.root.components().count())
        .ok_or_else(|| {
            format!(
                "`cwd` '{}' is outside every registered checkout",
                physical.display()
            )
        })?;
    CheckoutGit::verify(&registered.repo_root, &physical)
}

/// The names the host's operator lets a line ask for: the global
/// `acts.env_pass`.
fn acts_env_pass(rt: &Base) -> Result<Vec<String>, String> {
    orbit_config::ResolvedConfig::load(
        rt.env(),
        &orbit_config::ConfigRoots::global_only(rt.global_root()),
    )
    .map(|config| config.snapshot.acts_env_pass)
    .map_err(|error| format!("the host's `acts.env_pass` could not be read: {error}"))
}

/// The first of `names` the host's `acts.env_pass` does not list.
fn env_name_not_passed(rt: &Base, names: &[String]) -> Result<Option<String>, String> {
    if names.is_empty() {
        return Ok(None);
    }
    let allowed = acts_env_pass(rt)?;
    Ok(names.iter().find(|name| !allowed.contains(name)).cloned())
}

/// Check what only this host can say of a proposed `free_form` act, and
/// return its directory on the physical path: the directory sits inside a
/// registered checkout or linked worktree, and each `env` name is in the
/// host's `acts.env_pass`.
pub(crate) fn check_free_form_act(rt: &Base, cwd: &str, env: &[String]) -> Result<String, String> {
    let cwd = registered_cwd(rt, cwd)?;
    if let Some(name) = env_name_not_passed(rt, env)? {
        return Err(format!(
            "`env` names `{name}`, which is not in this host's `acts.env_pass`; the operator lists the names a line may ask for with `orbit config set --global acts.env_pass`"
        ));
    }
    Ok(cwd.path.display().to_string())
}

/// The head commit of the checkout `cwd` sits in, when it has one.
fn head_commit(env: &EnvSnapshot, cwd: &Path) -> Option<String> {
    run_git(env, cwd, &["rev-parse", "--verify", "-q", "HEAD"])
        .ok()
        .filter(|output| output.success)
        .map(|output| output.stdout.trim().to_string())
        .filter(|head| !head.is_empty())
}

/// The OS user this process runs as, as its children see it.
fn process_user(env: &EnvSnapshot) -> Option<String> {
    line_env(env, &[])
        .vars
        .into_iter()
        .find(|(name, _)| name == env_vars::USER)
        .map(|(_, value)| value)
}

/// This host's name: the operator's `machine.name`, else the OS hostname,
/// else the machine id.
fn host_name(rt: &Base) -> Option<String> {
    let machine = orbit_config::ResolvedConfig::load(
        rt.env(),
        &orbit_config::ConfigRoots::global_only(rt.global_root()),
    )
    .ok()
    .map(|config| (config.snapshot.machine_name, config.snapshot.machine_id));
    let (name, id) = machine.unwrap_or_default();
    name.or_else(orbit_registry::machine_identity::os_hostname)
        .or(id)
}

/// The card an open request shows for `act`: the line whole, then where and
/// as whom it would run, read now. Core describes none of the line: it has
/// nothing to say about a command it did not write.
pub(crate) fn free_form_act_card(rt: &Base, act: &FreeFormAct) -> Value {
    let env = rt.env();
    let mut card = json!({
        "kind": "free_form",
        "command": act.command,
        "host": host_name(rt),
        "user": process_user(env),
        "cwd": act.cwd,
        "env": act.env,
        "timeout_seconds": act.timeout_seconds,
        "at_head": act.at_head,
        "runs_with": {
            "capability": SCRIPT_CAPABILITY_HOST,
            "shell": [FREE_FORM_SHELL, "-c"],
            "detail": RUNS_WITH_DETAIL,
        },
    });
    let Some(shown) = card.as_object_mut() else {
        return card;
    };
    match registered_cwd(rt, &act.cwd) {
        Ok(cwd) if cwd.path == Path::new(&act.cwd) => {
            shown.insert("workspace".into(), json!(cwd.workspace));
            shown.insert(
                "branch".into(),
                match current_branch(env, &cwd.path) {
                    Ok(CurrentBranchStatus::Named(branch)) => json!(branch),
                    Ok(CurrentBranchStatus::DetachedHead) => json!("(detached)"),
                    Ok(CurrentBranchStatus::NoCurrentBranch) | Err(_) => Value::Null,
                },
            );
            let head = head_commit(env, &cwd.path);
            if let Some(at_head) = &act.at_head {
                shown.insert(
                    "at_head_matches".into(),
                    json!(head.as_deref() == Some(at_head.as_str())),
                );
            }
            shown.insert("head".into(), json!(head));
        }
        Ok(cwd) => {
            shown.insert(
                "unavailable".into(),
                json!({
                    "code": script_refusal::ROOT_UNAVAILABLE,
                    "message": format!(
                        "`cwd` now resolves to {}, not the directory the act was raised for",
                        cwd.path.display()
                    ),
                }),
            );
        }
        Err(message) => {
            shown.insert(
                "unavailable".into(),
                json!({ "code": script_refusal::ROOT_UNAVAILABLE, "message": message }),
            );
        }
    }
    match env_name_not_passed(rt, &act.env) {
        Ok(None) => {}
        Ok(Some(name)) => {
            shown.insert(
                "unavailable".into(),
                json!({
                    "code": script_refusal::ACT_UNAVAILABLE,
                    "message": format!("`{name}` is no longer in this host's `acts.env_pass`"),
                }),
            );
        }
        Err(message) => {
            shown.insert(
                "unavailable".into(),
                json!({ "code": script_refusal::ACT_UNAVAILABLE, "message": message }),
            );
        }
    }
    card
}

/// Phase 2 of the approval of `request_id`, for its `free_form` act: the
/// one run to start, bound to the act by its durable action key. The step
/// reads the directory, its head and the host's `acts.env_pass` again
/// before it spawns anything.
pub(crate) fn prepare_free_form_act(
    request_id: &str,
    act: &FreeFormAct,
    via: &str,
) -> ScriptActStart {
    ScriptActStart::of(request_id, &act.digest, via)
}

/// The environment of a line that asks for `names`: the allowlisted
/// baseline and those names, from this process, and never an `ORBIT_*`
/// name, envelope included.
fn line_env(env: &EnvSnapshot, names: &[String]) -> LineEnv {
    let vars: Vec<(String, String)> =
        orbit_common::security::child_env::allowlisted_child_env(env, names, &[])
            .into_iter()
            .filter(|(name, _)| !name.starts_with("ORBIT_"))
            .collect();
    let mut passed = Vec::new();
    let mut unset = Vec::new();
    for name in names {
        match vars
            .iter()
            .find(|(key, value)| key == name && !value.is_empty())
        {
            Some(var) => passed.push(var.clone()),
            None => unset.push(name.clone()),
        }
    }
    LineEnv {
        vars,
        passed,
        unset,
    }
}

/// Run one attempt of an approved line, or refuse it before spawning
/// anything.
pub(crate) fn run_script_line(
    rt: &Stored,
    run_id: &str,
    step_id: &str,
    line: &ScriptStepLine,
    launch: Launch<'_>,
) -> ScriptStepRun {
    let mut record = ScriptExecutionRecord {
        digest: line.digest.clone(),
        platform: Some(std::env::consts::OS.to_string()),
        ..ScriptExecutionRecord::default()
    };
    match prepare_and_run(rt, run_id, step_id, line, launch, &mut record) {
        Ok(ran) => ScriptStepRun::Ran(Box::new(ran)),
        Err(refusal) => {
            tracing::warn!(
                target: "orbit.core.job_run",
                run_id,
                step_id,
                request = %line.request_id,
                code = refusal.code,
                "an approved line was refused before it ran",
            );
            ScriptStepRun::Refused {
                code: refusal.code,
                message: refusal.message,
                record: Box::new(record),
            }
        }
    }
}

fn prepare_and_run(
    rt: &Stored,
    run_id: &str,
    step_id: &str,
    line: &ScriptStepLine,
    launch: Launch<'_>,
    record: &mut ScriptExecutionRecord,
) -> Result<ScriptStepRan, Refusal> {
    let base = rt.base();
    let env = base.env();
    // Keep the command identifiable in every refusal record, including a
    // binding or env-pass refusal. Redact it before persisting the audit label.
    let composed = line_env(env, &line.env);
    let secrets: Vec<String> = composed
        .passed
        .iter()
        .map(|(_, value)| value.clone())
        .collect();
    let shown_line = redact_secret_values_with_redactor(&line.command, &secrets, argv_redactor());
    record.entry = shown_line.clone();

    // The one-run grant: this run is the one the approval started for this
    // act, or nothing runs. A catalogue script's step never gets here.
    let key = script_act_key(&line.request_id, &line.digest);
    let bound = rt
        .stores()
        .jobs()
        .automation_job_for_key(&key)
        .map_err(|error| refuse(script_refusal::ACT_UNAVAILABLE, error.to_string()))?;
    if bound.as_deref() != Some(run_id) {
        return Err(refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!(
                "run `{run_id}` was not started by the approval of decision request `{}`; nothing was run",
                line.request_id
            ),
        ));
    }
    record.granted_digest = Some(line.digest.clone());
    record.grant_id = Some(key);
    record.grantor = Some(line.grantor.clone());
    record.grant_provenance = Some("act_request".to_string());
    record.interpreter_paths = if line.allowed.is_some() {
        Vec::new()
    } else {
        vec![PathBuf::from(FREE_FORM_SHELL)]
    };
    record.cwd_mode = Some(SCRIPT_CAPABILITY_HOST.to_string());
    // No profile confines the line's network.
    record.network = ScriptNetwork::Any;

    // The approver is read from the stored resolution. A council's approval
    // is not the operator's consent to run code outside the profile.
    let ceiling = if line.grantor == ACT_COUNCIL_ACTOR {
        match council_line_runs(base)? {
            CouncilLineRuns::Host => None,
            CouncilLineRuns::Sandbox(ceiling) => Some(ceiling),
        }
    } else {
        None
    };
    if let Some(ceiling) = &ceiling {
        record.capabilities = Vec::new();
        record.cwd_mode = None;
        record.network = ceiling.network;
        if let Some(name) = name_above_ceiling(ceiling, &line.env) {
            return Err(refuse(
                script_refusal::ACT_UNAVAILABLE,
                format!(
                    "`{name}` is not in this host's `acts.council_ceiling.env_pass`, and a \
                     council-approved line is passed no other name; nothing was run"
                ),
            ));
        }
    }
    if let Some(name) = env_name_not_passed(base, &line.env)
        .map_err(|message| refuse(script_refusal::ACT_UNAVAILABLE, message))?
    {
        return Err(refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!("`{name}` is no longer in this host's `acts.env_pass`; nothing was run"),
        ));
    }
    record.env_pass = composed
        .passed
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    record.env_pass_unset = composed.unset.clone();

    let cwd = registered_cwd(base, &line.cwd).map_err(|message| {
        refuse(
            script_refusal::ROOT_UNAVAILABLE,
            format!("{message}; nothing was run"),
        )
    })?;
    if cwd.path != Path::new(&line.cwd) {
        return Err(refuse(
            script_refusal::ROOT_UNAVAILABLE,
            format!(
                "`cwd` '{}' now resolves to {}, not the directory the act was approved for; nothing was run",
                line.cwd,
                cwd.path.display()
            ),
        ));
    }
    record.cwd = Some(cwd.path.clone());
    let head = head_commit(env, &cwd.path);
    record.head = head.clone();
    if let Some(at_head) = &line.at_head
        && head.as_deref() != Some(at_head.as_str())
    {
        return Err(refuse(
            script_refusal::ACT_HEAD_MOVED,
            format!(
                "the checkout at {} is at {}, not at the act's `at_head` {at_head}; nothing was run",
                cwd.path.display(),
                head.as_deref().unwrap_or("no commit"),
            ),
        ));
    }

    if let Some(allowed) = &line.allowed {
        still_allowed(base, line, allowed)?;
    }

    let timeout = Duration::from_secs(line.timeout_seconds.max(1));
    if let Some(ceiling) = &ceiling {
        let run = run_council_line(
            base,
            ceiling,
            &CouncilLine {
                run_id,
                step_id,
                command: &line.command,
                cwd: &cwd.path,
                timeout,
                passed: &composed.passed,
                launch,
            },
            record,
        )?;
        // A refused launch has no argv; a completed sandbox run records the
        // shell that actually started.
        record.argv = vec![FREE_FORM_SHELL.to_string(), "-c".to_string(), shown_line];
        record.duration_ms = Some(u64::try_from(run.duration.as_millis()).unwrap_or(u64::MAX));
        return Ok(ScriptStepRan {
            end: match run.end {
                ScriptRunEnd::Exited(code) => ScriptStepEnd::Exited(code),
                ScriptRunEnd::Signaled(signal) => ScriptStepEnd::Signaled(signal),
                ScriptRunEnd::TimedOut => ScriptStepEnd::TimedOut,
                ScriptRunEnd::ScratchCapExceeded => ScriptStepEnd::ScratchCapExceeded,
            },
            // A line has no output: both streams are in the log.
            stdout: Vec::new(),
            stdout_over_cap: false,
            output_schema: Value::Null,
            log: redacted_log(&run.log, &secrets),
            record: record.clone(),
            outputs: ScriptStepOutputs::None,
        });
    }
    let run = orbit_exec::run_host_line(HostLineRequest {
        line: match &line.allowed {
            Some(allowed) => HostLine::Words(&allowed.words),
            None => HostLine::Shell(&line.command),
        },
        cwd: &cwd.path,
        env: &composed.vars,
        timeout,
        launch,
    })
    .map_err(|error| {
        let what = if line.allowed.is_some() {
            "the line's program"
        } else {
            "the line's shell"
        };
        refuse(
            script_refusal::LINE_START_FAILED,
            format!("{what} could not be started or supervised: {error}"),
        )
    })?;
    // These describe a process that actually started. A refused attempt
    // keeps the redacted `entry` above, but has no argv or host capability.
    record.argv = match &line.allowed {
        Some(allowed) => allowed
            .words
            .iter()
            .map(|word| redact_secret_values_with_redactor(word, &secrets, argv_redactor()))
            .collect(),
        None => vec![FREE_FORM_SHELL.to_string(), "-c".to_string(), shown_line],
    };
    record.capabilities = vec![SCRIPT_CAPABILITY_HOST.to_string()];
    record.duration_ms = Some(u64::try_from(run.duration.as_millis()).unwrap_or(u64::MAX));
    let log = redacted_log(&run.log, &secrets);
    Ok(ScriptStepRan {
        end: match run.end {
            HostLineEnd::Exited(code) => ScriptStepEnd::Exited(code),
            HostLineEnd::Signaled(signal) => ScriptStepEnd::Signaled(signal),
            HostLineEnd::TimedOut => ScriptStepEnd::TimedOut,
        },
        // A line has no output: both streams are in the log.
        stdout: Vec::new(),
        stdout_over_cap: false,
        output_schema: Value::Null,
        log,
        record: record.clone(),
        outputs: ScriptStepOutputs::None,
    })
}

/// Refuse, with nothing run, a pre-approved line whose entry no longer
/// releases it: the host's list or the checkout changed since the raise, or
/// the first entry the line matches now is another, or names other words.
/// A `by = "resident"` entry also refuses unless the citation stores that a
/// resident raised the act. Missing and false are the same stored bit, so
/// the live entry is not that evidence.
fn still_allowed(
    rt: &Base,
    line: &ScriptStepLine,
    allowed: &ActAllowCitation,
) -> Result<(), Refusal> {
    let checkout = || free_form_checkout_git(rt, &line.cwd);
    let live = live_allowed_line(rt, &line.command, &line.cwd, checkout).map_err(|why| {
        refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!(
                "`{}` no longer releases the line: {why}; nothing was run",
                allowed.entry
            ),
        )
    })?;
    if live.entry.name() != allowed.entry || live.words != allowed.words {
        return Err(refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!(
                "the line now matches `{}`, not `{}` that settled it; nothing was run",
                live.entry.name(),
                allowed.entry
            ),
        ));
    }
    // The entry's place in the list names it, so an edit in place keeps the
    // name: compare what settled the line with what the entry says now.
    if live.entry.line != allowed.pattern {
        return Err(refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!(
                "`{}` changed since it settled the line: its pattern is now `{}`; nothing was run",
                allowed.entry, live.entry.line
            ),
        ));
    }
    if live
        .entry
        .timeout_seconds
        .unwrap_or(allowed.timeout_seconds)
        != allowed.timeout_seconds
    {
        return Err(refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!(
                "`{}` changed since it settled the line: its `timeout_seconds` changed; nothing \
                 was run",
                allowed.entry
            ),
        ));
    }
    // A citation this binary writes for a non-resident omits the flag, and
    // so does one written before the flag existed. Both read false. The
    // live `by` does not say which, including when the entry was already
    // `resident` and nothing else changed.
    if live.entry.by == AllowBy::Resident && !allowed.by_resident {
        return Err(refuse(
            script_refusal::ACT_UNAVAILABLE,
            format!(
                "`{}` cannot run this line: resident origin could not be verified, and fresh \
                 settlement is required; nothing was run",
                allowed.entry
            ),
        ));
    }
    Ok(())
}

/// A line's log with every passed value and credential pattern redacted.
/// Passed values go first, so their placeholder wins over the generic
/// environment redaction of the same text.
fn redacted_log(log: &[u8], secrets: &[String]) -> Vec<u8> {
    redact_all_and_home(&redact_secret_values_text(
        &String::from_utf8_lossy(log),
        secrets,
    ))
    .into_bytes()
}
