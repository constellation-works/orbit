//! Required validation on the owner's own delivery path [ORB-13915].
//!
//! `workflow.required_validation_commands` is the list of commands a workspace
//! requires every delivered candidate to pass. [`candidate_validate`] runs it
//! after the candidate is synchronized onto its base and before it is
//! published or landed: an agent's report that it ran the commands is not
//! evidence; this step is. It runs each command the way `claim_validate` does
//! (see [`crate::validation`]), so a command that fails for lack of a
//! tool is the validation environment's failure rather than the candidate's
//! [ORB-13987].
//!
//! Managed PR synchronization that ends absorbed uses this same runner on
//! its final clean base before settlement, including a claimed leaf whose
//! logs are routed through its trusted owner binding.
//!
//! A failure that survives the network reruns is compared with the
//! synchronized base [ORB-14258] (see [`crate::validation`]). One the base shares
//! fails as a typed `baseline_red`: no recovery repairs it, and the failure
//! handoff (or run finalization) holds the task. One the base does not share
//! first receives one bounded isolated failing-test replay when it reports
//! a replayable selection. A pass records the flaky tests and proceeds;
//! a repeated failure fails like any other deterministic step, so a workflow can attach
//! `step_failure_recovery` to repair the candidate (for example commit a
//! formatting fix) before the one post-recovery attempt reruns every command.
//!
//! [ORB-15375] A shared failure whose failing tests all fail on the base too
//! (`BaselineCheck::known_red`) is not held: the candidate introduced none
//! of them. The step records the known-red tests in its output, its log and
//! each delivered task's history ([`KNOWN_RED_VALIDATION_EVENT`]), where
//! `pr_open` reads them for the pull request, and goes on to the next
//! command. Complete-output host coverage refusals and declared replay
//! execution counts are checked first: shared failed tests cannot waive an
//! unexecuted sandbox path [ORB-15548].
//!
//! [ORB-15287] An implementer whose affected-test gate passed with only
//! Bubblewrap deferrals hands the gate off instead of failing, and the task
//! keeps that record (see [`deferred_replays`]). The gate then runs
//! here after the required commands, outside any agent sandbox: it is judged
//! like them, a pass that still defers is the validation environment's
//! failure, and one that reports no executed tests is refused.
//!
//! [ORB-16784] A candidate whose tree differs from the last tree this run
//! passed the full list on only in `workflow.unlocked_context_paths` runs
//! `workflow.unlocked_path_validation_commands` instead, when that is set
//! (see [`validation_scope`]); every output and log names the scope.
//!
//! [ORB-34199] When the input's `base_synchronized` is true (the `sync_base`
//! rebase brought in base commits), `workflow.post_sync_check_commands` run
//! ahead of the selected validation commands (whether the full required list
//! or narrowed `workflow.unlocked_path_validation_commands`), so a rebase that
//! merges cleanly but no longer builds fails here and never reaches the push.
//!
//! [ORB-34289] A candidate that is still the `ownership_base_sha` head and was
//! not rewritten onto new base commits has nothing new to validate: the step
//! records `skipped_unchanged_candidate` and runs no command. A completion
//! re-review round that passes without a repair over an unrewritten head
//! therefore adds no build, while a rewritten one runs the post-sync checks.
//!
//! [ORB-16855] A candidate whose delivered tasks all carry `skip-validation`
//! and whose every changed path since `base_sha` matches
//! `workflow.light_delivery_paths` runs no command: the decision is
//! `skipped_light_delivery` and each task's history records why (see
//! [`crate::executor::automation::vcs::light_delivery`]). Any other changed path ignores the tag.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{ContextWideningStep, SKIP_VALIDATION_TAG, TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::handoff::HandoffArtifactRef;
use orbit_types::workflow::{BaselineRedFailures, KNOWN_RED_VALIDATION_EVENT, KnownRedValidation};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::claim::{
    NO_REQUIRED_COMMANDS_NOTE, SKIPPED_LIGHT_DELIVERY, SKIPPED_NO_REQUIRED_COMMANDS,
};
use super::{Identity, require_clean_checkout};
use crate::context::RuntimeHostRunSettings;
use crate::context::{
    HostEnvironment, Recovery, ReviewGate, RunLifecycle, TaskAutomationUpdate, ValidatedTree,
    VcsEnvironment,
};
use crate::executor::automation::input::{input_string_field, required_job_run_id};
use crate::executor::automation::vcs::candidate::replay::{deferred_replays, with_replays};
use crate::executor::automation::vcs::commit::{WideningProvenance, attribute_candidate_paths};
use crate::executor::automation::vcs::git::{git_output, git_output_paths, is_ancestor};
use crate::executor::automation::vcs::handoff::completed_task_ids_from_input;
use crate::executor::automation::vcs::light_delivery::{
    light_delivery_decision, record_light_delivery,
};
use crate::executor::automation::vcs::validation::{
    Command, Evaluation, HostEvidence, Lane, Validation, validation_decision, validation_scope,
};

/// The decision of a candidate with nothing new to validate [ORB-34289].
const SKIPPED_UNCHANGED_CANDIDATE: &str = "skipped_unchanged_candidate";

/// The checkout and base selected by an already admitted repair.
/// Only these facts and the run's task bindings enter validation.
pub(in crate::executor::automation::vcs) struct Repair<'a> {
    pub(in crate::executor::automation::vcs) workspace: &'a str,
    pub(in crate::executor::automation::vcs) branch: &'a str,
    pub(in crate::executor::automation::vcs) revision: &'a str,
    pub(in crate::executor::automation::vcs) base: &'a str,
    pub(in crate::executor::automation::vcs) base_ref: &'a str,
    /// Delivery classifies a moved pin without changing unrelated validation failures.
    pub(in crate::executor::automation::vcs) on_drift: &'a dyn Fn(String) -> OrbitError,
}

impl Repair<'_> {
    /// A repair is admissible only for the exact revision selected by the caller.
    /// Even an empty command policy must observe that head before publication.
    pub(in crate::executor::automation::vcs) fn validate<H>(
        &self,
        host: &H,
        input: &Value,
    ) -> Result<(), OrbitError>
    where
        H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
    {
        let revision = self.revision;
        let request = json!({
            "job_run_id": input["job_run_id"],
            "completed_task_ids": input["completed_task_ids"],
            "workspace_path": self.workspace,
            "base_sha": self.base,
            "base_ref": self.base_ref,
        });
        let output = validate(host, &request, Some(self))?;
        if output["tested_head"].as_str() != Some(revision)
            || output["branch"].as_str() != Some(self.branch)
            || output["base_sha"].as_str() != Some(self.base)
        {
            return Err((self.on_drift)(format!(
                "repair validation does not describe candidate {revision}; rerun validation"
            )));
        }
        Ok(())
    }
}

/// Run the workspace's required commands on the owner's committed candidate
/// and attach one captured log per command to every task the run delivers.
///
/// With `ownership_base_sha` — the implementation head a before-PR reviewer
/// commit sits on [ORB-13989] — every path the candidate changed since that
/// commit is first attributed to the delivered tasks, widening their
/// selectors with review provenance over any path none of them covers,
/// whatever the requirement list holds.
///
/// An empty requirement list runs no command; its output still names the
/// candidate's head, branch and base. Otherwise the candidate must be
/// a clean checkout of a named branch that contains the `base_sha` this run
/// synchronized onto, and must stay exactly that while the suite runs. A
/// failing command fails the step after its log — those of the commands that
/// passed before it, and the base's run of it — is attached, unless its
/// failing tests are all known red on the base [ORB-15375]: then the
/// decision is `passed_with_known_red` and `known_red` names them. A passing
/// base also permits a bounded isolated failing-test replay: tests passing it
/// are recorded in `flaky`, and delivery proceeds with the rerun evidence.
pub(in crate::executor::automation) fn candidate_validate<H>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
{
    validate(host, input, None)
}

fn validate<H>(host: &H, input: &Value, pinned: Option<&Repair<'_>>) -> Result<Value, OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
{
    let owned_paths = match input_string_field(input, "ownership_base_sha") {
        Some(ownership_base) => Some(attribute_reviewed_paths(host, input, &ownership_base)?),
        None => None,
    };
    let env = host.run_settings().execution.delivery.clone();
    if let Some(output) = unchanged_candidate(&env, input, owned_paths.as_deref())? {
        return Ok(output);
    }
    let replays = match completed_task_ids_from_input(input) {
        Some(task_ids) => deferred_replays(host, &task_ids)?,
        None => Vec::new(),
    };
    let required_commands = with_replays(host.required_validation_commands(), &replays);
    let commands = with_post_sync_checks(host, input, required_commands.clone());
    if commands.is_empty() {
        // [ORB-17140] Optional reuse evidence: with nothing to run, the
        // effective policy is all an unchanged completion retry can bind.
        let completion_policy = required_job_run_id(input, "candidate_validate")
            .ok()
            .zip(completed_task_ids_from_input(input))
            .and_then(|(run_id, task_ids)| {
                host.completion_policy_digest(run_id, &task_ids)
                    .ok()
                    .flatten()
            });
        let mut output = json!({
            "phase": "validate",
            "decision": SKIPPED_NO_REQUIRED_COMMANDS,
            "note": NO_REQUIRED_COMMANDS_NOTE,
            "commands": [],
            "validation": [],
            "completion_policy": completion_policy,
        });
        if let Some(owned_paths) = owned_paths {
            output["owned_paths"] = json!(owned_paths);
        }
        if let Some(repair) = pinned {
            let (branch, head) = checked_checkout(
                host,
                std::path::Path::new(repair.workspace),
                Some(repair.base),
                pinned,
            )?;
            output["tested_head"] = json!(head);
            output["branch"] = json!(branch);
            output["base_sha"] = json!(repair.base);
        } else {
            observe_unvalidated_candidate(&env, input, &mut output)?;
        }
        return Ok(output);
    }
    let run_id = required_job_run_id(input, "candidate_validate")?.to_string();
    let task_ids = completed_task_ids_from_input(input).ok_or_else(|| {
        OrbitError::InvalidInput(
            "candidate_validate requires the run's completed_task_ids to attach its logs to"
                .to_string(),
        )
    })?;
    let workspace_path = input_string_field(input, "workspace_path")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| OrbitError::InvalidInput("workspace_path is required".to_string()))?;

    let base_sha = input_string_field(input, "base_sha");
    let (branch, candidate) = checked_checkout(host, &workspace_path, base_sha.as_deref(), pinned)?;
    if let Some(base_sha) = base_sha.as_deref()
        && let Some(decision) = light_delivery_decision(
            host,
            &workspace_path,
            base_sha,
            &candidate,
            &task_ids,
            SKIP_VALIDATION_TAG,
        )?
    {
        record_light_delivery(host, &task_ids, &decision)?;
        if decision.applies() {
            let mut output = json!({
                "phase": "validate",
                "base_sha": base_sha,
                "decision": SKIPPED_LIGHT_DELIVERY,
                "note": decision.note(),
                "commands": [],
                "validation": [],
                "branch": branch,
                "tested_head": candidate,
            });
            if let Some(owned_paths) = owned_paths {
                output["owned_paths"] = json!(owned_paths);
            }
            return Ok(output);
        }
    }
    let tree = git_output(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &["rev-parse", "--verify", &format!("{candidate}^{{tree}}")],
    )?;
    let scope = validation_scope(
        host,
        &workspace_path,
        &run_id,
        &task_ids,
        required_commands.clone(),
        &tree,
    );
    let commands = with_post_sync_checks(host, input, scope.commands.clone());

    // Capturing optional reuse evidence must not change ordinary validation.
    let completion_policy = host
        .completion_policy_digest(&run_id, &task_ids)
        .ok()
        .flatten();
    let mut logs = Vec::new();
    let mut passed = Vec::new();
    let mut known_red = Vec::new();
    let mut flaky = Vec::new();
    let evidence = HostEvidence::new(host);
    let validation = Validation::new(Command::bind(host), &evidence, &workspace_path, &candidate);
    let mut validation_env = Value::Null;
    for (index, command) in commands.iter().enumerate() {
        let run = validation.execute(command)?;
        validation_env = run.environment_record();
        let log_path = format!("validation/{run_id}/{index}.json");
        let baseline_path = format!("validation/{run_id}/{index}.baseline.json");
        let rerun_path = format!("validation/{run_id}/{index}.rerun.json");
        let replay = replays.contains(&run.command);
        let lane = Lane {
            validation: &validation,
            base_sha: base_sha.as_deref(),
            run_id: &run_id,
            replay,
            candidate_log: &log_path,
            baseline_log: &baseline_path,
            rerun_log: &rerun_path,
        };
        let judged = Evaluation::judge(&lane, &run)?;
        let known = judged.known_red.as_ref().map(|known| KnownRedValidation {
            command: run.command.clone(),
            base_sha: known.base_sha.clone(),
            tested_head: candidate.clone(),
            run_id: run_id.clone(),
            failures: BaselineRedFailures::new(known.failures.iter().cloned(), ""),
        });
        let candidate_rerun = if let Some(rerun) = judged.rerun_record(&lane) {
            logs.push((
                rerun_path.clone(),
                serde_json::to_vec(&rerun).map_err(|error| {
                    OrbitError::Execution(format!("encode candidate rerun: {error}"))
                })?,
            ));
            Some(&rerun_path)
        } else {
            None
        };
        let content = serde_json::to_vec(&judged.failure_log(
            &lane,
            &run,
            json!({
                "task_ids": task_ids,
                "branch": branch,
                "known_red": known.as_ref().map(|known| &known.failures),
                "candidate_rerun": candidate_rerun,
                "deferred_notice": run.deferred_notice,
                "deferred_sandbox_replay": replay,
                "missing_tool": run.missing_tool_name(),
                "baseline_comparison_ms": judged.baseline_comparison_ms,
                "candidate_rerun_ms": judged.candidate_rerun_ms,
                "validation_scope": scope.record,
            }),
        ))
        .map_err(|error| OrbitError::Execution(format!("encode validation log: {error}")))?;
        logs.push((log_path.clone(), content));
        if let Some(check) = judged.baseline_record(&lane) {
            let content = serde_json::to_vec(&check).map_err(|error| {
                OrbitError::Execution(format!("encode baseline validation log: {error}"))
            })?;
            logs.push((baseline_path.clone(), content));
        }
        // The failing log is the evidence a recovery agent or reader
        // repairs from, so it is attached before the step fails.
        if judged.failed(&run) {
            attach_logs(&validation, host, &task_ids, &run_id, &logs)?;
            return Err(judged.into_failure(&lane, &run, || {
                Ok(input_string_field(input, "base_ref").unwrap_or_default())
            }));
        }
        if let Some(recovered) = judged.flaky() {
            require_clean_checkout(host, &workspace_path, &branch, &candidate, "the candidate")?;
            attach_logs(&validation, host, &task_ids, &run_id, &logs)?;
            for task_id in &task_ids {
                host.record_flaky_validation(task_id, recovered)?;
            }
            flaky.push(recovered.clone());
            passed.push(run.command);
            continue;
        }
        if let Some(known) = known {
            record_known_red(host, &task_ids, &known)?;
            require_clean_checkout(host, &workspace_path, &branch, &candidate, "the candidate")?;
            known_red.push(known);
            continue;
        }
        require_clean_checkout(host, &workspace_path, &branch, &candidate, "the candidate")?;
        passed.push(run.command);
    }

    // A policy or mandate changed while commands ran cannot confer reusable evidence.
    let completion_policy = completion_policy.filter(|before| {
        host.completion_policy_digest(&run_id, &task_ids)
            .ok()
            .flatten()
            .as_ref()
            == Some(before)
    });
    let references = attach_logs(&validation, host, &task_ids, &run_id, &logs)?;
    let summary = Identity::new(&candidate, base_sha.as_deref(), &run_id, &task_ids).judged(
        validation_decision(!known_red.is_empty(), !flaky.is_empty()),
    );
    if scope.full && !required_commands.is_empty() {
        // Optional evidence: a host that cannot keep it validates later
        // candidates of this run in full.
        if let Err(error) = host.record_validated_tree(&ValidatedTree {
            run_id: summary.run_id().to_owned(),
            task_ids: summary.tasks().to_vec(),
            workspace_path: workspace_path.to_string_lossy().into_owned(),
            head: summary.revision().to_owned(),
            tree: tree.clone(),
            base_sha: base_sha.clone(),
            commands: required_commands,
        }) {
            tracing::warn!(
                target: "orbit.engine.validation",
                run_id = %run_id,
                %error,
                "could not record the validated tree; later candidates of this run validate in full"
            );
        }
    }
    let mut output = json!({
        "phase": "validate",
        "base_sha": summary.base(),
        "completion_policy": completion_policy,
        "decision": summary.decision(),
        "commands": passed,
        "known_red": known_red,
        "flaky": flaky,
        "branch": branch,
        "tested_head": summary.revision(),
        "tested_tree": tree,
        "validation": serde_json::to_value(&references)
            .map_err(|error| OrbitError::Execution(error.to_string()))?,
        "validation_env": validation_env,
        "validation_scope": scope.record,
    });
    if let Some(owned_paths) = owned_paths {
        output["owned_paths"] = json!(owned_paths);
    }
    Ok(output)
}

/// Check the pin before a command can run or produce reusable evidence.
/// Repairs also require this proof when there is no command to run.
fn checked_checkout(
    host: &(impl HostEnvironment + ?Sized),
    workspace_path: &std::path::Path,
    base_sha: Option<&str>,
    pinned: Option<&Repair<'_>>,
) -> Result<(String, String), OrbitError> {
    let env = &host.run_settings().execution.delivery;
    let branch = git_output(env, workspace_path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    if branch.trim().is_empty() || branch == "HEAD" {
        return Err(OrbitError::PolicyDenied(
            "required validation runs on a named candidate branch; this checkout has a \
             detached HEAD"
                .to_string(),
        ));
    }
    let candidate = git_output(env, workspace_path, &["rev-parse", "HEAD"])?;
    if let Some(expected) = pinned
        && (candidate != expected.revision || branch != expected.branch)
    {
        return Err((expected.on_drift)(format!(
            "repair candidate moved from {} at {} to {branch} at {candidate}; rerun validation",
            expected.branch, expected.revision
        )));
    }
    if let Some(base_sha) = base_sha
        && !is_ancestor(env, workspace_path, base_sha, &candidate)?
    {
        return Err(OrbitError::PolicyDenied(format!(
            "candidate '{candidate}' does not descend from synchronized base '{base_sha}'"
        )));
    }
    require_clean_checkout(host, workspace_path, &branch, &candidate, "the candidate")?;
    Ok((branch, candidate))
}

/// [ORB-35393] Record the head, named branch and base a run of no command
/// skipped, so a later reader can bind the skip to the candidate it
/// published. The decision still says no command ran: `tested_head` names the
/// observed candidate, never a check. A detached HEAD records no branch, so a
/// reader that needs one refuses.
fn observe_unvalidated_candidate(
    env: &dyn VcsEnvironment,
    input: &Value,
    output: &mut Value,
) -> Result<(), OrbitError> {
    let Some(workspace_path) = input_string_field(input, "workspace_path") else {
        return Ok(());
    };
    let workspace_path = std::path::Path::new(&workspace_path);
    let head = git_output(env, workspace_path, &["rev-parse", "HEAD"])?;
    let branch = git_output(env, workspace_path, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    output["tested_head"] = json!(head);
    if !branch.trim().is_empty() && branch != "HEAD" {
        output["branch"] = json!(branch);
    }
    if let Some(base_sha) = input_string_field(input, "base_sha") {
        output["base_sha"] = json!(base_sha);
    }
    Ok(())
}

/// The no-op output for a candidate that is the `ownership_base_sha` head and
/// was not rewritten onto new base commits, `None` for any other candidate.
fn unchanged_candidate(
    env: &dyn VcsEnvironment,
    input: &Value,
    owned_paths: Option<&[String]>,
) -> Result<Option<Value>, OrbitError> {
    if input.get("base_synchronized").and_then(Value::as_bool) == Some(true) {
        return Ok(None);
    }
    let (Some(ownership_base), Some(workspace_path)) = (
        input_string_field(input, "ownership_base_sha"),
        input_string_field(input, "workspace_path"),
    ) else {
        return Ok(None);
    };
    let head = git_output(
        env,
        std::path::Path::new(&workspace_path),
        &["rev-parse", "HEAD"],
    )?;
    if head != ownership_base.trim() {
        return Ok(None);
    }
    Ok(Some(json!({
        "phase": "validate",
        "decision": SKIPPED_UNCHANGED_CANDIDATE,
        "note": "the candidate is unchanged since its last validated head and was not \
                 rewritten onto new base commits; nothing new to validate",
        "commands": [],
        "validation": [],
        "tested_head": head,
        "owned_paths": owned_paths.unwrap_or_default(),
    })))
}

/// Put `workflow.post_sync_check_commands` ahead of `commands` when the input
/// says base synchronization changed the candidate [ORB-34199]. A rebase onto
/// new base commits can break the build without a conflict, and the selected
/// list (full required commands or narrowed unlocked-path commands) may not
/// compile, so the checks run first and a failure stops delivery through the
/// same repair path as any required command. A candidate that synchronization
/// left untouched, or an unset setting, adds nothing, and a check the
/// selected list also names runs once, at its post-sync position ahead of the
/// remaining commands.
fn with_post_sync_checks<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    commands: Vec<String>,
) -> Vec<String> {
    let rewritten = input.get("base_synchronized").and_then(Value::as_bool) == Some(true);
    host.run_settings().validation_commands(rewritten, commands)
}

/// Attribute every path the candidate changed since `ownership_base` to the
/// delivered tasks. A reviewer may change any path a fix requires: a path
/// none of the tasks' selectors covers widens the first task's selectors with
/// review provenance rather than refusing. Shared ownership is accepted: a
/// reviewer fix may touch a path two batched tasks both declare.
fn attribute_reviewed_paths<H: RunLifecycle + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    input: &Value,
    ownership_base: &str,
) -> Result<Vec<String>, OrbitError> {
    let task_ids = completed_task_ids_from_input(input).ok_or_else(|| {
        OrbitError::InvalidInput(
            "candidate_validate requires the run's completed_task_ids to attribute ownership"
                .to_string(),
        )
    })?;
    let workspace_path = input_string_field(input, "workspace_path")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| OrbitError::InvalidInput("workspace_path is required".to_string()))?;
    let changed = git_output_paths(
        &host.run_settings().execution.delivery,
        &workspace_path,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            "--end-of-options",
            &format!("{ownership_base}..HEAD"),
        ],
    )?
    .into_iter()
    .collect::<BTreeSet<_>>();
    let tasks = task_ids
        .iter()
        .map(|task_id| host.get_task(task_id))
        .collect::<Result<Vec<_>, _>>()?;
    let run_id = required_job_run_id(input, "candidate_validate")?;
    attribute_candidate_paths(
        host,
        WideningProvenance {
            run_id,
            step: ContextWideningStep::Review,
            activity: "candidate_validate",
        },
        &changed,
        &workspace_path,
        &tasks,
        false,
    );
    Ok(changed.into_iter().collect())
}

/// Record `known` on each delivered task's history, the decision `pr_open`
/// reads for the pull request.
fn record_known_red<H: RunLifecycle + ?Sized>(
    host: &H,
    task_ids: &[String],
    known: &KnownRedValidation,
) -> Result<(), OrbitError> {
    let note = known.text(&format!(
        "Required validation '{}' fails on candidate {} only with tests that also fail on base \
         {}, so the candidate introduced none of them and delivery proceeds; {}.",
        known.command,
        known.tested_head,
        known.base_sha,
        known
            .failures
            .describe()
            .unwrap_or_else(|| "no failure named".to_string())
    ));
    for task_id in task_ids {
        host.apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", KNOWN_RED_VALIDATION_EVENT)
                        .with_note(Some(note.clone()))
                        .with_decision(Some(TaskDecision::KnownRedValidation(known.clone()))),
                ],
                ..TaskAutomationUpdate::default()
            },
        )?;
    }
    Ok(())
}

fn attach_logs<H: RunLifecycle + ?Sized>(
    validation: &Validation<'_>,
    host: &H,
    task_ids: &[String],
    run_id: &str,
    logs: &[(String, Vec<u8>)],
) -> Result<Vec<HandoffArtifactRef>, OrbitError> {
    // Absorbed PR synchronization also uses this runner on a claimed leaf:
    // there is no PR candidate to pin through claim_validate. Route its
    // diagnostic evidence through the trusted claim, never the local store.
    let retention = if host.worker_claim().is_some() {
        let [task_id] = task_ids else {
            return Err(OrbitError::PolicyDenied(
                "validation evidence does not belong to the bound claim".to_string(),
            ));
        };
        validation.claim(task_id, run_id)
    } else {
        validation.owner(task_ids, run_id)
    };
    retention.attach_logs(logs, |task_id, path| {
        host.get_task_artifact(task_id, path)
            .map(|artifact| artifact.map(|stored| stored.content))
    })
}
