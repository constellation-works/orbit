//! Run insertion: top-level, resume, keyed, automation and child admissions.
//!
//! Id allocation and the insert share one `Store::write` transaction
//! [ORB-12111]: two top-level submissions in the same minute compete for the
//! same sequence, and a candidate probed outside the write would let the loser
//! upsert over the sibling that committed first. Each admission's probe (live
//! lineage, retry key, automation key, parent admissions stop) commits with
//! its insert, so concurrent submitters from any process admit exactly one.

use chrono::{DateTime, Utc};
use orbit_common::process::build::current_orbit_build;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::JobRunRepository;
use orbit_store::contract::{
    ChildJobRunAdmissionOutcome, ChildJobRunAdmissionParams, KeyedJobRunAdmission,
    KeyedJobRunParams,
};
use orbit_types::workflow::{
    ChildDispatch, DeliveryRefusal, JobRun, JobRunState, PipelineState, RunIdRole,
};
use serde_json::Value;

use super::JobRuns;

/// One pending run's fields; everything else starts empty.
struct NewRun {
    run_id: String,
    job_id: String,
    attempt: u32,
    scheduled_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    input: Option<Value>,
    retry_source_run_id: Option<String>,
}

enum ResumeKind {
    Delivery,
    FreshSourceRepair,
    ClockContinuation,
}

impl JobRuns {
    pub fn insert_job_run(
        &self,
        job_id: &str,
        attempt: u32,
        scheduled_at: DateTime<Utc>,
        input: Option<Value>,
        retry_source_run_id: Option<String>,
    ) -> Result<JobRun, OrbitError> {
        orbit_common::fs::path::validate_single_path_component(job_id, "job")?;
        let created_at = Utc::now();
        self.store.write(|tx| {
            let runs = tx.job_run();
            let run = self.pending_run(NewRun {
                run_id: runs.next_id(RunIdRole::TopLevel, created_at)?,
                job_id: job_id.to_string(),
                attempt,
                scheduled_at,
                created_at,
                input,
                retry_source_run_id,
            });
            runs.put(
                &self.workspace_id,
                &run,
                self.initial_submission_state(&run).as_ref(),
            )?;
            if let Some(binding) = self.submission_binding_json()? {
                runs.put_binding(&self.workspace_id, &run.run_id, &binding)?;
            }
            Ok(run)
        })
    }

    /// Admit a resume of `retry_source_run_id` unless its retry lineage
    /// already has a live run.
    ///
    /// The lineage is the source's `retry_source_run_id` ancestors and every
    /// run descended from any of them: all of them reuse the same
    /// checkpointed worktree and task claims. When one is `pending`,
    /// `running` or `retrying`, this inserts nothing and fails with
    /// [`OrbitError::ResumeRunInFlight`] naming the oldest such run.
    ///
    /// With `reuses_delivery` it also applies
    /// [`Self::refuse_resume_past_task_hold`]: a run of the lineage can stop
    /// at a hold after the resume was planned.
    pub fn insert_resume_job_run(
        &self,
        job_id: &str,
        attempt: u32,
        scheduled_at: DateTime<Utc>,
        input: Option<Value>,
        retry_source_run_id: &str,
        reuses_delivery: bool,
    ) -> Result<JobRun, OrbitError> {
        let kind = if reuses_delivery {
            ResumeKind::Delivery
        } else {
            ResumeKind::FreshSourceRepair
        };
        self.insert_retry(
            job_id,
            attempt,
            scheduled_at,
            input,
            retry_source_run_id,
            kind,
        )
    }

    /// Check the owner clock's source before planning its merge checkpoint.
    pub fn check_clock_continuation(&self, job_id: &str, source: &str) -> Result<(), OrbitError> {
        require_clock_source(
            &self.store.read()?.job_run(),
            &self.workspace_id,
            job_id,
            source,
        )
    }

    /// Admit only the first continuation of the clock's verified merge checkpoint.
    /// This route is separate from manual resumes and fresh source repairs.
    pub fn insert_clock_continuation(
        &self,
        job_id: &str,
        attempt: u32,
        scheduled_at: DateTime<Utc>,
        input: Option<Value>,
        source: &str,
    ) -> Result<JobRun, OrbitError> {
        self.insert_retry(
            job_id,
            attempt,
            scheduled_at,
            input,
            source,
            ResumeKind::ClockContinuation,
        )
    }

    /// Refuse to resume `source_run_id` when a run of its retry lineage
    /// stopped at a task's hold. Each run of a lineage goes back to the same
    /// delivery, so resuming another one would pass that stop by. A lineage
    /// with a run that has no record refuses too: that run may have been the
    /// one that stopped.
    pub fn refuse_resume_past_task_hold(&self, source_run_id: &str) -> Result<(), OrbitError> {
        refuse_past_task_hold(
            &self.store.read()?.job_run(),
            &self.workspace_id,
            source_run_id,
        )
    }

    /// Resolve or admit a run submitted under a caller retry key.
    ///
    /// The key is the string `params.input[params.retry_key_field]`. Within
    /// the newest `params.scan_limit` runs of `params.job_id` (newest first),
    /// the first whose input carries the same key is returned as
    /// [`KeyedJobRunAdmission::Existing`] and nothing is written. Otherwise a
    /// fresh pending run is inserted and returned as
    /// [`KeyedJobRunAdmission::Admitted`]. A key older than the window is not
    /// recognized: the key is a retry handle, not a permanent constraint.
    pub fn insert_keyed_job_run(
        &self,
        params: &KeyedJobRunParams,
    ) -> Result<KeyedJobRunAdmission, OrbitError> {
        orbit_common::fs::path::validate_single_path_component(&params.job_id, "job")?;
        let key = params
            .input
            .get(&params.retry_key_field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "keyed job run input must carry a non-blank `{}`",
                    params.retry_key_field
                ))
            })?;
        let created_at = Utc::now();
        self.store.write(|tx| {
            let runs = tx.job_run();
            // The window uses the run list's default `created_at DESC,
            // run_id ASC` order. An unreadable input cannot carry the key; it
            // must not wedge every later submission of the job.
            let keyed = runs
                .list_keyed_window(&self.workspace_id, &params.job_id, params.scan_limit)?
                .into_iter()
                .find(|(_, input_json)| {
                    input_json
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .is_some_and(|input| {
                            input.get(&params.retry_key_field).and_then(Value::as_str) == Some(key)
                        })
                });
            if let Some((run_id, _)) = keyed {
                let run = runs
                    .get(&self.workspace_id, &run_id)?
                    .ok_or_else(|| OrbitError::Store("keyed run disappeared".into()))?;
                return Ok(KeyedJobRunAdmission::Existing(Box::new(run)));
            }
            let run = self.pending_run(NewRun {
                run_id: runs.next_id(RunIdRole::TopLevel, created_at)?,
                job_id: params.job_id.clone(),
                attempt: 1,
                scheduled_at: params.scheduled_at,
                created_at,
                input: Some(params.input.clone()),
                retry_source_run_id: None,
            });
            runs.put(
                &self.workspace_id,
                &run,
                self.initial_submission_state(&run).as_ref(),
            )?;
            if let Some(binding) = self.submission_binding_json()? {
                runs.put_binding(&self.workspace_id, &run.run_id, &binding)?;
            }
            Ok(KeyedJobRunAdmission::Admitted(Box::new(run)))
        })
    }

    /// Insert a run for a durable automation action key, or resolve the run
    /// already bound to it without writing that run. An existing key must
    /// name the same job and input. The outcome is decided inside the
    /// insertion transaction so callers can initialize only newly admitted
    /// runs.
    pub fn insert_automation_job_run(
        &self,
        job_id: &str,
        input: Value,
        key: &str,
    ) -> Result<KeyedJobRunAdmission, OrbitError> {
        orbit_common::fs::path::validate_single_path_component(job_id, "job")?;
        self.store.write(|tx| {
            let runs = tx.job_run();
            if let Some(id) = runs.get_automation_key(&self.workspace_id, key)? {
                let run = runs
                    .get(&self.workspace_id, &id)?
                    .ok_or_else(|| OrbitError::Store("automation run missing".into()))?;
                if run.job_id != job_id || run.input.as_ref() != Some(&input) {
                    return Err(OrbitError::InvalidInput(
                        "automation job key input changed".into(),
                    ));
                }
                return Ok(KeyedJobRunAdmission::Existing(Box::new(run)));
            }
            let now = Utc::now();
            let id = runs.next_id(RunIdRole::TopLevel, now)?;
            let run = self.pending_run(NewRun {
                run_id: id.clone(),
                job_id: job_id.into(),
                attempt: 1,
                scheduled_at: now,
                created_at: now,
                input: Some(input.clone()),
                retry_source_run_id: None,
            });
            let state = self
                .initial_submission_state(&run)
                .unwrap_or_else(|| PipelineState::new(id.clone(), job_id.into(), input));
            runs.put(&self.workspace_id, &run, Some(&state))?;
            if let Some(binding) = self.submission_binding_json()? {
                runs.put_binding(&self.workspace_id, &run.run_id, &binding)?;
            }
            runs.put_automation_key(&self.workspace_id, key, &id)?;
            Ok(KeyedJobRunAdmission::Admitted(Box::new(run)))
        })
    }

    /// [ORB-11310] Admit and link a child run unless its parent has stopped
    /// admissions.
    ///
    /// The parent-state read, the child insert with its initial state and the
    /// parent's dispatch checkpoint commit in one transaction. That commit is
    /// the cross-process linearization point shared with an admissions-stop
    /// update: a stop that commits first makes this return
    /// [`ChildJobRunAdmissionOutcome::AdmissionsStopped`], while a child that
    /// commits first is already linked when stop acknowledges.
    pub fn admit_child_job_run(
        &self,
        params: &ChildJobRunAdmissionParams,
    ) -> Result<ChildJobRunAdmissionOutcome, OrbitError> {
        orbit_common::fs::path::validate_single_path_component(&params.job_id, "job")?;
        self.store.write(|tx| {
            let runs = tx.job_run();
            let (parent_run_state, raw_parent_state) = runs
                .get_with_pipeline_state(&self.workspace_id, &params.parent_run_id)?
                .ok_or_else(|| {
                    OrbitError::not_found(NotFoundKind::JobRun, params.parent_run_id.clone())
                })?;
            if parent_run_state.is_terminal() {
                return Err(OrbitError::JobValidation(format!(
                    "parent job run '{}' is {parent_run_state}; a terminal run admits no further work",
                    params.parent_run_id
                )));
            }
            let raw_parent_state = raw_parent_state.ok_or_else(|| {
                OrbitError::JobValidation(format!(
                    "parent job run '{}' has no pipeline state; child admission cannot be guarded",
                    params.parent_run_id
                ))
            })?;
            let mut parent_state: PipelineState = serde_json::from_str(&raw_parent_state)
                .map_err(|error| {
                    OrbitError::Store(format!("invalid pipeline_state_json: {error}"))
                })?;
            if parent_state.admissions_stopped() {
                return Ok(ChildJobRunAdmissionOutcome::AdmissionsStopped);
            }

            let run_id = runs.next_id(RunIdRole::Child, params.scheduled_at)?;
            let run = self.pending_run(NewRun {
                run_id: run_id.clone(),
                job_id: params.job_id.clone(),
                attempt: params.attempt,
                scheduled_at: params.scheduled_at,
                created_at: Utc::now(),
                input: params.input.clone(),
                retry_source_run_id: None,
            });
            let child_state = PipelineState::new(
                run_id.clone(),
                params.job_id.clone(),
                params.input.clone().unwrap_or_else(|| serde_json::json!({})),
            );
            parent_state.record_child_dispatch(
                ChildDispatch::submitted(
                    run_id,
                    params.job_id.clone(),
                    params.action.clone(),
                    params.blocking,
                    false,
                    params.scheduled_at,
                )
                .with_parent_step_id(params.parent_step_id.clone()),
            );

            runs.put(&self.workspace_id, &run, Some(&child_state))?;
            if let Some(binding) = self.submission_binding_json()? {
                runs.put_binding(&self.workspace_id, &run.run_id, &binding)?;
            }
            let parent_state_json = serde_json::to_string(&parent_state)
                .map_err(|error| OrbitError::Store(format!("serialize pipeline state: {error}")))?;
            runs.put_pipeline_state_json(
                &self.workspace_id,
                &params.parent_run_id,
                &parent_state_json,
            )?;
            Ok(ChildJobRunAdmissionOutcome::Admitted(Box::new(run)))
        })
    }

    fn insert_retry(
        &self,
        job_id: &str,
        attempt: u32,
        scheduled_at: DateTime<Utc>,
        input: Option<Value>,
        retry_source_run_id: &str,
        kind: ResumeKind,
    ) -> Result<JobRun, OrbitError> {
        orbit_common::fs::path::validate_single_path_component(job_id, "job")?;
        let created_at = Utc::now();
        self.store.write(|tx| {
            let runs = tx.job_run();
            if let Some(run_id) =
                runs.get_live_in_lineage(&self.workspace_id, retry_source_run_id)?
            {
                return Err(OrbitError::ResumeRunInFlight {
                    source_run_id: retry_source_run_id.to_string(),
                    run_id,
                });
            }
            match kind {
                ResumeKind::Delivery => {
                    refuse_past_task_hold(&runs, &self.workspace_id, retry_source_run_id)?
                }
                ResumeKind::ClockContinuation => {
                    require_clock_source(&runs, &self.workspace_id, job_id, retry_source_run_id)?
                }
                ResumeKind::FreshSourceRepair => {}
            }
            let run = self.pending_run(NewRun {
                run_id: runs.next_id(RunIdRole::TopLevel, created_at)?,
                job_id: job_id.to_string(),
                attempt,
                scheduled_at,
                created_at,
                input,
                retry_source_run_id: Some(retry_source_run_id.to_string()),
            });
            runs.put(
                &self.workspace_id,
                &run,
                self.initial_submission_state(&run).as_ref(),
            )?;
            if let Some(binding) = self.submission_binding_json()? {
                runs.put_binding(&self.workspace_id, &run.run_id, &binding)?;
            }
            Ok(run)
        })
    }

    fn initial_submission_state(&self, run: &JobRun) -> Option<PipelineState> {
        let mut state = PipelineState::new(
            run.run_id.clone(),
            run.job_id.clone(),
            run.input.clone().unwrap_or_else(|| serde_json::json!({})),
        );
        state.trigger = Some(self.submission_trigger.clone()?);
        Some(state)
    }

    /// This handle's submission binding as the JSON its run's binding row
    /// stores, written in the run's insert transaction.
    fn submission_binding_json(&self) -> Result<Option<String>, OrbitError> {
        self.submission_binding
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| OrbitError::Store(format!("serialize run binding: {error}")))
    }

    fn pending_run(&self, new: NewRun) -> JobRun {
        JobRun {
            build: Some(current_orbit_build()),
            executed_on: self.executed_on.clone(),
            run_id: new.run_id,
            job_id: new.job_id,
            attempt: new.attempt,
            state: JobRunState::Pending,
            scheduled_at: new.scheduled_at,
            started_at: None,
            finished_at: None,
            duration_ms: None,
            created_at: new.created_at,
            pid: None,
            pid_start_time: None,
            input: new.input,
            retry_source_run_id: new.retry_source_run_id,
            knowledge_metrics: None,
            resolved_crew: None,
            crew_model: None,
            steps: Vec::new(),
        }
    }
}

// A sibling's hold gives no authority. The repository prefers the source
// itself when it matches. Another tick may already have finished a child.
fn require_clock_source<Access>(
    runs: &JobRunRepository<'_, Access>,
    workspace_id: &str,
    job_id: &str,
    source: &str,
) -> Result<(), OrbitError> {
    let held =
        runs.get_held_in_lineage(workspace_id, source, DeliveryRefusal::TaskHeld.error_code())?;
    if held.as_deref() != Some(source)
        || runs.get_missing_in_lineage(workspace_id, source)?.is_some()
        || runs
            .get(workspace_id, source)?
            .is_none_or(|run| run.job_id != job_id)
        || !runs.list_retries(workspace_id, source, 1)?.is_empty()
    {
        return Err(OrbitError::JobValidation(format!(
            "run '{source}' is not eligible for its first held delivery continuation"
        )));
    }
    Ok(())
}

fn refuse_past_task_hold<Access>(
    runs: &JobRunRepository<'_, Access>,
    workspace_id: &str,
    source_run_id: &str,
) -> Result<(), OrbitError> {
    let held = DeliveryRefusal::TaskHeld;
    if let Some(run_id) =
        runs.get_held_in_lineage(workspace_id, source_run_id, held.error_code())?
    {
        let stop = if run_id == source_run_id {
            format!("job run '{source_run_id}' stopped at a task's hold and cannot be resumed.")
        } else {
            format!(
                "job run '{source_run_id}' cannot be resumed: run '{run_id}' of the same \
                 delivery stopped at a task's hold."
            )
        };
        return Err(OrbitError::JobValidation(format!(
            "{stop} {}",
            held.operator_next_step(source_run_id)
        )));
    }
    if let Some(run_id) = runs.get_missing_in_lineage(workspace_id, source_run_id)? {
        return Err(OrbitError::JobValidation(format!(
            "job run '{source_run_id}' cannot be resumed: run '{run_id}' of its retry lineage \
             has no record, so a stop at a task's hold cannot be ruled out for this delivery"
        )));
    }
    Ok(())
}
