//! Job dispatch's side of the task-owned run-read port [ORB-17936].

use orbit_common::OrbitError;
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::{
    self, DeliveryRefusal, JobRun, PipelineState, RunCompletion, RunDeliveryObservation,
    is_claimed_run, run_completion,
};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

use super::TaskPort;
#[cfg(unix)]
use crate::app::run::active_cancellation_request;
use crate::app::run::delivery_attention;
use crate::app::run::delivery_attention_map;
use crate::app::run::escalation_triage_eligibility_json;
use crate::app::run::footprint_held_settlement_source;
use crate::app::run::get_job_run_backend;
use crate::app::run::handed_back_hold;
use crate::app::run::has_kept_publication;
use crate::app::run::held_refusal;
use crate::app::run::job_run_stage;
use crate::app::run::job_run_worktree;
use crate::app::run::local_run_branches;
use crate::app::run::newest_delivery_run;
use crate::app::run::newest_single_task_delivery_run;
use crate::app::run::observe_task_delivery;
use crate::app::run::pr_auto_fix_spent;
use crate::app::run::read_run_state;
use crate::app::run::read_run_state_json;
use crate::app::run::read_run_states_exact;
use crate::app::run::show_job_run_observed;
use crate::app::run::task_port::why_stuck::attach_why_stuck;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness, running_run_has_verified_owner};
use crate::app::task::{
    DeliveryAttentionRead, DeliveryCompletion, TaskPageRunReads, TaskRow, TaskRunReadPort,
};
use crate::runtime::run_input::carried_task_ids;

impl TaskRunReadPort for TaskPort<'_> {
    fn observed_job_run(&self, run_id: &str) -> Result<JobRun, OrbitError> {
        show_job_run_observed(self.0.stored(), run_id)
    }

    fn run_owner_verified(&self, run: &JobRun) -> bool {
        running_run_has_verified_owner(run)
    }

    fn run_owner_stopped(&self, run: &JobRun) -> bool {
        run_owner_liveness(run) == RunOwnerLiveness::Stopped
    }

    fn run_cancellation_pending(&self, run_id: &str) -> Result<bool, OrbitError> {
        #[cfg(unix)]
        {
            active_cancellation_request(self.0.stored().stores().host_store(), run_id)
                .map(|request| request.is_some())
        }
        #[cfg(not(unix))]
        {
            let _ = run_id;
            Ok(false)
        }
    }

    fn stored_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError> {
        get_job_run_backend(self.0.stored(), run_id)
    }

    fn stored_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError> {
        read_run_state(self.0.stored(), run_id)
    }

    fn stored_run_states_exact(
        &self,
        run_ids: &[String],
    ) -> Result<HashMap<String, Option<PipelineState>>, OrbitError> {
        read_run_states_exact(self.0.stored(), run_ids)
    }

    fn delivery_observation(
        &self,
        task_id: &str,
        run_id: Option<&str>,
    ) -> Result<RunDeliveryObservation, OrbitError> {
        observe_task_delivery(self.0, task_id, run_id)
    }

    fn delivery_completion(&self, task_id: &str) -> Result<DeliveryCompletion, OrbitError> {
        let Some(run) = newest_single_task_delivery_run(self.0.stored(), task_id)? else {
            return Ok(DeliveryCompletion::NotAuthorized);
        };
        let authorized = run
            .input
            .as_ref()
            .is_some_and(|input| run_completion(input) == Some(RunCompletion::Done));
        let mut needs_passed_check = false;
        let eligible = match run.state {
            workflow::JobRunState::Pending
            | workflow::JobRunState::Running
            | workflow::JobRunState::Retrying => return Ok(DeliveryCompletion::Live),
            workflow::JobRunState::Success => true,
            workflow::JobRunState::Held => {
                let refusal = self
                    .0
                    .stored()
                    .stores()
                    .jobs()
                    .get_job_run(&run.run_id)?
                    .as_ref()
                    .and_then(held_refusal);
                // [ORB-26389] A held run never merges on the hold's own
                // missing evidence: a later read must show a required check
                // passed on the head, not merely none failed or pending. A
                // head whose required checks have not started (or a repository
                // whose read reports none required) reads as no blocker at
                // all, which merged a held pull request before its CI ran.
                if authorized
                    && refusal == Some(DeliveryRefusal::CompletionHeld)
                    && !run.input.as_ref().is_some_and(is_claimed_run)
                {
                    return Ok(DeliveryCompletion::RuleHeld(run.run_id));
                }
                needs_passed_check = true;
                // [`DeliveryRefusal::TaskHeld`]: the owner pass waits out the
                // hold and then judges the pull request anew.
                refusal.is_some_and(|refusal| {
                    refusal == DeliveryRefusal::TaskHeld || handed_back_hold(refusal)
                })
            }
            _ => false,
        };
        Ok(match (authorized, eligible) {
            (true, true) => DeliveryCompletion::Authorized {
                claimed: run.input.as_ref().is_some_and(is_claimed_run),
                run_id: run.run_id,
                needs_passed_check,
            },
            (true, false) => DeliveryCompletion::Stopped,
            (false, _) => DeliveryCompletion::NotAuthorized,
        })
    }

    fn delivery_run_authorized_completion(&self, task_id: &str) -> Result<bool, OrbitError> {
        let Some(run) = newest_delivery_run(self.0.stored(), task_id)? else {
            return Ok(false);
        };
        let live = matches!(
            run.state,
            workflow::JobRunState::Pending
                | workflow::JobRunState::Running
                | workflow::JobRunState::Retrying
        );
        let authorized = run
            .input
            .as_ref()
            .is_some_and(|input| run_completion(input) == Some(RunCompletion::Done));
        Ok(live || authorized)
    }

    fn delivery_run_task_ids(&self, task_id: &str) -> Result<BTreeSet<String>, OrbitError> {
        let run = newest_delivery_run(self.0.stored(), task_id)?;
        Ok(run
            .and_then(|run| run.input)
            .map(|input| carried_task_ids(&input).into_iter().collect())
            .unwrap_or_default())
    }

    fn pr_repairs_spent(
        &self,
        history: &[TaskHistoryEntry],
        pr_number: &str,
    ) -> Result<u32, OrbitError> {
        pr_auto_fix_spent(history, pr_number)
    }

    fn current_publication_run_digest(
        &self,
        task: &Task,
        publisher: Option<&str>,
    ) -> Result<Option<blake3::Hash>, OrbitError> {
        let Some(run_id) = task.job_run_id.as_deref() else {
            return Ok(None);
        };
        let jobs = self.0.stored().stores().jobs();
        let Some(run) = jobs.get_job_run(run_id)? else {
            return Ok(None);
        };
        let footprint_adopted = publisher.filter(|id| *id != run_id).is_some_and(|pub_id| {
            footprint_held_settlement_source(self.0.host(), &run)
                .ok()
                .flatten()
                .as_deref()
                == Some(pub_id)
        });
        let expected_newest = if footprint_adopted {
            run_id
        } else {
            publisher.unwrap_or(run_id)
        };
        // One indexed row per delivery job, including stopped successors
        // whose submission never changed the task's run binding.
        for job in workflow::DELIVERY_LEAF_JOBS {
            let newest = jobs.list_job_runs_filtered(&JobRunQuery {
                job_id: Some((*job).to_string()),
                task_id: Some(task.id.clone()),
                created_since: Some(run.created_at),
                limit: Some(1),
                include_steps: false,
                ..Default::default()
            })?;
            if (*job == workflow::TASK_PR_PIPELINE_JOB && newest.is_empty())
                || newest
                    .first()
                    .is_some_and(|latest| latest.run_id != expected_newest)
            {
                return Ok(None);
            }
        }
        let Some(state) = read_run_state_json(self.0.stored(), run_id)? else {
            return Ok(None);
        };
        let mut digest = blake3::Hasher::new();
        let run = serde_json::to_vec(&run).map_err(|error| {
            OrbitError::Store(format!("could not encode publication run: {error}"))
        })?;
        digest.update(&run);
        digest.update(state.as_bytes());
        if let Some(retry) = publisher.filter(|id| *id != run_id) {
            let Some(run) = jobs.get_job_run(retry)? else {
                return Ok(None);
            };
            let Some(state) = read_run_state_json(self.0.stored(), retry)? else {
                return Ok(None);
            };
            digest.update(&serde_json::to_vec(&run).map_err(|error| {
                OrbitError::Store(format!("could not encode publication retry: {error}"))
            })?);
            digest.update(state.as_bytes());
        }
        Ok(Some(digest.finalize()))
    }

    fn has_kept_publication(&self, task: &Task) -> Result<bool, OrbitError> {
        has_kept_publication(self.0, task)
    }

    fn task_page_run_reads(&self, rows: &[TaskRow]) -> Result<TaskPageRunReads, OrbitError> {
        Ok(TaskPageRunReads {
            delivery_attention: delivery_attention_map(self.0.host(), rows.iter())?,
            run_branches: local_run_branches(self.0.stored(), rows.iter()),
        })
    }

    fn attach_task_run_detail(
        &self,
        row: &TaskRow,
        detail: &mut Map<String, Value>,
    ) -> Result<(), OrbitError> {
        if let Some(triage) = escalation_triage_eligibility_json(self.0, row)? {
            detail.insert("escalation_triage".to_string(), triage);
        }
        // Detail-only: the stage reads the run and its audit trail, which
        // list rows never pay for.
        match job_run_stage(self.0, row) {
            Ok(Some(stage)) => {
                detail.insert("job_run_stage".to_string(), stage);
            }
            Ok(None) => {}
            Err(error) if is_unreadable_agent_response(&error) => {
                tracing::warn!(
                    task_id = %row.task.id, run_id = ?row.task.job_run_id, %error,
                    "task run stage unavailable"
                );
                detail.insert(
                    "job_run_stage_error".to_string(),
                    serde_json::json!({
                        "run_id": row.task.job_run_id,
                        "error": "The linked run's stage is unavailable."
                    }),
                );
            }
            Err(error) => return Err(error),
        }
        if let Some(worktree) = job_run_worktree(self.0.stored(), row)? {
            detail.insert("job_run_worktree".to_string(), worktree);
        }
        Ok(())
    }

    fn attach_why_stuck(
        &self,
        row: &TaskRow,
        detail: &mut Map<String, Value>,
    ) -> Result<(), OrbitError> {
        attach_why_stuck(self.0, row, detail)
    }

    fn task_row_delivery_attention(
        &self,
        row: &TaskRow,
    ) -> Result<DeliveryAttentionRead, OrbitError> {
        delivery_attention(self.0.host(), row)
    }
}

fn is_unreadable_agent_response(error: &OrbitError) -> bool {
    matches!(error, OrbitError::Store(message) if message.contains("invalid agent_response_json:"))
}
