//! Owner admission retires sweep repairs only with positive, job-specific
//! evidence from the latest sweep of the integration branch.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_engine::ci_run_event::is_branch_event;
use orbit_store::contract::{JobRunQuery, TaskRow};
use orbit_types::task::{
    CI_FAILURE_KEY_TAG_PREFIX, CiFailureCheck, CiFailureIdentity, Task, TaskComment, TaskStatus,
};
use orbit_types::workflow::{
    BaseJobRuns, CI_EVIDENCE_SCHEMA_VERSION, CiEvidenceSnapshot, CiFailureRow,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::app::task::{self, SYSTEM_ACTOR_LABEL, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Stored;

pub(crate) const CI_FAILURE_TAG: &str = "ci-failure-sweep";

pub(crate) const RESOLVED_ELSEWHERE_EVENT: &str = "ci_failure_resolved_elsewhere";

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CiCompilerObservation {
    pub(crate) run_id: String,
    pub(crate) run_url: String,
    pub(crate) checkout: String,
    pub(crate) failure_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) check: Option<CiFailureCheck>,
}

pub(crate) struct CiSweepResolution {
    runs: BaseJobRuns,
    threshold: usize,
    sweep_run_id: String,
    observed_at: DateTime<Utc>,
}

impl CiSweepResolution {
    pub(crate) fn load(runtime: &Stored) -> Result<Option<Self>, OrbitError> {
        let threshold = runtime.base().settings().ci_sweep_resolution_runs() as usize;
        if threshold == 0 || runtime.task().held_by_owner() {
            return Ok(None);
        }
        let branch = runtime.base().workspace_base_branch();
        let latest = runtime
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some("ci_failure_sweep_pipeline".into()),
                limit: Some(8),
                include_steps: false,
                input_keys: Some(&["integration_branch"]),
                ..Default::default()
            })?;
        let Some(run) = latest.into_iter().find(|run| {
            run.input
                .as_ref()
                .and_then(|input| input["integration_branch"].as_str())
                == Some(branch)
        }) else {
            return Ok(None);
        };
        let Some(state) = runtime.stores().jobs().read_run_state(&run.run_id)? else {
            return Ok(None);
        };
        let Some(snapshot) = state
            .pipeline_step_output("collect")
            .and_then(|output| output.get("ci_evidence"))
            .filter(|value| value.is_object())
            .and_then(|value| CiEvidenceSnapshot::deserialize(value).ok())
        else {
            return Ok(None);
        };
        if snapshot.schema_version > CI_EVIDENCE_SCHEMA_VERSION {
            tracing::warn!(
                run_id = %run.run_id,
                observed_version = snapshot.schema_version,
                supported_version = CI_EVIDENCE_SCHEMA_VERSION,
                "ignoring newer CI evidence schema for sweep resolution"
            );
            return Ok(None);
        }
        if !snapshot.collected {
            return Ok(None);
        }
        let observed_at = snapshot
            .collected_at
            .as_deref()
            .and_then(|at| at.parse().ok());
        let runs = snapshot.base_job_runs.into_option().filter(|runs| {
            !runs.workflows.is_empty()
                && runs.branch == branch
                && !runs.tip.is_empty()
                && runs.workflows.values().flatten().all(|run| {
                    run.url.is_some()
                        && run.head_sha.is_some()
                        && run.created_at.as_ref().and_then(|at| at.utc()).is_some()
                })
        });
        Ok(runs.zip(observed_at).map(|(runs, observed_at)| Self {
            runs,
            threshold,
            sweep_run_id: run.run_id,
            observed_at,
        }))
    }

    pub(crate) fn archive_if_green(
        &self,
        runtime: &Stored,
        candidate: &Task,
        selecting_run: Option<&str>,
    ) -> Result<Option<Task>, OrbitError> {
        if !repair_candidate(candidate) {
            return Ok(None);
        }
        let mut archived = None;
        runtime
            .stores()
            .tasks()
            .with_unclaimed_task_write_lock(&candidate.id, &mut || {
                let row = task::get_task_row(runtime, &candidate.id)?;
                if repair_candidate(&row.task)
                    && row.task.created_at <= self.observed_at
                    && let Some((key, evidence)) = self.proof(runtime, &row)?
                    && task::live_local_run_owning_except(runtime, &candidate.id, selecting_run)?
                        .is_none()
                {
                    archived = Some(self.archive(runtime, &candidate.id, &key, &evidence)?);
                }
                Ok(())
            })?;
        Ok(archived)
    }

    fn archive(
        &self,
        runtime: &Stored,
        id: &str,
        key: &str,
        evidence: &[String],
    ) -> Result<Task, OrbitError> {
        runtime.ensure_coordination_task_write_permitted()?;
        let comment = format!(
            "Archived as resolved elsewhere. For failure key `{key}`, the CI sweep observed \
             {} consecutive passing runs for each affected job on `{}`. The latest run of \
             each workflow was on base commit `{}`. Sweep `{}` observed the base at {}.\n\n{}",
            self.threshold,
            self.runs.branch,
            self.runs.tip,
            self.sweep_run_id,
            self.observed_at,
            evidence.join("\n"),
        );
        runtime.stores().task_records().update(
            id,
            TaskRecordUpdateParams {
                actor: SYSTEM_ACTOR_LABEL.to_string(),
                status: Some(TaskStatus::Archived),
                status_event: Some(RESOLVED_ELSEWHERE_EVENT.to_string()),
                status_note: Some(format!(
                    "Resolved elsewhere in CI sweep {}",
                    self.sweep_run_id
                )),
                append_comments: vec![TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: SYSTEM_ACTOR_LABEL.to_string(),
                    message: comment,
                    operation_id: None,
                }],
                expected_status: Some(vec![TaskStatus::Backlog]),
                ..Default::default()
            },
        )
    }

    fn proof(
        &self,
        runtime: &Stored,
        row: &TaskRow,
    ) -> Result<Option<(String, Vec<String>)>, OrbitError> {
        let Some(identity) = CiFailureIdentity::from_history(&row.history).ok().flatten() else {
            return Ok(None);
        };
        if identity.failure_key.is_empty()
            || !row.task.tags.iter().any(|tag| {
                tag.strip_prefix(CI_FAILURE_KEY_TAG_PREFIX) == Some(&identity.failure_key)
            })
        {
            return Ok(None);
        }
        let mut checks = if identity.checks.is_empty() {
            let Some(legacy) = legacy_check(&row.task, &identity) else {
                return Ok(None);
            };
            vec![legacy]
        } else {
            // A cluster can contain multiple jobs or workflows. If any
            // supplying run lacked scope, the others cannot retire it.
            if !identity.sources.iter().all(|source| {
                identity.checks.iter().any(|check| {
                    source.run_id.parse() == Ok(check.run_id)
                        && source.job_id.parse() == Ok(check.job_id)
                })
            }) {
                return Ok(None);
            }
            identity.checks
        };
        let mut observations = BTreeMap::new();
        for file in row
            .artifacts
            .iter()
            .filter(|file| file.path.starts_with("ci-compiler-observations/"))
        {
            let observation =
                task::get_task_artifact(runtime, &row.task.id, &file.path)?.and_then(|artifact| {
                    serde_json::from_slice::<CiCompilerObservation>(&artifact.content).ok()
                });
            let Some(observation) = observation else {
                return Ok(None);
            };
            observations
                .entry((
                    observation.run_id,
                    observation.checkout,
                    observation.failure_key,
                ))
                .or_insert_with(BTreeSet::new)
                .extend(observation.check);
        }
        for observation in observations.into_values() {
            if observation.is_empty() {
                return Ok(None);
            }
            checks.extend(observation);
        }

        let mut evidence = BTreeSet::new();
        for check in checks {
            let Some(proof) = self.job_proof(&check) else {
                return Ok(None);
            };
            evidence.insert(proof);
        }
        Ok(Some((identity.failure_key, evidence.into_iter().collect())))
    }

    fn job_proof(&self, check: &CiFailureCheck) -> Option<String> {
        if check.branch != self.runs.branch {
            return None;
        }
        let runs = self
            .runs
            .workflows
            .get(&check.workflow)?
            .get(..self.threshold)?;
        if runs.first()?.head_sha.as_deref() != Some(self.runs.tip.as_str()) {
            return None;
        }
        let mut seen = BTreeSet::new();
        let mut passed = Vec::new();
        for run in runs {
            let created_at = run.created_at.as_ref()?.utc()?;
            let head_sha = run.head_sha.as_deref()?;
            let url = run.url.as_deref()?;
            if run.run_id == check.run_id
                || created_at <= check.created_at
                || created_at > self.observed_at
                || head_sha.is_empty()
                || url.is_empty()
                || !seen.insert(run.run_id)
            {
                return None;
            }
            let job_url = run.passed_jobs.get(&check.job)?;
            passed.push(format!("[run {} at `{}`]({job_url})", run.run_id, head_sha));
        }
        Some(format!(
            "- `{}` / `{}`: {}",
            check.workflow,
            check.job,
            passed.join(", ")
        ))
    }
}

pub(crate) fn repair_candidate(task: &Task) -> bool {
    task.status == TaskStatus::Backlog
        && task.tags.iter().any(|tag| tag == CI_FAILURE_TAG)
        && task
            .tags
            .iter()
            .any(|tag| tag.starts_with(CI_FAILURE_KEY_TAG_PREFIX))
}

/// Refuse a stale singular submission as well as one this check just closed.
pub(crate) fn refuse_resolved_repair(runtime: &Stored, id: &str) -> Result<(), OrbitError> {
    let Ok(candidate) = task::get_task(runtime, id) else {
        return Ok(());
    };
    if !candidate.tags.iter().any(|tag| tag == CI_FAILURE_TAG) {
        return Ok(());
    }
    let archived = if candidate.status == TaskStatus::Archived {
        task::get_task_history(runtime, id)?
            .iter()
            .rev()
            .find(|entry| entry.to_status == Some(TaskStatus::Archived))
            .is_some_and(|entry| entry.event == RESOLVED_ELSEWHERE_EVENT)
    } else if repair_candidate(&candidate)
        && let Some(resolution) = CiSweepResolution::load(runtime)?
    {
        resolution
            .archive_if_green(runtime, &candidate, None)?
            .is_some()
    } else {
        false
    };
    if archived {
        return Err(OrbitError::InvalidInput(format!(
            "{id} was archived as resolved elsewhere. No repair was submitted."
        )));
    }
    Ok(())
}

pub(crate) fn ci_failure_check(row: &CiFailureRow) -> Option<CiFailureCheck> {
    let job = row.failed_jobs.as_ref()?.first()?;
    let run = &row.run;
    let named = |value: Option<&str>| value.filter(|name| !name.is_empty()).map(str::to_owned);
    if !run.event.as_deref().is_some_and(is_branch_event)
        || run
            .actual_checkout_shas
            .as_ref()?
            .first()
            .map(String::as_str)
            != run.event_reported_head_sha.as_deref()
    {
        return None;
    }
    Some(CiFailureCheck {
        branch: named(run.head_branch.as_deref())?,
        workflow: named(run.workflow.as_deref())?,
        job: named(job.name.as_deref())?,
        run_id: run.run_id.as_u64()?,
        job_id: job.job_id.as_u64()?,
        created_at: run.created_at.as_deref()?.parse().ok()?,
    })
}

/// Older typed identities kept the supplying run and job IDs, with their
/// names in the original sweep brief. A single supplying job is unambiguous.
// compat-until: 2027-01-08 (f3e480fcd1, ORB-34704)
fn legacy_check(task: &Task, identity: &CiFailureIdentity) -> Option<CiFailureCheck> {
    let [source] = identity.sources.as_slice() else {
        return None;
    };
    let (_, brief) = task.description.split_once("\n## Failure\n\n")?;
    let (summary, runs) = brief.split_once("\n## Runs exhibiting this failure\n")?;
    let workflow = summary
        .lines()
        .next()?
        .strip_prefix("- Workflow: `")?
        .strip_suffix('`')?;
    let runs = runs.split("\n## ").next()?;
    let header = format!(" run `{}` (", source.run_id);
    let (_, run) = runs.split_once(&header)?;
    let (header, details) = run.split_once('\n')?;
    let (event, branch) = header.split_once(" on `")?;
    if !is_branch_event(event) {
        return None;
    }
    let (branch, _) = branch.split_once("`)")?;
    let job_id = format!("` (id `{}`): ", source.job_id);
    let job = details
        .lines()
        .take_while(|line| !line.starts_with("- "))
        .find_map(|line| {
            let (name, _) = line.strip_prefix("  - failed job `")?.split_once(&job_id)?;
            Some(name)
        })?;
    Some(CiFailureCheck {
        branch: branch.into(),
        workflow: workflow.into(),
        job: job.into(),
        run_id: source.run_id.parse().ok()?,
        job_id: source.job_id.parse().ok()?,
        created_at: task.created_at,
    })
}
