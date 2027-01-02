//! The operator surface: inspect, submit (and replay), status, and the
//! baseline disposition.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::protocol::tool_input::required_string;
use orbit_common::security::redaction::redact_all_and_home_error;
use orbit_common::security::release::sha256_hex;
use orbit_engine::review_gate::{self, RequiredValidationRun, ScratchHostTarget};
use orbit_types::task::TaskArtifact;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::{
    BaselineDisposition, BaselineRemediationCheck, REVIEW_RECONCILIATION_ADMISSION_KEY,
    REVIEW_RECONCILIATION_JOB, REVIEW_RECONCILIATION_SCHEMA_VERSION, ReconciledCommandRun,
    ReconciliationAdmission, ReconciliationAttempt, ReconciliationLog, ReconciliationOutcome,
    ReviewReconciliation,
};
use serde_json::{Value, json};

use super::observe::{contract, observe};
use super::{Change, RECONCILIATION_AUDIT, next_step, update_reconciliation};
use crate::app::review::ledger;
use crate::app::review::ledger::open_reconciliation;
use crate::app::run::PipelineSubmission;
use crate::app::run::get_job_run_backend;
use crate::app::run::record_pipeline_audit;
use crate::app::run::submit_keyed_pipeline_run;
use crate::app::task;
use crate::app::task::TaskUpdateParams;
use crate::app::task::{EngineHostPort, RetryKey};
use crate::runtime::Run;
use crate::runtime::Stored;

/// Governed tool name; operator-only.
pub(crate) const RECONCILE_REVIEW_OPERATION_ID: &str = "orbit.task.reconcile_review";

/// Run-input field carrying `<reconciliation id>/<attempt>`, the retry key a
/// lost submission response resolves to the run it already admitted.
const ATTEMPT_FIELD: &str = "reconciliation_attempt";

const ATTEMPT_SCAN_LIMIT: usize = 200;

struct Operator {
    actor: String,
    provenance: String,
}

/// The bound delivery a proposed remediation is judged against.
struct Delivery<'a> {
    env: &'a orbit_common::Env,
    repo: &'a std::path::Path,
    landing: String,
    number: u64,
    head: String,
    /// The provider's landed commit bound into the reconciliation.
    landed: String,
}

impl Delivery<'_> {
    /// Refuse a remediation that is not on the landing branch, is already
    /// part of the merged head, or does not contain the landed delivery: a
    /// check of such a commit says nothing about the code that merged. Only
    /// containment of the landed commit is required, never of the pull
    /// request's head, which a squash landing does not keep.
    fn admit(&self, remediation: &str) -> Result<(), OrbitError> {
        let Self {
            env,
            repo,
            landing,
            number,
            head,
            landed,
        } = self;
        let on_landing = [format!("origin/{landing}"), landing.clone()]
            .iter()
            .any(|tip| review_gate::contains_commit(*env, repo, remediation, tip).unwrap_or(false));
        if !on_landing {
            return Err(OrbitError::InvalidInput(format!(
                "remediation {remediation} is not on {landing}; land the fix there (fetch the \
                 landing branch if it already landed) and retry"
            )));
        }
        if review_gate::contains_commit(*env, repo, remediation, head)? {
            return Err(OrbitError::InvalidInput(format!(
                "remediation {remediation} is already part of the merged head {head}, so it \
                 cannot explain a failure of that head"
            )));
        }
        if !review_gate::contains_commit(*env, repo, landed, remediation)? {
            return Err(OrbitError::InvalidInput(format!(
                "remediation {remediation} does not contain commit {landed} that pull request \
                 #{number} landed as, so a check there cannot show the delivered code passes; \
                 land the fix on {landing} after that commit and retry with the new commit"
            )));
        }
        Ok(())
    }
}

/// `orbit.task.reconcile_review`: `action` is `inspect`, `submit`, `status`
/// or `accept_baseline`. Every action is operator-only; a managed agent can
/// neither produce nor dispose its own evidence.
pub(crate) fn reconcile_review(
    runtime: &Run,
    session_context: &ToolSessionContext,
    input: &Value,
) -> Result<Value, OrbitError> {
    if runtime.base().environment().agent_context_declared {
        return Err(OrbitError::CapabilityDenied(
            "managed agents cannot reconcile reviews; an operator must".into(),
        ));
    }
    let authorizer = runtime
        .stored()
        .admit_operator_operation(RECONCILE_REVIEW_OPERATION_ID, session_context)?;
    let operator = Operator {
        actor: authorizer.remote_caller_machine_id.clone().map_or_else(
            || runtime.base().actor().resolve_write_label(None, None),
            Ok,
        )?,
        provenance: authorizer.provenance.to_string(),
    };
    let action = required_string(input, &["action"], "action")?;
    let task_id = required_string(input, &["id", "task_id"], "id")?;
    match action.as_str() {
        "inspect" => inspect(runtime, &task_id),
        "status" => status(
            runtime.stored(),
            &task_id,
            input.get("reconciliation_id").and_then(Value::as_str),
        ),
        "submit" => {
            runtime
                .stored()
                .ensure_coordination_task_write_permitted()?;
            let key = required_string(input, &["request_key"], "request_key")?;
            submit(runtime, &operator, &task_id, &key)
        }
        "accept_baseline" => {
            runtime
                .stored()
                .ensure_coordination_task_write_permitted()?;
            accept_baseline(runtime, &operator, &task_id, input)
        }
        other => Err(OrbitError::InvalidInput(format!(
            "unknown reconcile_review action '{other}'; expected inspect, submit, status or \
             accept_baseline"
        ))),
    }
}

fn inspect(runtime: &Run, task_id: &str) -> Result<Value, OrbitError> {
    let records = records(runtime.stored(), task_id)?;
    let observation = match observe(runtime, task_id) {
        Ok(observation) => observation,
        Err(OrbitError::InvalidInput(reason)) => {
            return Ok(json!({
                "id": task_id,
                "eligible": false,
                "refusal": reason,
                "reconciliations": summaries(runtime.stored(), task_id, &records)?,
            }));
        }
        Err(error) => return Err(error),
    };
    let contract = contract(runtime.host(), &observation.accepted);
    Ok(json!({
        "id": task_id,
        "eligible": contract.is_ok(),
        "refusal": contract.as_ref().err(),
        "binding": observation.binding,
        "binding_digest": observation.binding_digest,
        "required_commands": contract.as_ref().ok().map(|c| &c.required_commands),
        "review_crew": contract.as_ref().ok().map(|c| &c.review_crew),
        // What a new request key would freeze; an existing record keeps the
        // contract it was submitted under.
        "contract": contract.as_ref().ok(),
        "reconciliations": summaries(runtime.stored(), task_id, &records)?,
        "next_step": format!(
            "orbit task reconcile-review submit {task_id} --request <key>"
        ),
    }))
}

fn status(
    runtime: &Stored,
    task_id: &str,
    reconciliation_id: Option<&str>,
) -> Result<Value, OrbitError> {
    let mut records = records(runtime, task_id)?;
    if let Some(id) = reconciliation_id {
        records.retain(|record| record.reconciliation_id == id);
        if records.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "task {task_id} has no reconciliation {id}"
            )));
        }
    }
    Ok(json!({
        "id": task_id,
        "reconciliations": summaries(runtime, task_id, &records)?,
    }))
}

fn submit(
    runtime: &Run,
    operator: &Operator,
    task_id: &str,
    request_key: &str,
) -> Result<Value, OrbitError> {
    let request_key = request_key.trim();
    if request_key.is_empty()
        || request_key.len() > 128
        || !request_key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(OrbitError::InvalidInput(
            "request key must be 1-128 characters of letters, digits, '-', '_', '.' or ':'".into(),
        ));
    }
    let observation = observe(runtime, task_id)?;
    let workspace_id = runtime.base().workspace_id()?;
    let store = runtime.stored().sqlite_store()?;
    let now = Utc::now();
    let reconciliation_id = format!(
        "rrc-{}",
        &sha256_hex(format!("{workspace_id}\n{task_id}\n{request_key}").as_bytes())[..20]
    );
    // A resubmitted key keeps the contract it was first submitted under; only
    // a new key freezes the owner's current one.
    let contract = match store.read().and_then(|snapshot| {
        snapshot
            .review()
            .reconciliation(&workspace_id, &reconciliation_id)
    })? {
        Some(existing) => existing.contract,
        None => {
            contract(runtime.host(), &observation.accepted).map_err(OrbitError::InvalidInput)?
        }
    };
    let mut record = store.write(|tx| {
        open_reconciliation(
            tx,
            &workspace_id,
            &ReviewReconciliation {
                schema_version: REVIEW_RECONCILIATION_SCHEMA_VERSION,
                reconciliation_id: reconciliation_id.clone(),
                request_key: request_key.to_string(),
                binding: observation.binding,
                binding_digest: observation.binding_digest,
                contract,
                requested_by: operator.actor.clone(),
                requested_at: now,
                attempts: Vec::new(),
                validation: None,
                review: None,
                follow_up_task_id: None,
                outcome: None,
                dispositions: Vec::new(),
                remediation_checks: Vec::new(),
                revision: 0,
                updated_at: now,
            },
        )
    })?;
    if live_run(runtime.stored(), &record)?.is_some() {
        audit(runtime.stored(), operator, &record, "replayed", None)?;
        return view(runtime.stored(), task_id, &record, true);
    }
    if record.runs_settled() {
        let settled_run_id = record
            .current_attempt()
            .and_then(|attempt| attempt.run_id.as_deref())
            .unwrap_or(&record.reconciliation_id);
        super::run::conclude(runtime, &record, settled_run_id)?;
        audit(runtime.stored(), operator, &record, "replayed", None)?;
        return view(runtime.stored(), task_id, &record, true);
    }
    // A new attempt runs under the frozen contract; a crew that no longer
    // resolves would only fail it again.
    if let Err(error) = runtime
        .host()
        .resolve_crew_for_task(Some(&record.contract.review_crew), None)
    {
        return Err(OrbitError::InvalidInput(format!(
            "reconciliation {reconciliation_id} reviews on crew '{}', frozen when it was \
             submitted, which cannot be resolved on this host ({error}); restore that crew and \
             resubmit request key `{request_key}`, or submit a new request key to adopt the \
             owner's current configuration",
            record.contract.review_crew
        )));
    }
    let attempt = match record.current_attempt() {
        Some(current) if current.run_id.is_none() => current.attempt,
        Some(current) => current.attempt + 1,
        None => 1,
    };
    if record.current_attempt().map(|current| current.attempt) != Some(attempt) {
        record.attempts.push(ReconciliationAttempt {
            attempt,
            run_id: None,
            admitted_by: operator.actor.clone(),
            admitted_at: now,
        });
        store.write(|tx| ledger::update_reconciliation(tx, &workspace_id, &record))?;
    }
    let admission = ReconciliationAdmission {
        reconciliation_id: reconciliation_id.clone(),
        attempt,
        authorized_by: operator.actor.clone(),
        authorizer_provenance: operator.provenance.clone(),
        authorized_at: now,
    };
    let input = json!({
        "task_id": task_id,
        "reconciliation_id": reconciliation_id,
        ATTEMPT_FIELD: format!("{reconciliation_id}/{attempt}"),
        REVIEW_RECONCILIATION_ADMISSION_KEY: serde_json::to_value(&admission)
            .map_err(|error| OrbitError::Execution(format!("encode admission: {error}")))?,
    });
    let (submitted, _) = submit_keyed_pipeline_run(
        runtime,
        PipelineSubmission {
            retry_key: Some(RetryKey {
                field: ATTEMPT_FIELD,
                scan_limit: ATTEMPT_SCAN_LIMIT,
            }),
            reconciliation: true,
            ..PipelineSubmission::catalog(REVIEW_RECONCILIATION_JOB, input, Some(&operator.actor))
        },
    )?;
    let record = bind_attempt_run(
        runtime.stored(),
        &reconciliation_id,
        attempt,
        &submitted.run_id,
    )?;
    audit(
        runtime.stored(),
        operator,
        &record,
        "submitted",
        Some(&submitted.run_id),
    )?;
    view(runtime.stored(), task_id, &record, false)
}

/// Record that `attempt` runs as `run_id`. Submission and the run's own
/// prepare step both call this; whichever comes second finds it bound.
pub(super) fn bind_attempt_run(
    runtime: &Stored,
    reconciliation_id: &str,
    attempt: u32,
    run_id: &str,
) -> Result<ReviewReconciliation, OrbitError> {
    update_reconciliation(runtime, reconciliation_id, |record| {
        let Some(current) = record.attempts.last_mut().filter(|a| a.attempt == attempt) else {
            return Err(OrbitError::InvalidInput(format!(
                "attempt {attempt} is not the current attempt of reconciliation \
                 {reconciliation_id}"
            )));
        };
        match &current.run_id {
            Some(bound) if bound == run_id => Ok(Change::Unchanged),
            Some(bound) => Err(OrbitError::InvalidInput(format!(
                "attempt {attempt} of reconciliation {reconciliation_id} already runs as \
                 {bound}"
            ))),
            None => {
                current.run_id = Some(run_id.to_string());
                Ok(Change::Changed)
            }
        }
    })
}

/// The current attempt's run while it has not stopped.
fn live_run(runtime: &Stored, record: &ReviewReconciliation) -> Result<Option<String>, OrbitError> {
    let Some(run_id) = record
        .current_attempt()
        .and_then(|attempt| attempt.run_id.as_deref())
    else {
        return Ok(None);
    };
    Ok(get_job_run_backend(runtime, run_id)?
        .filter(|run| !run.state.is_terminal())
        .map(|_| run_id.to_string()))
}

fn accept_baseline(
    runtime: &Run,
    operator: &Operator,
    task_id: &str,
    input: &Value,
) -> Result<Value, OrbitError> {
    let reconciliation_id = required_string(input, &["reconciliation_id"], "reconciliation_id")?;
    let command = required_string(input, &["command"], "command")?;
    let command_display = super::safe_reconciliation_text(&command);
    let remediation = required_string(input, &["remediation_commit"], "remediation_commit")?;
    let reason = super::safe_reconciliation_text(&required_string(input, &["reason"], "reason")?);
    let refused = |message: String| OrbitError::InvalidInput(message);
    let workspace_id = runtime.base().workspace_id()?;
    let store = runtime.stored().sqlite_store()?;
    let mut record = store
        .read()
        .and_then(|snapshot| {
            snapshot
                .review()
                .reconciliation(&workspace_id, &reconciliation_id)
        })?
        .filter(|record| record.binding.task_id == task_id)
        .ok_or_else(|| {
            refused(format!(
                "task {task_id} has no reconciliation {reconciliation_id}"
            ))
        })?;
    // A record that predates binding the landed delivery cannot say what a
    // remediation must contain, so none of its failures can be disposed.
    let Some(landed) = record
        .binding
        .pull_request
        .landed
        .as_ref()
        .map(|landed| landed.commit.clone())
    else {
        return Err(refused(format!(
            "reconciliation {reconciliation_id} predates binding the pull request's landed \
             commit, so no remediation can be checked against the delivery; inspect the task and \
             submit a new request key (`orbit task reconcile-review submit {task_id} --request \
             <new-key>`), then dispose the new reconciliation's baseline failures"
        )));
    };
    let repo = &runtime.base().paths().repo_root;
    let remediation_commit =
        review_gate::fetch_landed_commit(runtime.base().env(), repo, &remediation)
            .and_then(|()| review_gate::revision(runtime.base().env(), repo, &remediation))
            .map_err(|error| {
                refused(format!(
                    "remediation {remediation} is not readable in the owner checkout ({error})"
                ))
            })?
            .commit;
    if let Some(existing) = record
        .dispositions
        .iter()
        .find(|disposition| disposition.command == command)
    {
        if existing.remediation_commit == remediation_commit {
            return view(runtime.stored(), task_id, &record, true);
        }
        return Err(refused(format!(
            "`{command_display}` was already disposed with remediation {}",
            existing.remediation_commit
        )));
    }
    let Some(ReconciliationOutcome::AwaitingDisposition { commands }) = &record.outcome else {
        return Err(refused(format!(
            "reconciliation {reconciliation_id} is not waiting for a baseline disposition"
        )));
    };
    let commands = commands.clone();
    if !commands.contains(&command) {
        let waiting_on = commands
            .iter()
            .map(|command| super::safe_reconciliation_text(command))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(refused(format!(
            "`{command_display}` is not a baseline failure of reconciliation {reconciliation_id}; \
             waiting on: {waiting_on}"
        )));
    }
    let entry = record
        .validation
        .as_ref()
        .and_then(|validation| validation.commands.iter().find(|c| c.command == command))
        .filter(|entry| entry.reproduced_on_base())
        .cloned()
        .ok_or_else(|| {
            refused(format!(
                "`{command_display}` has no recorded failure reproduced at the base"
            ))
        })?;
    let baseline = entry
        .baseline
        .as_ref()
        .ok_or_else(|| refused(format!("`{command_display}` has no baseline run")))?;
    let binding_digest = record.binding_digest.clone();
    let head = record.binding.pull_request.merged_head.commit.clone();
    let delivery = Delivery {
        env: runtime.base().env(),
        repo,
        landing: record.binding.pull_request.landing_branch.clone(),
        number: record.binding.pull_request.number,
        head: head.clone(),
        landed: landed.clone(),
    };
    delivery.admit(&remediation_commit)?;
    // The provider must still report the delivery this record bound before a
    // command runs on its behalf.
    ensure_binding_current(runtime, task_id, &reconciliation_id, &binding_digest)?;
    let matches_remediation = |check: &&BaselineRemediationCheck| {
        check.command == command
            && check.head_commit == head
            && check.remediation_commit == remediation_commit
            && check.landed_commit.as_deref() == Some(landed.as_str())
    };
    let existing_passed = record
        .remediation_checks
        .iter()
        .find(|check| matches_remediation(check) && check.run.conclusively_passed())
        .cloned();
    let existing_candidate_failed = record
        .remediation_checks
        .iter()
        .find(|check| matches_remediation(check) && check.run.candidate_failed())
        .cloned();
    let check = match (existing_passed, existing_candidate_failed) {
        (Some(check), _) => check,
        (None, Some(check)) => {
            return Err(refused(format!(
                "`{command_display}` failed at remediation {remediation_commit}; no disposition was \
                 recorded (see {})",
                check.run.log.path
            )));
        }
        (None, None) => {
            let run = run_remediation_command(
                runtime,
                &record,
                &command,
                &head,
                &remediation_commit,
                operator,
            )
            .map_err(redact_all_and_home_error)?;
            let check = BaselineRemediationCheck {
                command: command.clone(),
                head_commit: head.clone(),
                remediation_commit: remediation_commit.clone(),
                landed_commit: Some(landed.clone()),
                run,
                actor: operator.actor.clone(),
                provenance: operator.provenance.clone(),
                checked_at: Utc::now(),
            };
            let recorded_log = check.run.log.path.clone();
            record = record_remediation_check(runtime.stored(), &record, &check)?;
            let check = record
                .remediation_checks
                .iter()
                .find(|recorded| {
                    matches_remediation(recorded) && recorded.run.conclusively_passed()
                })
                .or_else(|| {
                    record.remediation_checks.iter().find(|recorded| {
                        matches_remediation(recorded) && recorded.run.candidate_failed()
                    })
                })
                .or_else(|| {
                    record.remediation_checks.iter().rev().find(|recorded| {
                        matches_remediation(recorded) && recorded.run.log.path == recorded_log
                    })
                })
                .cloned()
                .ok_or_else(|| refused("remediation check was not retained".into()))?;
            if !check.run.conclusively_passed() {
                return Err(refused(format!(
                    "`{command_display}` did not pass at remediation {remediation_commit}; no \
                     disposition was recorded (see {})",
                    check.run.log.path
                )));
            }
            check
        }
    };
    // A long remediation command must not authorize a decision after the
    // remediation left the landing branch, or the provider's head, landed
    // commit, task meaning or baseline moved while it ran.
    delivery.admit(&remediation_commit)?;
    ensure_binding_current(runtime, task_id, &reconciliation_id, &binding_digest)?;
    record.dispositions.push(BaselineDisposition {
        command: command.clone(),
        head_commit: head.clone(),
        failure_log_sha256: entry.head.log.sha256.clone(),
        baseline_log_sha256: baseline.log.sha256.clone(),
        remediation_commit: remediation_commit.clone(),
        landed_commit: Some(landed.clone()),
        remediation_check: Some(check.run.log.clone()),
        reason: reason.trim().to_string(),
        actor: operator.actor.clone(),
        provenance: operator.provenance.clone(),
        recorded_at: Utc::now(),
    });
    let disposed = commands
        .iter()
        .all(|command| record.dispositions.iter().any(|d| &d.command == command));
    if disposed {
        record.outcome = Some(ReconciliationOutcome::AcceptedWithDisposition);
    }
    let record = store.write(|tx| ledger::update_reconciliation(tx, &workspace_id, &record))?;
    task::update_task_as_system(
        runtime,
        task_id,
        TaskUpdateParams {
            comment: Some(format!(
                "Review reconciliation {reconciliation_id}: {} accepted the baseline failure of \
                 `{command_display}` at merged head {head}, remediated by landed commit \
                 {remediation_commit}, which contains the landed delivery {landed} ({}). \
                 Validation of the merged head stays incomplete.{}",
                operator.actor,
                reason.trim(),
                if disposed {
                    " Every baseline failure is disposed; the task can complete from review."
                } else {
                    ""
                }
            )),
            ..TaskUpdateParams::default()
        },
        None,
    )?;
    audit(
        runtime.stored(),
        operator,
        &record,
        "baseline_disposed",
        None,
    )?;
    view(runtime.stored(), task_id, &record, false)
}

/// Refuse once the provider no longer reports the delivery `binding_digest`
/// was taken from.
fn ensure_binding_current(
    runtime: &Run,
    task_id: &str,
    reconciliation_id: &str,
    binding_digest: &str,
) -> Result<(), OrbitError> {
    if observe(runtime, task_id)?.binding_digest != binding_digest {
        return Err(OrbitError::InvalidInput(format!(
            "the delivery changed since reconciliation {reconciliation_id} observed it (task \
             meaning, claim, handoff, pull request, merged head or landed commit); inspect it \
             and submit a new request key"
        )));
    }
    Ok(())
}

fn remediation_check_path(
    record: &ReviewReconciliation,
    command: &str,
    remediation_commit: &str,
    nonce: u128,
) -> String {
    let key = sha256_hex(
        format!(
            "{}\n{}\n{}",
            record.reconciliation_id, command, remediation_commit
        )
        .as_bytes(),
    );
    format!(
        "review-reconciliation/{}/remediation-{}-{nonce}.json",
        record.reconciliation_id,
        &key[..20]
    )
}

fn run_remediation_command(
    runtime: &Run,
    record: &ReviewReconciliation,
    command: &str,
    head: &str,
    remediation_commit: &str,
    operator: &Operator,
) -> Result<ReconciledCommandRun, OrbitError> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| OrbitError::Execution(format!("read system clock: {error}")))?
        .as_nanos();
    let path = remediation_check_path(record, command, remediation_commit, nonce);
    let key = sha256_hex(path.as_bytes());
    let checkout_id = format!(
        "jrun-reconcile-{}-{}-{nonce}",
        &key[..16],
        std::process::id()
    );
    let checkout =
        task::create_recovery_checkout(runtime.base(), &checkout_id, remediation_commit)?;
    // Leased like every recovery checkout's host validation target.
    let run = (!runtime
        .base()
        .validation_env_policy()
        .build_output_env
        .is_empty())
    .then(|| {
        review_gate::lease_scratch_host_target(
            runtime.base().env(),
            &checkout,
            ScratchHostTarget::Recovery,
        )
    })
    .transpose()
    .and_then(|_lease| {
        review_gate::run_required_validation(&runtime.engine_host(), &checkout, command)
    });
    let cleanup = task::remove_recovery_checkout(runtime.base(), &checkout_id);
    let run: RequiredValidationRun = run?;
    cleanup?;
    let passed = run.passed && run.exit_code == 0 && run.failure_kind.is_none();
    let mut value = json!({
        "schema_version": 1,
        "reconciliation_id": record.reconciliation_id,
        "task_id": record.binding.task_id,
        "command": command,
        "tested_head": head,
        "tested_commit": remediation_commit,
        "passed": passed,
        "exit_code": run.exit_code,
        "timed_out": run.timed_out,
        "failure_kind": run.failure_kind,
        "validation_env": run.environment,
        "actor": operator.actor,
        "provenance": operator.provenance,
        "output": run.output,
    });
    super::redact_reconciliation_report(&mut value);
    let content = serde_json::to_vec_pretty(&value)
        .map_err(|error| OrbitError::Execution(format!("encode {path}: {error}")))?;
    let log = ReconciliationLog {
        path: path.clone(),
        sha256: sha256_hex(&content),
    };
    task::update_task_as_system(
        runtime,
        &record.binding.task_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact {
                path,
                content,
                media_type: "application/json".into(),
                created_by: None,
            }],
            ..TaskUpdateParams::default()
        },
        None,
    )?;
    Ok(ReconciledCommandRun {
        commit: remediation_commit.to_string(),
        passed,
        exit_code: Some(run.exit_code),
        failure_kind: run.failure_kind,
        log,
    })
}

fn record_remediation_check(
    runtime: &Stored,
    record: &ReviewReconciliation,
    check: &BaselineRemediationCheck,
) -> Result<ReviewReconciliation, OrbitError> {
    let workspace_id = runtime.base().workspace_id()?;
    let store = runtime.sqlite_store()?;
    let mut last_error = None;
    for _ in 0..5 {
        let mut current = store
            .read()
            .and_then(|snapshot| {
                snapshot
                    .review()
                    .reconciliation(&workspace_id, &record.reconciliation_id)
            })?
            .ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "review reconciliation '{}' does not exist",
                    record.reconciliation_id
                ))
            })?;
        // Preserve earlier inconclusive environment/deferred attempts as
        // evidence and allow retrying the same remediation commit until a
        // conclusive pass or candidate failure is recorded.
        if current.remediation_checks.iter().any(|existing| {
            existing.command == check.command
                && existing.head_commit == check.head_commit
                && existing.remediation_commit == check.remediation_commit
                && existing.landed_commit == check.landed_commit
                && (existing.run.conclusively_passed() || existing.run.candidate_failed())
        }) {
            return Ok(current);
        }
        current.remediation_checks.push(check.clone());
        match store.write(|tx| ledger::update_reconciliation(tx, &workspace_id, &current)) {
            Ok(updated) => return Ok(updated),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| OrbitError::Store("remediation check update failed".into())))
}

fn records(runtime: &Stored, task_id: &str) -> Result<Vec<ReviewReconciliation>, OrbitError> {
    task::get_task(runtime, task_id)?;
    runtime.sqlite_store()?.read().and_then(|snapshot| {
        snapshot
            .review()
            .reconciliations_for_task(&runtime.base().workspace_id()?, task_id)
    })
}

fn summaries(
    runtime: &Stored,
    task_id: &str,
    records: &[ReviewReconciliation],
) -> Result<Vec<Value>, OrbitError> {
    records
        .iter()
        .map(|record| summary(runtime, task_id, record))
        .collect()
}

fn summary(
    runtime: &Stored,
    task_id: &str,
    record: &ReviewReconciliation,
) -> Result<Value, OrbitError> {
    let run_id = record
        .current_attempt()
        .and_then(|attempt| attempt.run_id.clone());
    let run_state = match &run_id {
        Some(run_id) => get_job_run_backend(runtime, run_id)?.map(|run| run.state.to_string()),
        None => None,
    };
    Ok(json!({
        "reconciliation_id": record.reconciliation_id,
        "outcome": record.outcome.as_ref().map(ReconciliationOutcome::as_str),
        "run_id": run_id,
        "run_state": run_state,
        "next_step": next_step(record, task_id),
        "record": record,
    }))
}

fn view(
    runtime: &Stored,
    task_id: &str,
    record: &ReviewReconciliation,
    replayed: bool,
) -> Result<Value, OrbitError> {
    let mut value = summary(runtime, task_id, record)?;
    value["id"] = json!(task_id);
    value["replayed"] = json!(replayed);
    Ok(value)
}

fn audit(
    runtime: &Stored,
    operator: &Operator,
    record: &ReviewReconciliation,
    event: &str,
    run_id: Option<&str>,
) -> Result<(), OrbitError> {
    record_pipeline_audit(
        runtime,
        RECONCILIATION_AUDIT,
        run_id,
        Some(&operator.actor),
        AuditEventStatus::Success,
        json!({
            "event": event,
            "task_id": record.binding.task_id,
            "reconciliation_id": record.reconciliation_id,
            "binding_digest": record.binding_digest,
            "authorizer_provenance": operator.provenance,
            "outcome": record.outcome.as_ref().map(ReconciliationOutcome::as_str),
        }),
        None,
    )
}
