use super::*;
use crate::app::port::JobAutoConcurrency;
use crate::app::port::JobAutoTask;
use crate::app::port::JobGc;
use crate::app::port::JobReview;
use crate::app::run::JobGcPort;
use crate::app::run::admit_submission_binding;
use crate::app::run::catalog::check_auto_task_job;
use crate::app::run::catalog::normalize_delivery_input;
use crate::app::run::load_v2_job_asset_by_name;
use crate::app::run::read_run_state;
use crate::app::run::reconcile_stale_job_runs;
use crate::app::run::record::WORKER_CONTAINMENT_UNAVAILABLE_ERROR_CODE;
use crate::app::run::record_pipeline_audit;
use crate::app::run::resolve_ci_sweep_input;
use crate::app::run::run_definition_snapshot_path;
use crate::app::run::seed_v2_pipeline_run;
use crate::app::run::stamp_run_starter;
use crate::app::run::validate_pilot_string_task_ids_input;
use crate::app::run::{JobAutoConcurrencyPort, JobAutoTaskPort, ReviewAdmissionHook};
use crate::app::task;
use crate::app::task::ci_sweep_resolution::refuse_resolved_repair;
use crate::runtime::Base;
use crate::runtime::ResumeAdmission;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::singular_task_id_from_input;
use crate::unit::crew_pool;

/// Durable insertion outcome before worker setup, which runs outside task locks.
enum PipelineCrewAdmission {
    Inserted {
        run: Box<JobRun>,
        submitted_at: chrono::DateTime<Utc>,
        existing_automation_run: bool,
        seed_after_insert: bool,
    },
    Resolved(ChildSubmission),
}

/// Submission outcome and parent attribution passed to [`record_submission_audit`].
pub(super) enum SubmissionAuditOutcome<'a> {
    /// Direct, automation-keyed, or catalog pipeline submission.
    Pipeline(&'a Result<PipelineInvokeResult, OrbitError>),
    /// Parent-authorized child pipeline submission.
    Child {
        admission: &'a ChildPipelineAdmission,
        result: &'a Result<ChildSubmission, OrbitError>,
    },
}

/// Record the `pipeline.invoke` audit for a pipeline submission. Audit
/// failures are logged without replacing the submission outcome.
pub(super) fn record_submission_audit(
    rt: &Stored,
    job_name: &str,
    input: &Value,
    priority: Option<&str>,
    actor: Option<&str>,
    outcome: SubmissionAuditOutcome<'_>,
) {
    let (operation, run_id, error, child_fields) = match outcome {
        SubmissionAuditOutcome::Pipeline(result) => (
            "record pipeline submission audit",
            result.as_ref().ok().map(|value| value.run_id.as_str()),
            result.as_ref().err(),
            None,
        ),
        SubmissionAuditOutcome::Child { admission, result } => {
            let child_outcome = match result {
                Ok(ChildSubmission::Submitted(_) | ChildSubmission::Resolved(_)) | Err(_) => {
                    "submitted"
                }
                Ok(ChildSubmission::Skipped(reason)) => reason.as_str(),
            };
            (
                "record child submission audit",
                result.as_ref().ok().and_then(ChildSubmission::run_id),
                result.as_ref().err(),
                Some((admission.parent_run_id.as_str(), child_outcome)),
            )
        }
    };
    let status = if error.is_some() {
        AuditEventStatus::Failure
    } else {
        AuditEventStatus::Success
    };
    let mut arguments = serde_json::Map::new();
    arguments.insert("actor".to_string(), json!(actor));
    arguments.insert("job_name".to_string(), json!(job_name));
    arguments.insert("priority".to_string(), json!(priority));
    if let Some((parent_run_id, child_outcome)) = child_fields {
        arguments.insert("parent_run_id".to_string(), json!(parent_run_id));
        arguments.insert("outcome".to_string(), json!(child_outcome));
    }
    arguments.insert("run_id".to_string(), json!(run_id));
    arguments.insert("input_hash".to_string(), json!(input_hash(input)));

    log_best_effort(
        operation,
        run_id.unwrap_or_default(),
        record_pipeline_audit(
            rt,
            "pipeline.invoke",
            run_id,
            actor,
            status,
            Value::Object(arguments),
            error.map(ToString::to_string),
        ),
    );
}

/// Persist a pipeline run and hand it to a detached worker.
///
/// A fresh attempt starts with a blank pipeline. Replay links its source
/// while keeping that blank state; `resume: Some(plan)` instead seeds the
/// source's checkpoints and reconciles the lineage's task ownership before
/// the worker can reach `worktree_setup`.
pub(crate) fn submit_persisted_pipeline_run(
    rt: &Run,
    submission: PipelineSubmission<'_>,
) -> Result<PipelineInvokeResult, OrbitError> {
    submit_keyed_pipeline_run(rt, submission).map(|(result, _)| result)
}

/// [`submit_persisted_pipeline_run`], also reporting whether a
/// keyed submission resolved an existing run (`true`) instead of
/// admitting a new one.
pub(crate) fn submit_keyed_pipeline_run(
    rt: &Run,
    submission: PipelineSubmission<'_>,
) -> Result<(PipelineInvokeResult, bool), OrbitError> {
    match submit_persisted_pipeline_run_with_admission(rt, submission, None)? {
        ChildSubmission::Submitted(result) => Ok((result, false)),
        ChildSubmission::Resolved(result) => Ok((result, true)),
        ChildSubmission::Skipped(reason) => Err(OrbitError::Execution(format!(
            "unconditional pipeline submission was refused as {reason}"
        ))),
    }
}

pub(super) fn submit_persisted_pipeline_run_with_admission(
    rt: &Run,
    submission: PipelineSubmission<'_>,
    admission: Option<&ChildPipelineAdmission>,
) -> Result<ChildSubmission, OrbitError> {
    let PipelineSubmission {
        job_name,
        definition,
        input,
        resume,
        replay_source_run_id,
        actor,
        action_key,
        retry_key,
        reconciliation,
        mut trigger,
        operator_binding,
    } = submission;
    rt.base().ensure_registered_record_workspace()?;
    if admission.is_none() {
        stamp_run_starter(&mut trigger, || rt.host().local_record_actor());
    }
    // The removed trusted-host admission key must never authorize a new
    // process. Refusing it here — on the single path every submission
    // surface funnels through — is what stops `orbit run job`, a resume,
    // an automation key, or a child dispatch from manufacturing an
    // unsandboxed run out of ordinary job input.
    if run_input_declares_trusted_host(&input) {
        return Err(reserved_trusted_host_key_error(job_name));
    }
    if !reconciliation && run_input_declares_review_reconciliation(&input) {
        return Err(reserved_reconciliation_key_error(job_name));
    }
    let source_repair = resume.is_some_and(|plan| {
        // The explicit operator path authenticates the stopped publisher
        // and reserves a repair before constructing a plan. Generic
        // resume never carries this reserved key.
        matches!(
            plan.source.state,
            JobRunState::Cancelled | JobRunState::Failed | JobRunState::Held | JobRunState::Success
        ) && plan
            .input
            .get(orbit_types::workflow::SOURCE_REPAIR_KEY)
            .is_some()
    });
    if input
        .get(orbit_types::workflow::SOURCE_REPAIR_KEY)
        .is_some()
        && !source_repair
    {
        return Err(OrbitError::CapabilityDenied(
            "source repair input is reserved for explicit operator admission".into(),
        ));
    }
    // An owner-issued run binding is resolved and authorized here, on the
    // path every submission surface funnels through, and its input key is
    // removed so no stored input, resume or child inherits it.
    let mut input = input;
    let mut run_binding = admit_submission_binding(
        rt,
        &mut input,
        operator_binding,
        &trigger,
        admission.map(|admission| admission.parent_run_id.as_str()),
    )?;
    // Resolve cardinality before reclamation, policy capture, run insertion
    // or resume seeding. Refusal must leave retained candidates untouched.
    let mut catalog_path = None;
    let spec = match &definition {
        SubmittedDefinition::Catalog => {
            load_v2_job_asset_by_name(rt.host(), job_name).map(|(path, spec)| {
                catalog_path = Some(path);
                spec
            })
        }
        SubmittedDefinition::Snapshot { spec, .. } => Ok((*spec).clone()),
    };
    let mut input = input;
    if let Ok(spec) = &spec {
        // A snapshot's auto-task steps get the checks a catalog file's
        // got at load, before anything is reclaimed or recorded.
        if !spec.auto_task_steps().is_empty() {
            check_auto_task_job(job_name, Path::new(job_name), spec, Utc::now())?;
        }
        validate_pilot_string_task_ids_input(rt.host(), job_name, spec, &input)?;
        normalize_delivery_input(spec, &mut input)?;
    }
    let reuse_admission = resume.is_some() && !source_repair;
    JobAutoConcurrency(rt.host()).install_auto_concurrency(
        job_name,
        &mut input,
        reuse_admission || replay_source_run_id.is_some(),
    )?;
    JobGc(rt).reclaim_worktrees_on_admission();
    // [ORB-11333] The review admission follows the same discipline: a
    // child inherits its parent's snapshot, an ordinary delivery
    // submission captures the effective policy once, and ordinary input
    // naming the key is refused.
    JobReview(rt.stored()).install_review_admission(
        job_name,
        &mut input,
        admission.map(|admission| admission.parent_run_id.as_str()),
        resume.is_some(),
    )?;
    let result = (|| {
        // Preserve policy refusals for unavailable definitions while every
        // resolved PR leaf was already checked before those policies ran.
        let spec = spec?;
        if spec.checkout.is_some() {
            let binding = run_binding
                .as_mut()
                .filter(|binding| binding.tools.is_some() && !spec.owns_task_worktree)
                .ok_or_else(|| {
                    OrbitError::PolicyDenied(
                        "checkout none requires a tool-scoped binding and no task worktree".into(),
                    )
                })?;
            binding.checkout_none = true;
        }
        if spec.state != JobScheduleState::Enabled {
            return Err(OrbitError::InvalidInput(format!(
                "job '{job_name}' is disabled"
            )));
        }

        if job_name == "ci_failure_sweep_pipeline"
            && matches!(definition, SubmittedDefinition::Catalog)
        {
            resolve_ci_sweep_input(rt.base(), &spec, &mut input)?;
        }

        // Selection, durable insertion and crew write-back share the same
        // task lock as scope updates and pilot reassessment. The submitted
        // selection then reserves the task before setup binds job_run_id.
        let crew_task = crew_pool::crew_admission_task_id(job_name, &input);
        let writes_crew = crew_task.is_some();
        let locked_task = crew_task
            .or_else(|| {
                matches!(
                    job_name,
                    orbit_types::workflow::TASK_LANDING_PIPELINE_JOB
                        | orbit_types::workflow::TASK_PILOT_PIPELINE_JOB
                )
                .then(|| singular_task_id_from_input(&input))
                .flatten()
            })
            .filter(|_| !rt.stored().task().held_by_owner())
            .map(ToOwned::to_owned);
        let mut persist = || -> Result<PipelineCrewAdmission, OrbitError> {
            if let Some(task_id) = locked_task.as_deref() {
                task::ensure_task_not_closing(rt.stored(), task_id)?;
                if writes_crew {
                    refuse_resolved_repair(rt.stored(), task_id)?;
                }
            }
            // A task an auto-task job step minted starts only while its
            // step still admits it (ORB-20158). A child of a running
            // delivery is already inside that start.
            if admission.is_none()
                && let Some(task_id) = crew_pool::crew_admission_task_id(job_name, &input)
            {
                refuse_step_bound_start(rt, task_id)?;
            }
            let mut admission_task_writes = match crew_pool::install_auto_crew_admission(
                rt,
                job_name,
                &mut input,
                admission.map(|admission| admission.parent_run_id.as_str()),
                reuse_admission,
                &mut crew_pool::random_crew_ticket,
            ) {
                Ok(writes) => writes,
                // A parent drain must keep admitting the rest of the window
                // when one backlog task still names a crew that has since
                // been switched off or removed from the built-ins. A direct
                // submit keeps the refusal.
                Err(OrbitError::InvalidInput(message))
                    if admission.is_some() && orbit_config::is_disabled_crew_message(&message) =>
                {
                    tracing::warn!(
                        job = job_name,
                        "drain admission skipped a task whose assigned crew is disabled: {message}"
                    );
                    return Ok(PipelineCrewAdmission::Resolved(ChildSubmission::Skipped(
                        format!("disabled crew: {message}"),
                    )));
                }
                Err(
                    OrbitError::InvalidInput(message)
                    | OrbitError::InvalidInputDiagnostic { message, .. },
                ) if admission.is_some()
                    && orbit_config::is_retired_builtin_crew_message(&message) =>
                {
                    tracing::warn!(
                        job = job_name,
                        "drain admission skipped a task whose assigned built-in crew was removed: {message}"
                    );
                    return Ok(PipelineCrewAdmission::Resolved(ChildSubmission::Skipped(
                        format!("retired crew: {message}"),
                    )));
                }
                Err(error) => return Err(error),
            };
            super::worker::install_resource_class_admission(
                rt.stored(),
                job_name,
                &mut input,
                admission.map(|admission| admission.parent_run_id.as_str()),
                reuse_admission || replay_source_run_id.is_some(),
            );
            let submitted_at = Utc::now();
            let jobs = rt
                .stored()
                .stores()
                .jobs()
                .with_submission_trigger(trigger.clone())
                .with_run_binding(run_binding.clone());
            let mut existing_automation_run = false;
            let mut seed_after_insert = false;
            let run = if let Some(admission) = admission {
                match rt
                    .stored()
                    .stores()
                    .jobs()
                    .with_run_binding(run_binding.clone())
                    .admit_child_job_run(&ChildJobRunAdmissionParams {
                        parent_run_id: admission.parent_run_id.clone(),
                        parent_step_id: admission.parent_step_id.clone(),
                        job_id: job_name.to_string(),
                        action: admission.action.clone(),
                        blocking: admission.blocking,
                        attempt: 1,
                        scheduled_at: submitted_at,
                        input: Some(input.clone()),
                    })? {
                    ChildJobRunAdmissionOutcome::Admitted(run) => *run,
                    ChildJobRunAdmissionOutcome::AdmissionsStopped => {
                        return Ok(PipelineCrewAdmission::Resolved(ChildSubmission::Skipped(
                            "admissions_stopped".to_string(),
                        )));
                    }
                }
            } else if let Some(key) = action_key {
                match jobs.insert_automation_job_run(job_name, input.clone(), key)? {
                    KeyedJobRunAdmission::Admitted(run) => *run,
                    KeyedJobRunAdmission::Existing(run) => {
                        existing_automation_run = true;
                        *run
                    }
                }
            } else if let Some(retry_key) = retry_key {
                // [ORB-13560] The retry-key probe and the insert are one store
                // transaction, so concurrent submitters of one key — in any
                // process — admit one run. A resolved retry spawns nothing: the
                // original admission already delivered its worker.
                match jobs.insert_keyed_job_run(&KeyedJobRunParams {
                    job_id: job_name.to_string(),
                    retry_key_field: retry_key.field.to_string(),
                    scan_limit: retry_key.scan_limit,
                    scheduled_at: submitted_at,
                    input: input.clone(),
                })? {
                    KeyedJobRunAdmission::Admitted(run) => {
                        seed_after_insert = true;
                        *run
                    }
                    KeyedJobRunAdmission::Existing(run) => {
                        let active_runs = rt
                            .stored()
                            .stores()
                            .jobs()
                            .list_pending_or_running_job_runs(job_name)?;
                        let queue_position = pipeline_run_queue_position(
                            &active_runs,
                            &run.run_id,
                            spec.max_active_runs,
                        );
                        return Ok(PipelineCrewAdmission::Resolved(ChildSubmission::Resolved(
                            PipelineInvokeResult {
                                run_id: run.run_id,
                                job_name: job_name.to_string(),
                                submitted_at: run.scheduled_at.to_rfc3339(),
                                queued: queue_position.is_some(),
                                queue_position,
                            },
                        )));
                    }
                }
            } else {
                // A resume admits through the lineage-guarded insert: while any
                // run in the source's retry lineage is live, it is refused with
                // `ResumeRunInFlight` in the same transaction that would have
                // inserted, so concurrent resumes from any surface yield one run.
                // A lineage that stopped at a task's hold is refused there too. An
                // operator's source repair is a new delivery with its own review
                // and starts without the old checkpoints, so it is not.
                let run = match resume {
                    Some(plan) => jobs.insert_resume_job_run(
                        job_name,
                        plan.attempt,
                        submitted_at,
                        Some(input.clone()),
                        &plan.source.run_id,
                        if source_repair && plan.resume_state.is_none() {
                            ResumeAdmission::NewDelivery
                        } else if plan.first_retry_only {
                            ResumeAdmission::FirstRetry
                        } else {
                            ResumeAdmission::ReuseDelivery
                        },
                    )?,
                    None => jobs.insert_job_run(
                        job_name,
                        1,
                        submitted_at,
                        Some(input.clone()),
                        replay_source_run_id.map(ToOwned::to_owned),
                    )?,
                };
                seed_after_insert = true;
                run
            };
            // [ORB-19485] The run is durably admitted, so the draw's task writes
            // may land. Refusals and key resolutions never reach this point, and
            // a resolved automation key keeps the task its first admission left.
            if !existing_automation_run && let Some(writes) = admission_task_writes.take() {
                crew_pool::apply_admission_task_writes(rt, writes);
            }

            Ok(PipelineCrewAdmission::Inserted {
                run: Box::new(run),
                submitted_at,
                existing_automation_run,
                seed_after_insert,
            })
        };
        let persisted = match locked_task.as_deref() {
            Some(task_id) if writes_crew => {
                task::with_task_write_locked(rt.stored(), task_id, persist)?
            }
            // Landing intentionally runs under the handoff's claim. Its
            // admission only reads the closure fence and inserts a run.
            Some(task_id) => task::with_task_comment_write_locked(rt.stored(), task_id, persist)?,
            None => persist()?,
        };
        let (run, submitted_at, existing_automation_run, seed_after_insert) = match persisted {
            PipelineCrewAdmission::Inserted {
                run,
                submitted_at,
                existing_automation_run,
                seed_after_insert,
            } => (
                run,
                submitted_at,
                existing_automation_run,
                seed_after_insert,
            ),
            PipelineCrewAdmission::Resolved(result) => return Ok(result),
        };

        let trigger = if admission.is_some() {
            JobRunTrigger::child()
        } else {
            trigger
        };
        // [ORB-14524] The run row is committed. A failure from here to the
        // worker handoff would otherwise strand a pending run with no
        // worker, holding its concurrency slot and retry/resume key until
        // the unclaimed-run grace expires, so it is terminalized before the
        // error is returned. A reused automation run belongs to its original
        // admission and keeps its state.
        let delivered = (|| -> Result<ChildSubmission, OrbitError> {
            if seed_after_insert {
                seed_v2_pipeline_run(rt.host(), &run, &input, resume, trigger.clone())?;
            }
            // The transaction's outcome, rather than the run's
            // pending/running state, decides initialization. A retry may
            // resolve a pending run whose worker has already started
            // writing checkpoints or controls.
            if !existing_automation_run {
                record_run_trigger(rt.stored(), &run.run_id, &trigger)?;
                // [ORB-14777] A child inherits its drain's environment, so
                // only the submission that starts a process records it.
                if admission.is_none() {
                    record_run_env_pass_unset(rt, &run.run_id)?;
                }
            }

            // Pin the definition before the worker can exist. A direct-path
            // submission must not depend on the source file surviving
            // unchanged until the detached worker gets around to reading it.
            if let SubmittedDefinition::Snapshot { yaml, .. } = &definition {
                write_run_definition_snapshot(rt.base(), &run.run_id, yaml)?;
            }
            if !existing_automation_run && !spec.auto_task_steps().is_empty() {
                freeze_auto_task_submission(
                    rt,
                    &run.run_id,
                    &definition,
                    catalog_path.as_deref(),
                    &spec,
                    submitted_at,
                )?;
            }

            // Reaping other orphaned runs of the job does not concern this
            // submission; its failure must not fail an admitted run.
            log_best_effort(
                "reconcile stale job runs",
                &run.run_id,
                reconcile_stale_job_runs(rt, Some(job_name)),
            );
            let active_runs = rt
                .stored()
                .stores()
                .jobs()
                .list_pending_or_running_job_runs(job_name)?;
            let queue_position =
                pipeline_run_queue_position(&active_runs, &run.run_id, spec.max_active_runs);
            let queued = queue_position.is_some();

            if let Some(plan) = resume
                && let Some(recovery) = &plan.merge_quota_recovery
            {
                recovery.record(rt.stored(), &plan.source.run_id, &run.run_id)?;
            }

            // A repeated automation admission resolves the original run.
            // Only pending runs need delivery; the existing Start CAS
            // fences workers.
            if (action_key.is_none() || run.state == JobRunState::Pending)
                && let Err(error) = super::worker::spawn_pipeline_worker(
                    rt,
                    &run.run_id,
                    actor,
                    input["__worker_containment_strict"] == true,
                )
            {
                let log_note =
                    match pipeline_worker_log_path(&rt.base().paths().logs_dir, &run.run_id) {
                        Ok(worker_log) => format!("; worker log: '{}'", worker_log.display()),
                        Err(_) => String::new(),
                    };
                let message = format!(
                    "pipeline worker for run '{}' could not start from registered \
                     workspace '{}': {error}{log_note}",
                    run.run_id,
                    rt.base().paths().repo_root.display(),
                );
                let error_code = matches!(error, OrbitError::WorkerContainmentUnavailable { .. })
                    .then_some(WORKER_CONTAINMENT_UNAVAILABLE_ERROR_CODE);
                log_best_effort(
                    "finalize startup failure",
                    &run.run_id,
                    super::worker::finalize_pipeline_worker_startup_failure(
                        rt, &run, &message, error_code, actor,
                    ),
                );
                return Err(error);
            }
            Ok(ChildSubmission::Submitted(PipelineInvokeResult {
                run_id: run.run_id.clone(),
                job_name: job_name.to_string(),
                submitted_at: submitted_at.to_rfc3339(),
                queued,
                queue_position,
            }))
        })();
        if let Err(error) = &delivered
            && !existing_automation_run
        {
            // A no-op when the spawn branch already terminalized the run.
            log_best_effort(
                "finalize startup failure",
                &run.run_id,
                super::worker::finalize_pipeline_worker_startup_failure(
                    rt,
                    &run,
                    &error.to_string(),
                    None,
                    actor,
                ),
            );
        }
        delivered
    })();

    if let Some(plan) = resume {
        log_best_effort(
            "record resume submission audit",
            result
                .as_ref()
                .ok()
                .and_then(ChildSubmission::run_id)
                .unwrap_or_default(),
            record_pipeline_audit(
                rt.stored(),
                "pipeline.resume",
                result.as_ref().ok().and_then(ChildSubmission::run_id),
                actor,
                match &result {
                    Ok(_) => AuditEventStatus::Success,
                    Err(_) => AuditEventStatus::Failure,
                },
                json!({
                    "actor": actor,
                    "job_name": job_name,
                    "source_run_id": plan.source.run_id,
                    "attempt": plan.attempt,
                    "resumed_from_checkpoints": plan.resume_state.is_some(),
                    "checkpoint_batch_id": plan.checkpoint_batch_id,
                    "run_id": result.as_ref().ok().and_then(ChildSubmission::run_id),
                }),
                result.as_ref().err().map(|error| error.to_string()),
            ),
        );
    }

    result
}

/// Durably pin a submitted run's job definition next to the run record.
/// Freeze an admitted execution of a job with auto-task steps
/// (ORB-20158): pin the definition it runs as its snapshot, a catalog
/// one included, and record its checkpoint. A resume keeps the frozen
/// definition and checkpoint its source left.
fn freeze_auto_task_submission(
    rt: &Run,
    run_id: &str,
    definition: &SubmittedDefinition<'_>,
    catalog_path: Option<&Path>,
    spec: &JobV2,
    submitted_at: chrono::DateTime<Utc>,
) -> Result<(), OrbitError> {
    if let Some(checkpoint) = read_run_state(rt.stored(), run_id)?.and_then(|state| state.auto_task)
    {
        return write_run_definition_snapshot(rt.base(), run_id, &checkpoint.frozen_job);
    }
    let yaml = match (definition, catalog_path) {
        (SubmittedDefinition::Snapshot { yaml, .. }, _) => (*yaml).to_string(),
        (SubmittedDefinition::Catalog, Some(path)) => {
            let yaml = std::fs::read_to_string(path).map_err(|error| {
                OrbitError::Io(format!("read job definition {}: {error}", path.display()))
            })?;
            // The file must still be the definition admission checked.
            if load_job_asset(&yaml).ok().map(|asset| asset.spec).as_ref() != Some(spec) {
                return Err(OrbitError::InvalidInput(format!(
                    "job definition {} changed while it was admitted; nothing was submitted",
                    path.display()
                )));
            }
            write_run_definition_snapshot(rt.base(), run_id, &yaml)?;
            yaml
        }
        (SubmittedDefinition::Catalog, None) => {
            return Err(OrbitError::Execution(
                "an auto-task job admitted from the catalog has no definition file".into(),
            ));
        }
    };
    JobAutoTask(rt).freeze_job_auto_task_run(run_id, &yaml, submitted_at)
}

/// Refuse to start a task an auto-task job step minted while its step no
/// longer admits it. A task that does not resolve is left to the
/// submission's own checks to report.
fn refuse_step_bound_start(rt: &Run, task_id: &str) -> Result<(), OrbitError> {
    let Ok(task) = task::get_task(rt.stored(), task_id) else {
        return Ok(());
    };
    match JobAutoTask(rt)
        .step_bound_start_hold(&task, &|| task::get_task_history(rt.stored(), task_id))
    {
        Some(hold) => Err(OrbitError::InvalidInput(format!(
            "{task_id} is held: {hold}; nothing was submitted"
        ))),
        None => Ok(()),
    }
}

pub(crate) fn write_run_definition_snapshot(
    rt: &Base,
    run_id: &str,
    yaml: &str,
) -> Result<(), OrbitError> {
    let dir = rt.paths().job_runs_dir.clone();
    let path = run_definition_snapshot_path(&dir, run_id)?;
    atomic_write_text(&path, yaml).map_err(|error| {
        OrbitError::Io(format!(
            "write job run definition snapshot '{}': {error}",
            path.display()
        ))
    })
}

/// [ORB-10965] Record a duplicate Start that was dropped without a second
/// execution.
///
/// Delivery is at-least-once, so losing the Start race is an expected
/// outcome, not a fault: it is logged and audited as its own event and the
/// worker returns successfully, leaving the run's real state to the worker
/// that does own it.
pub(super) fn record_deduplicated_start(
    rt: &Base,
    run: &JobRun,
    reason: &str,
) -> Result<(), OrbitError> {
    tracing::info!(
        target: "orbit.core.job_run",
        run_id = %run.run_id,
        job_id = %run.job_id,
        attempt = run.attempt,
        reason,
        "duplicate job run start delivery deduplicated; the incumbent \
         owner keeps execution authority",
    );
    crate::runtime::record_event(
        rt,
        OrbitEvent::JobRunStartDeduplicated {
            job_id: run.job_id.clone(),
            run_id: run.run_id.clone(),
            attempt: run.attempt,
            reason: reason.to_string(),
        },
    )
}

pub(crate) fn record_run_trigger(
    rt: &Stored,
    run_id: &str,
    trigger: &JobRunTrigger,
) -> Result<(), OrbitError> {
    rt.stores()
        .jobs()
        .update_run_state(run_id, &mut |_, state| {
            if state.trigger.is_none() {
                state.trigger = Some(trigger.clone());
            }
            Ok(())
        })?;
    Ok(())
}

/// [ORB-14777] Record which pass-listed variables and crew `env` sources
/// this submitting process does not hold, so `run show` and the dashboard
/// explain a worker that fell back to another login or a crew that was
/// excluded. Writes nothing when none are unset.
fn record_run_env_pass_unset(rt: &Run, run_id: &str) -> Result<(), OrbitError> {
    let unset = rt.base().unset_env_pass_names();
    let crew_unset = super::claude_credential::unset_crew_env(rt);
    if unset.is_empty() && crew_unset.is_empty() {
        return Ok(());
    }
    rt.stored()
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |_, state| {
            state.env_pass_unset = unset.clone();
            state.crew_env_unset = crew_unset.clone();
            Ok(())
        })?;
    Ok(())
}

pub(super) fn pipeline_run_is_runnable(
    runs: &[JobRun],
    run_id: &str,
    max_active_runs: u32,
) -> bool {
    runs.iter().any(|run| run.run_id == run_id)
        && pipeline_run_queue_position(runs, run_id, max_active_runs).is_none()
}

/// The run's one-based place among those waiting for the job's
/// `max_active_runs`, or `None` when it may execute now. A ceiling of `0` is
/// no ceiling: nothing ever waits.
pub(crate) fn pipeline_run_queue_position(
    runs: &[JobRun],
    run_id: &str,
    max_active_runs: u32,
) -> Option<usize> {
    if max_active_runs == 0 {
        return None;
    }
    queue_order(runs)
        .iter()
        .position(|run| run.run_id == run_id)
        .and_then(|index| (index + 1).checked_sub(max_active_runs as usize))
        .filter(|position| *position > 0)
}

/// An earlier run the scheduler holds `run_id` behind: the head of the
/// queue, or `None` when the run may execute now. Every run ahead of a
/// waiting run counts against the ceiling, so the head is one of them.
pub(crate) fn pipeline_run_blocker<'a>(
    runs: &'a [JobRun],
    run_id: &str,
    max_active_runs: u32,
) -> Option<&'a JobRun> {
    pipeline_run_queue_position(runs, run_id, max_active_runs)?;
    queue_order(runs)
        .into_iter()
        .next()
        .filter(|head| head.run_id != run_id)
}

/// The order the job's queue starts runs in.
fn queue_order(runs: &[JobRun]) -> Vec<&JobRun> {
    let mut ordered: Vec<&JobRun> = runs.iter().collect();
    ordered.sort_by(|left, right| {
        left.scheduled_at
            .cmp(&right.scheduled_at)
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.run_id.cmp(&right.run_id))
    });
    ordered
}

fn input_hash(input: &Value) -> String {
    let mut identity = input.clone();
    identity.sort_all_objects();
    let encoded = serde_json::to_vec(&identity).unwrap_or_default();
    sha256_hex(&encoded)
}
