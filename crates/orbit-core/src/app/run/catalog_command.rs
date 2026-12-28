//! Rows of the dashboard's run lists.

use orbit_common::governance::authorization::{
    DASHBOARD_AUTO_DRAIN_APPROVE_PROPOSED, DASHBOARD_AUTO_DRAIN_AUTO_FIX,
    DASHBOARD_AUTO_DRAIN_COMPLETE, DASHBOARD_AUTO_DRAIN_MODE, DASHBOARD_JOB_RUN, GovernedOperation,
};
use orbit_types::workflow::{JobRunTrigger, RunCompletion, run_completion};
use serde_json::Value;
use std::collections::BTreeMap;

use super::lineage::add_run_lineage;
use super::task_labels::{add_tasks, task_titles};
use super::{Command, Operation};
use crate::app::run::count_job_runs_observed;
use crate::app::run::job_failure_streaks;
use crate::app::run::list_job_catalog_with_last_run;
use crate::app::run::list_job_runs;
use crate::app::run::list_job_runs_observed;
use crate::app::run::read_job_run_list_states;
use crate::app::run::show_job_run;
use crate::app::run::submit_no_input_catalog_job_run;
use crate::app::run::submit_resume_run;
use crate::app::run::{JOB_FAILURE_STREAK_WARN, JobFailureStreak, JobRunListParams};
use crate::app::run::{JobCatalogEntry, JobCatalogFilter};
use crate::app::run::{
    JobRunProjectionEvidence, JobRunProjectionProfile, SubmissionKind, SubmissionNotices,
    project_job_run, submission_notices,
};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::{JobRun, OrbitError, PipelineInvokeResult};

pub struct JobRunsPage {
    pub items: Vec<Value>,
    pub total: u64,
    pub running: Option<Vec<Value>>,
}

/// Catalog entries with their latest runs and consecutive failures.
pub struct JobCatalog {
    pub rows: Vec<(JobCatalogEntry, Option<JobRun>)>,
    pub streaks: Vec<JobFailureStreak>,
}

impl Command<'static, JobCatalog> {
    /// Read the catalog with each job’s failure streak.
    pub fn catalog_with_streaks() -> Self {
        Self::new(
            Operation::command("job", "catalog-with-streaks"),
            move |core| {
                let runtime = core.run()?;
                let rows =
                    list_job_catalog_with_last_run(runtime.host(), true, JobCatalogFilter::All)?;
                let job_ids: Vec<String> =
                    rows.iter().map(|(entry, _)| entry.job_id.clone()).collect();
                let streaks = job_failure_streaks(runtime, &job_ids)?;
                Ok(JobCatalog { rows, streaks })
            },
        )
    }
}

impl<'a> Command<'a, (u32, Vec<JobFailureStreak>)> {
    /// Read failure streaks for manually runnable jobs.
    pub fn failure_streaks() -> Self {
        Self::new(Operation::command("job", "failure-streaks"), move |core| {
            let runtime = core.run()?;
            let threshold = JOB_FAILURE_STREAK_WARN;
            let job_ids: Vec<String> =
                list_job_catalog_with_last_run(runtime.host(), true, JobCatalogFilter::All)?
                    .into_iter()
                    .filter(|(entry, _)| entry.supports_no_input_submission())
                    .map(|(entry, _)| entry.job_id)
                    .collect();
            let failing = job_failure_streaks(runtime, &job_ids)?
                .into_iter()
                .filter(|streak| streak.count >= threshold as usize)
                .collect::<Vec<_>>();
            Ok((threshold, failing))
        })
    }
}

impl<'a> Command<'a, JobRunsPage> {
    /// Read a bounded run page and its optional running companion after one reconciliation.
    pub fn job_page(params: JobRunListParams, running: Option<JobRunListParams>) -> Self {
        Self::new(Operation::command("job", "job-page"), move |core| {
            let rt = core.run()?;
            let runs = list_job_runs(rt, params.clone())?;
            let total = count_job_runs_observed(rt.stored(), params)?;
            let items = run_list_rows(rt.stored(), &runs, &task_titles(rt.stored(), &runs)?);
            let running = running
                .map(|params| -> Result<_, OrbitError> {
                    let runs = list_job_runs_observed(rt.host(), params)?;
                    Ok(run_list_rows(
                        rt.stored(),
                        &runs,
                        &task_titles(rt.stored(), &runs)?,
                    ))
                })
                .transpose()?;
            Ok(JobRunsPage {
                items,
                total,
                running,
            })
        })
    }
}

/// Workspace-specific projection of the runs that survive a fleet-wide merge.
pub struct FleetProjection {
    runtime: Run,
    titles: BTreeMap<String, String>,
}

impl FleetProjection {
    pub fn rows(&self, runs: &[JobRun]) -> Vec<Value> {
        run_list_rows(self.runtime.stored(), runs, &self.titles)
    }
}

pub struct FleetCandidates {
    pub runs: Vec<JobRun>,
    pub total: u64,
    pub projection: FleetProjection,
}

impl<'a> Command<'a, Vec<Result<FleetCandidates, OrbitError>>> {
    /// Collect the bounded candidate pages before the fleet merge.
    pub fn fleet_candidates(params: JobRunListParams, others: &'a [&'a crate::Core]) -> Self {
        Self::new(
            Operation::command("job", "fleet-candidates"),
            move |first| {
                Ok(super::port::fleet::read(first, others, |rt| {
                    let runs = list_job_runs_observed(rt.host(), params.clone())?;
                    let total = count_job_runs_observed(
                        rt.stored(),
                        JobRunListParams {
                            limit: None,
                            ..params.clone()
                        },
                    )?;
                    let titles = task_titles(rt.stored(), &runs)?;
                    Ok(FleetCandidates {
                        runs,
                        total,
                        projection: FleetProjection {
                            runtime: rt.clone(),
                            titles,
                        },
                    })
                }))
            },
        )
    }
}

impl<'a> Command<'a, Result<PipelineInvokeResult, OrbitError>> {
    /// Resume a run. The resumed run inherits its source's input, so each
    /// governed control that input carries is a requirement, in the order
    /// starting a drain declares them. Only the run's record can say which it
    /// carries, so the flow asks once it has read the run. The inner result
    /// is the submission's.
    pub fn resume_dashboard(id: &'a str, claim: Option<&'a str>) -> Self {
        Self::new(Operation::command("job", "resume-dashboard"), move |core| {
            let rt = core.run()?;
            let source = show_job_run(rt, id)?;
            let input = source.input.as_ref().unwrap_or(&Value::Null);
            Ok(super::exec(
                core,
                Command::new(
                    Operation::dashboard_read("job", "resume-authority")
                        .requires_if(
                            run_completion(input) == Some(RunCompletion::Done),
                            &DASHBOARD_AUTO_DRAIN_COMPLETE,
                        )
                        .requires_if(
                            carries_control(input, "approve_proposed"),
                            &DASHBOARD_AUTO_DRAIN_APPROVE_PROPOSED,
                        )
                        .requires_if(
                            carries_control(input, "auto_fix"),
                            &DASHBOARD_AUTO_DRAIN_AUTO_FIX,
                        )
                        .requires_if(
                            carries_explicit_concurrency_mode(input),
                            &DASHBOARD_AUTO_DRAIN_MODE,
                        ),
                    move |_| Ok(submit_resume_run(rt, id, Some("dashboard"), claim)),
                ),
            )?
            .value)
        })
    }
}

impl<'a> Command<'a, Result<(PipelineInvokeResult, SubmissionNotices), String>> {
    /// Submit a catalog job. The session is admitted before an invalid id is
    /// reported, which is the inner error.
    pub fn submit_catalog_job(id: Result<&'a str, String>) -> Self {
        Self::new(
            Operation::command("job", "submit-catalog-job").requires(&DASHBOARD_JOB_RUN),
            move |core| {
                let id = match id {
                    Ok(id) => id,
                    Err(message) => return Ok(Err(message)),
                };
                let runtime = core.run()?;
                let invoke = submit_no_input_catalog_job_run(
                    runtime,
                    id,
                    Some("dashboard"),
                    orbit_types::workflow::JobRunTrigger::dashboard(),
                )?;
                let notices = submission_notices(runtime, SubmissionKind::Job);
                Ok(Ok((invoke, notices)))
            },
        )
    }
}

impl<'a> Command<'a, Value> {
    /// Project repair readiness under the caller's own dashboard authority.
    pub fn task_pr_auto_fix_readiness(task_id: &'a str) -> Self {
        Self::new(
            Operation::dashboard_read("run", "task-pr-auto-fix-readiness"),
            move |core| {
                if let Err(denial) = holds(core, &DASHBOARD_AUTO_DRAIN_AUTO_FIX) {
                    return Ok(serde_json::json!({
                        "authorized": false, "available": false, "reason": "not_authorized",
                        "detail": denial.to_string(), "pr_number": null, "blocker": null,
                        "hold_code": null, "head_sha": null,
                    }));
                }
                let completion_done = holds(core, &DASHBOARD_AUTO_DRAIN_COMPLETE).is_ok();
                let mut readiness =
                    super::task_pr_auto_fix_readiness(core.run()?, task_id, completion_done)?;
                readiness["authorized"] = serde_json::json!(true);
                Ok(readiness)
            },
        )
    }
}

impl<'a> Command<'a, Result<Value, super::TaskAutoFixError>> {
    /// Start a task's PR repair with the caller's completion authority.
    pub fn start_task_pr_auto_fix(
        task_id: Result<&'a str, String>,
        actor: Option<&'a str>,
    ) -> Self {
        Self::new(
            Operation::command("run", "task-pr-auto-fix").requires(&DASHBOARD_AUTO_DRAIN_AUTO_FIX),
            move |core| {
                let task_id = task_id.map_err(OrbitError::InvalidInput)?;
                let completion_done = holds(core, &DASHBOARD_AUTO_DRAIN_COMPLETE).is_ok();
                Ok(super::start_task_pr_auto_fix(
                    core.run()?,
                    task_id,
                    completion_done,
                    actor,
                ))
            },
        )
    }
}

impl<'a> Command<'a, Result<super::TaskPilotSubmission, super::TaskPilotSubmitError>> {
    /// Submit a dashboard task pilot after admission.
    pub fn submit_task_pilot(
        task_id: Result<&'a str, String>,
        actor: Option<&'a str>,
        trigger: JobRunTrigger,
    ) -> Self {
        Self::new(
            Operation::command("run", "task-pilot").requires(&DASHBOARD_JOB_RUN),
            move |core| {
                let task_id = task_id.map_err(OrbitError::InvalidInput)?;
                Ok(super::submit_explicit_task_pilot(
                    core.run()?,
                    task_id,
                    actor,
                    trigger,
                ))
            },
        )
    }
}

impl<'a> Command<'a, Result<PipelineInvokeResult, super::EscalationTriageSubmitError>> {
    /// Submit dashboard escalation triage after admission.
    pub fn submit_escalation_triage(
        task_id: Result<&'a str, String>,
        actor: Option<&'a str>,
        trigger: JobRunTrigger,
    ) -> Self {
        Self::new(
            Operation::command("run", "escalation-triage").requires(&DASHBOARD_JOB_RUN),
            move |core| {
                let task_id = task_id.map_err(OrbitError::InvalidInput)?;
                Ok(super::submit_explicit_escalation_triage(
                    core.run()?,
                    task_id,
                    actor,
                    trigger,
                ))
            },
        )
    }
}

/// Whether a run's input switches the control `key` on. Any value but an
/// absent, null or `false` one counts, so an odd value asks for authority.
fn carries_control(input: &Value, key: &str) -> bool {
    !matches!(
        input.get(key),
        None | Some(Value::Null | Value::Bool(false))
    )
}

/// Whether a run's input overrides the host's concurrency mode. A mode the
/// run captured from host configuration follows that configuration and
/// needs no authority.
fn carries_explicit_concurrency_mode(input: &Value) -> bool {
    carries_control(input, "auto_concurrency")
        && input.get("auto_concurrency_source").and_then(Value::as_str) != Some("configured")
}

/// Whether the caller holds `governed`, decided as a row-free nested command
/// so the refusal keeps the caller's own typed form and nothing is recorded.
fn holds(core: &crate::Core, governed: &'static GovernedOperation) -> Result<(), OrbitError> {
    super::exec(
        core,
        Command::new(
            Operation::dashboard_read("run", "task-pr-auto-fix-authority").requires(governed),
            |_| Ok(()),
        ),
    )
    .map(|_| ())
}

/// Project a run-list page: each run with its pipeline state, its tasks and
/// its dispatch lineage.
///
/// History names a cascaded failure's leaf from the shared row's
/// `root_cause` and groups a task's runs per attempt from `parent_run_id`.
/// When the states cannot be read, the rows keep their stateless shape
/// without `parent_run_id`, so History falls back to one group per task.
fn run_list_rows(
    runtime: &Stored,
    runs: &[JobRun],
    titles: &BTreeMap<String, String>,
) -> Vec<Value> {
    let states = read_job_run_list_states(runtime, runs)
        .inspect_err(|error| {
            tracing::warn!(%error, "run list omitted pipeline state and dispatch lineage");
        })
        .ok();

    let mut values = runs
        .iter()
        .map(|run| {
            let mut value = match &states {
                Some(states) => states.row(run),
                None => project_job_run(
                    run,
                    JobRunProjectionProfile::ListRow,
                    JobRunProjectionEvidence::default(),
                ),
            };
            add_tasks(&mut value, run, titles);
            value
        })
        .collect::<Vec<_>>();

    if let Some(states) = &states {
        add_run_lineage(runs, states, &mut values);
    }
    values
}
