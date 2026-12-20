//! Run detail JSON and supplementary audit projections.

use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::app::run::activity_invocation_evidence;
use crate::app::run::get_job_runs_by_id;
use crate::app::run::read_run_state;
use crate::app::run::show_job_run;
use crate::app::run::{
    JobRunProjectionEvidence, JobRunProjectionProfile, RecordedJobRun,
    display_steps_with_agent_execution_to_json, project_job_run, run_display_steps,
};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::audit::run::{RunAuditView, RunProviderProcess};
use crate::{JobRun, NotFoundKind, OrbitError};

/// One lazy scan of a run's audit trail, shared by the steps and
/// provider-process halves of a single run-detail response.
///
/// The view is computed at most once: whichever half asks first pays for
/// the scan, and a failure is cached too, so an unreadable trail is not
/// scanned twice. Successful activity-level record steps need no audit
/// enrichment; failed steps share the scan for their structured diagnostic.
/// The terminal diagnostic also comes from this view. Nothing is cached across requests, so
/// provider-process liveness is still probed on every fetch.
struct LazyRunAuditView<'a> {
    runtime: &'a Stored,
    run_id: &'a str,
    cached: RefCell<Option<Result<RunAuditView, String>>>,
}

impl LazyRunAuditView<'_> {
    fn load_run_audit_view(&self) -> Result<RunAuditView, String> {
        let mut cached = self.cached.borrow_mut();
        if let Some(result) = cached.as_ref() {
            return result.clone();
        }
        let computed = self
            .runtime
            .collect_run_audit_view(self.run_id)
            .map_err(|error| error.to_string());
        *cached = Some(computed.clone());
        computed
    }
}

pub(super) fn job_run_detail_to_json(runtime: &Run, run: &JobRun) -> Value {
    // [ORB-10971] Read the run's pipeline state. This projection used to drop
    // it entirely, so the dashboard could not see the waiting reasons or the
    // child-dispatch lineage the CLI already showed.
    let run_id = run.run_id.as_str();
    let state = or_warn(
        read_run_state(runtime.stored(), run_id),
        run_id,
        "pipeline state",
    );
    let evidence = or_warn(
        activity_invocation_evidence(runtime.stored(), run_id),
        run_id,
        "invocation evidence",
    );
    let url = crate::runtime::run_permalink_url(runtime.stored(), run);
    let mut full = project_job_run(
        run,
        JobRunProjectionProfile::FullDetailSiblingSteps,
        JobRunProjectionEvidence {
            state: state.as_ref(),
            activity_evidence: Some(&evidence),
            url: url.as_deref(),
            ..JobRunProjectionEvidence::default()
        },
    );
    // Child dispatches persist lineage rather than task input. One
    // steps-free read covers every child. Only a non-terminal child is
    // reconciled, so a dead leaf does not stay running, and a row that
    // cannot be read still leaves that dispatch without state or labels.
    let child_ids = state
        .iter()
        .flat_map(|state| &state.child_dispatches)
        .map(|dispatch| dispatch.child_run_id.clone())
        .collect::<Vec<_>>();
    let children = load_child_runs(runtime, &child_ids);
    let titles = or_warn(
        super::task_labels::task_titles(
            runtime.stored(),
            std::iter::once(run).chain(children.values()),
        ),
        run_id,
        "task titles",
    );
    super::task_labels::add_tasks(&mut full, run, &titles);
    if let Some(dispatches) = full["child_dispatches"].as_array_mut() {
        for dispatch in dispatches {
            if let Some(child) = dispatch["child_run_id"]
                .as_str()
                .and_then(|id| children.get(id))
            {
                super::task_labels::add_tasks(dispatch, child, &titles);
                // A fire-and-forget dispatch can stay submitted forever. Its
                // checkpoint is lineage, not the child's current outcome.
                dispatch["state"] = json!(child.state);
                dispatch["started_at"] = json!(child.started_at);
                dispatch["finished_at"] = json!(child.finished_at);
                dispatch["duration_ms"] = json!(child.duration_ms);
            } else {
                dispatch["task_ids"] = Value::Null;
                dispatch["tasks"] = Value::Null;
                dispatch["state"] = Value::Null;
                dispatch["started_at"] = Value::Null;
                dispatch["finished_at"] = Value::Null;
                dispatch["duration_ms"] = Value::Null;
            }
        }
    }
    // The failure chain and the cancel record are detail-only. One response
    // carries both, so the page does not fetch each child to find the cause.
    super::failure::attach_run_failure_context(runtime, run, state.as_ref(), &mut full);
    let audit_view = LazyRunAuditView {
        runtime: runtime.stored(),
        run_id,
        cached: RefCell::new(None),
    };
    let steps = run_display_steps(run, || match audit_view.load_run_audit_view() {
        Ok(view) => view.steps,
        Err(error) => {
            tracing::warn!(run_id, section = "audit steps", %error, "run detail omitted a section");
            Vec::new()
        }
    });

    // [ORB-10496] Provider subprocesses for this run's agent steps, with a
    // liveness verdict for any that have not reported an exit. Without this a
    // healthy long-running ship-pipeline implementation agent is
    // indistinguishable from a dead child without shell access to the host.
    let provider_processes = match audit_view.load_run_audit_view() {
        Ok(view) => {
            if let Some(diagnostic) = view.error_diagnostic {
                full["error_diagnostic"] =
                    orbit_common::security::redaction::redact_all_json(diagnostic);
            }
            view.provider_processes
        }
        Err(error) => {
            tracing::warn!(run_id, section = "provider processes", %error, "run detail omitted a section");
            Vec::new()
        }
    };

    let pull = super::read_run_pull_drain_evidence(
        super::RunPullDrainSource::Registered(runtime),
        run_id,
        state.as_ref(),
    );
    for warning in &pull.warnings {
        tracing::warn!(run_id, section = warning.section, error = %warning.error,
            "run detail omitted a section");
    }

    // The registered workspace that holds the run. `locate_run` may serve a
    // run from a workspace other than the requested one, so a client cannot
    // infer the owner from the `workspace` it asked for.
    let workspace_id = runtime.base().workspace_id().ok();
    let mut detail = json!({
        "run": full,
        "workspace_id": workspace_id,
        "steps": display_steps_with_agent_execution_to_json(&steps, state.as_ref(), &evidence),
        "steps_source": steps.source.as_str(),
        "provider_processes": provider_processes
            .iter()
            .map(RunProviderProcess::to_json)
            .collect::<Vec<_>>(),
    });
    pull.append_pull_drain_sections(&mut detail);
    detail
}

/// Run detail for a run this host's store records under a workspace no
/// registered runtime serves (a removed follower workspace). Same `{run,
/// steps}` contract as [`job_run_detail_to_json`], from the stored record
/// and pipeline state alone: the live sections (provider processes, pull
/// claim and drain occupancy) need the workspace's runtime and are empty.
/// `recorded_workspace` names the workspace the records are under.
pub(super) fn recorded_run_detail_to_json(reader: &Stored, recorded: &RecordedJobRun) -> Value {
    let run = &recorded.run;
    let run_id = run.run_id.as_str();
    let state = recorded.state.as_ref();
    let url = crate::runtime::run_permalink_for_location(
        reader,
        &run.run_id,
        run.executed_on.as_ref(),
        Some(&recorded.workspace_id),
    );
    let mut full = project_job_run(
        run,
        JobRunProjectionProfile::FullDetailSiblingSteps,
        JobRunProjectionEvidence {
            state,
            activity_evidence: Some(&[]),
            url: url.as_deref(),
            ..JobRunProjectionEvidence::default()
        },
    );
    let titles = or_warn(
        super::task_labels::task_titles(reader, std::iter::once(run)),
        run_id,
        "task titles",
    );
    super::task_labels::add_tasks(&mut full, run, &titles);
    let steps = run_display_steps(run, Vec::new);
    let pull =
        super::read_run_pull_drain_evidence(super::RunPullDrainSource::Recorded, run_id, state);
    let mut detail = json!({
        "run": full,
        "recorded_workspace": {
            "workspace_id": recorded.workspace_id,
            "registered": false,
        },
        "steps": display_steps_with_agent_execution_to_json(&steps, state, &[]),
        "steps_source": steps.source.as_str(),
        "provider_processes": [],
    });
    pull.append_pull_drain_sections(&mut detail);
    detail
}

/// Steps-free rows for `child_ids`, indexed by run id.
///
/// A non-terminal row is replaced by [`crate::app::run::show_job_run`] so a
/// dead leaf does not stay running. A row that cannot be read is left out,
/// and the dispatch renders with null state and task labels.
fn load_child_runs(runtime: &Run, child_ids: &[String]) -> HashMap<String, JobRun> {
    if child_ids.is_empty() {
        return HashMap::new();
    }
    let loaded = match get_job_runs_by_id(runtime.stored(), child_ids) {
        Ok(runs) => runs,
        Err(error) => {
            for id in child_ids {
                warn_child_unavailable(id, &error);
            }
            return HashMap::new();
        }
    };
    let mut runs: HashMap<String, JobRun> = loaded
        .into_iter()
        .map(|run| (run.run_id.clone(), run))
        .collect();
    let loaded_ids: HashSet<String> = runs.keys().cloned().collect();
    let live: Vec<String> = runs
        .iter()
        .filter(|(_, run)| !run.state.is_terminal())
        .map(|(id, _)| id.clone())
        .collect();
    for id in live {
        match show_job_run(runtime, &id) {
            Ok(run) => {
                runs.insert(run.run_id.clone(), run);
            }
            Err(error) => {
                warn_child_unavailable(&id, &error);
                runs.remove(&id);
            }
        }
    }
    let mut missing = HashSet::new();
    for id in child_ids {
        if loaded_ids.contains(id) || !missing.insert(id.clone()) {
            continue;
        }
        let error = OrbitError::not_found(NotFoundKind::JobRun, id.clone());
        warn_child_unavailable(id, &error);
    }
    runs
}

fn warn_child_unavailable(child_run_id: &str, error: &OrbitError) {
    tracing::warn!(child_run_id, %error, "child run state and task labels unavailable");
}

/// The run detail still renders when one supplementary read fails, but the
/// failure is logged so it is not mistaken for "nothing recorded".
fn or_warn<T: Default>(result: Result<T, crate::OrbitError>, run_id: &str, section: &str) -> T {
    result.unwrap_or_else(|error| {
        tracing::warn!(run_id, section, %error, "run detail omitted a section");
        T::default()
    })
}
