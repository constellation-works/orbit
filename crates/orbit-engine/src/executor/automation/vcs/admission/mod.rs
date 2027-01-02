//! Admit tasks only after checking dependency evidence against the same
//! commit the worktree will use. A refused dependency creates no checkout.

mod dependency_delivery;
mod refusal;

use orbit_common::OrbitError;
use orbit_types::identity::sha256_hex;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    BRANCH_HASH_LEN, ConventionTemplate, DeliveryRefusal, Placeholder, unsafe_branch_name_reason,
};
use serde_json::{Value, json};
use std::path::Path;

use self::dependency_delivery::{
    DependencyDeliveryMode, dependency_delivery_mode_from_input,
    ensure_dependencies_delivered_into_base,
};
use self::refusal::{input_refused, pre_admission_failure};
use super::git::{
    GitTimeoutBudget, GitTimeoutBudgetGuard, base_sync_mode_from_input, normalize_base_branch,
};
use super::worktree::WorktreeIdentity;
use super::worktree::setup::Setup;
use crate::context::{ReviewGate, RunLifecycle, RuntimeHostRunSettings, TaskAutomationUpdate};
use crate::executor::automation::input::input_string_field;

pub use dependency_delivery::{
    DependencyDeliveryEvidence, DependencyDeliveryScan, undelivered_dependency_for_admission,
};

const DEFAULT_BASE: &str = "main";

/// Prepare the checkout for a task or bundle and link the tasks to the executing job.
///
/// A failure of the run's own input before any task is admitted comes back as
/// [`OrbitError::PreAdmissionSetupFailed`]; every other failure is returned as
/// it was raised.
pub(in crate::executor::automation) fn setup_worktree<
    H: RunLifecycle + ReviewGate + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let mut admitted = false;
    prepare_and_admit(host, input, &mut admitted).map_err(|error| {
        if admitted {
            error
        } else {
            pre_admission_failure(host, input, error)
        }
    })
}

/// `admitted` is set once the first task of the run has been admitted.
fn prepare_and_admit<H: RunLifecycle + ReviewGate + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    input: &Value,
    admitted: &mut bool,
) -> Result<Value, OrbitError> {
    // The worktree's identity is derived once, here and in gc, from the same
    // rule (ORB-10427) — never re-spelled per call site.
    let identity = WorktreeIdentity::from_input(input, None).map_err(input_refused)?;
    let task_ids = &identity.task_ids;
    // `identity.run_id` names the stable checkout. Execution authority stays
    // on the admitted job when the dispatcher supplied `job_run_id`.
    let job_run_id =
        input_string_field(input, "job_run_id").unwrap_or_else(|| identity.run_id.clone());
    let base = input_string_field(input, "base")
        .or_else(|| input_string_field(input, "base_branch"))
        .unwrap_or_else(|| DEFAULT_BASE.to_string());
    let base_sync_mode = base_sync_mode_from_input(input).map_err(input_refused)?;
    let dependency_delivery_mode =
        dependency_delivery_mode_from_input(input).map_err(input_refused)?;
    // The pin below refuses the same names, among failures a retry can pass.
    normalize_base_branch(&base).map_err(input_refused)?;
    let landing_mode = match (
        input_string_field(input, "landing_mode"),
        input_string_field(input, "ship_mode"),
    ) {
        (Some(mode), _) => Some(("landing_mode", mode)),
        (None, Some(mode)) => Some(("ship_mode", mode)),
        (None, None) => None,
    };

    let _timeout_budget =
        GitTimeoutBudgetGuard::install(GitTimeoutBudget::from_input(input).map_err(input_refused)?);
    let settings = host.run_settings();
    let repo_root = Path::new(settings.repo_root()?);
    let process_env = &settings.execution.delivery;
    let setup = Setup::new(process_env, repo_root);
    let pinned = match setup.pin(&base, base_sync_mode) {
        Err(OrbitError::DeliveryRefused {
            cause,
            refusal: DeliveryRefusal::OriginUnavailable,
            message,
        }) => {
            let tasks = task_ids
                .iter()
                .map(|task_id| host.get_task(task_id))
                .collect::<Result<Vec<_>, _>>()?;
            if tasks.iter().all(|task| task.status == TaskStatus::Backlog) {
                return Err(OrbitError::DeliveryRefused {
                    cause,
                    refusal: DeliveryRefusal::OriginUnavailable,
                    message,
                });
            }

            // A task already admitted by an earlier run cannot use the
            // backlog-only hold: held delivery refusals have no generic resume
            // path. For local tasks, link this failed attempt so the ordinary
            // run finalizer can move them through failure handling. A claimed
            // leaf uses its claim settlement for the same outcome.
            for (task_id, task) in task_ids.iter().zip(&tasks) {
                if task.status == TaskStatus::InProgress && host.worker_claim().is_none() {
                    host.apply_task_automation_update(
                        task_id,
                        TaskAutomationUpdate {
                            expected_status: Some(TaskStatus::InProgress),
                            job_run_id: Some(job_run_id.clone()),
                            ..TaskAutomationUpdate::default()
                        },
                    )?;
                }
            }
            return Err(OrbitError::Execution(message));
        }
        result => result?,
    };

    // ORB-10464 (F2026-07-038): a dependency being `done` says nothing about
    // whether its commits reached this base. Verify that before anything
    // exists on disk, so a refusal leaves no worktree, no branch, and every
    // task still in its pre-run status.
    if dependency_delivery_mode == DependencyDeliveryMode::Enforce {
        match ensure_dependencies_delivered_into_base(
            host,
            process_env,
            repo_root,
            task_ids,
            &pinned.start_point,
            &pinned.sha,
        ) {
            // A backlog task waits for its dependency's commits to reach the
            // base; failing it would only re-dispatch and fail it on every
            // drain pass. A task already admitted by an earlier run keeps
            // ordinary run failure handling: a held delivery refusal has no
            // generic resume path for it.
            Err(error @ OrbitError::DependencyNotDelivered(_))
                if task_ids
                    .iter()
                    .map(|task_id| host.get_task(task_id))
                    .collect::<Result<Vec<_>, _>>()?
                    .iter()
                    .all(|task| task.status == TaskStatus::Backlog) =>
            {
                return Err(OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: DeliveryRefusal::DependencyNotDelivered,
                    message: error.to_string(),
                });
            }
            result => result?,
        }
    }

    // ORB-11373: when delivering into a local checkout, verify that the landing
    // base checkout has no tracked changes before creating the worktree or
    // admitting tasks. Untracked files are checked against the candidate at
    // merge time, once its changed paths are known.
    // An initialized dirty base (e.g. from `workspace init`) will deterministically
    // fail the final merge step, so catch it early before expensive agent runs.
    if let Some((field, mode)) = landing_mode {
        match mode.as_str() {
            "local" => setup.check_local_base(&base)?,
            "pr" => {}
            other => {
                return Err(input_refused(OrbitError::InvalidInput(format!(
                    "input.{field} must be 'local' or 'pr', got '{other}'"
                ))));
            }
        }
    }

    let branch_name = branch_name_for_tasks(
        host,
        &setup,
        &settings.pr_config.conventions.branch_name,
        &identity,
    )?;
    let checkout = setup.open(&identity, &pinned, &branch_name)?;
    let workspace_path_str = checkout.path.to_string_lossy().to_string();

    // ORB-13985: the run a single task was last linked to, read before this
    // run stamps its own id; `candidate_resume` looks there for a candidate
    // that run's failure handoff preserved. ORB-14603: a run another machine
    // executed — a claim's leaf — is named with that machine and never as a
    // local run id, which this store may hold for unrelated work.
    let (prior_job_run_id, prior_foreign_run) = match task_ids.as_slice() {
        [task_id] => prior_run(host, task_id, &job_run_id)?,
        _ => (None, None),
    };

    for task_id in task_ids {
        host.admit_task_for_workflow(task_id, "worktree_setup")?;
        *admitted = true;
        host.apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                job_run_id: Some(job_run_id.clone()),
                ..TaskAutomationUpdate::default()
            },
        )?;
    }

    let mut output = worktree_setup_output(
        &job_run_id,
        workspace_path_str,
        checkout.branch,
        pinned.start_point,
        pinned.sha,
    );
    output["prior_job_run_id"] = json!(prior_job_run_id);
    output["prior_foreign_run"] = prior_foreign_run.unwrap_or(Value::Null);
    Ok(output)
}

/// The run `task_id` was last linked to, other than `job_run_id`: its id when
/// this machine executed it, else the run and the machine that did.
fn prior_run<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    task_id: &str,
    job_run_id: &str,
) -> Result<(Option<String>, Option<Value>), OrbitError> {
    let task = host.get_task(task_id)?;
    let Some(prior) = task.job_run_id else {
        return Ok((None, None));
    };
    // An unrecorded location is a local binding, made before locations were
    // recorded or by a host without a machine identity.
    match task.job_run_machine {
        Some(bound) if host.local_machine_id().as_deref() != Some(bound.machine_id.as_str()) => {
            Ok((
                None,
                Some(json!({"run_id": prior, "machine_id": bound.machine_id})),
            ))
        }
        _ => Ok(((prior != job_run_id).then_some(prior), None)),
    }
}

fn worktree_setup_output(
    run_id: &str,
    workspace_path: String,
    head_ref: String,
    base_ref: String,
    base_sha: String,
) -> Value {
    json!({
        "job_run_id": run_id,
        "batch_id": run_id,
        "workspace_path": workspace_path,
        "head_ref": head_ref,
        // The moving name, for steps that legitimately reconcile against the
        // live base (`sync_base`, `pr_open`).
        "base_ref": base_ref,
        // ORB-10380 / ORB-11639: the immutable commit this worktree was created
        // at, and the actual HEAD of a successful setup. Steps that must reason
        // about the history this run authored consume this; a reused checkout
        // is admitted only when its HEAD already equals this id.
        "base_sha": base_sha,
    })
}

/// The run's branch. A single task's follows `branch.name_template`
/// (`<prefix>/<task>-<hash8>` by default); a bundle's is always
/// `<prefix>/bundle-<hash8>`.
fn branch_name_for_tasks<H: RunLifecycle + ?Sized>(
    host: &H,
    setup: &Setup<'_>,
    template: &ConventionTemplate,
    identity: &WorktreeIdentity,
) -> Result<String, OrbitError> {
    let branch_prefix = identity.branch_prefix.as_str();
    let task_ids = identity.task_ids.as_slice();
    if let [task_id] = task_ids {
        // A retry for the same run must address the same ref even after the
        // checkout has been removed and only its candidate branch remains.
        let run_hash = sha256_hex(identity.run_id.as_bytes());
        let run_hash = &run_hash[..BRANCH_HASH_LEN];
        let task = if template.uses_external_ref() {
            // A task's external refs may change during the run, so a branch
            // this run already named is reused rather than renamed.
            if let Some(existing) =
                setup.existing_run_branch(template, branch_prefix, task_id, run_hash)?
            {
                return Ok(existing);
            }
            Some(host.get_task(task_id)?)
        } else {
            None
        };
        let name = template.render(|placeholder| match placeholder {
            Placeholder::Prefix => branch_prefix.to_string(),
            Placeholder::TaskId => task_id.clone(),
            Placeholder::Hash => run_hash.to_string(),
            Placeholder::ExternalRef(system) => task
                .iter()
                .flat_map(|task| &task.external_refs)
                .find(|external_ref| external_ref.system.eq_ignore_ascii_case(system))
                .map(|external_ref| external_ref.id.clone())
                .unwrap_or_default(),
            _ => String::new(),
        });
        if let Some(reason) = unsafe_branch_name_reason(&name) {
            return Err(input_refused(OrbitError::InvalidInput(format!(
                "branch.name_template renders '{name}' for task {task_id}, and a branch name \
                 {reason}"
            ))));
        }
        return Ok(name);
    }

    let mut sorted_ids = task_ids.to_vec();
    sorted_ids.sort();
    let bundle_hash = sha256_hex(sorted_ids.join(","));
    Ok(format!(
        "{branch_prefix}/bundle-{}",
        &bundle_hash[..BRANCH_HASH_LEN]
    ))
}
