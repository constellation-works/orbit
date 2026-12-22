//! Apply trusted implementation outcomes of the providers that report a
//! model refusal (Muse and Antigravity) to automatic crew draws.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{JobRunOrder, JobRunQuery};
use orbit_types::identity::Crew;
use orbit_types::workflow::activity_job::Provider;
use orbit_types::workflow::{
    CLAIMED_DELIVERY_LEAF_JOBS, DELIVERY_LEAF_JOBS, IMPLEMENT_ONE_STEP_ID, JobRunState,
    ProviderModelAccess, TASK_LOCAL_PIPELINE_JOB, TASK_PR_PIPELINE_JOB,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use super::draw::auto_task_id;
use crate::runtime::Stored;

/// How long a verified model refusal excludes that model on the host and
/// provider account that observed it (for automatic implementation draws, the
/// final-recovery draw and the after-landing review pool). Provider access can
/// change without any run on this host noticing, so the exclusion lapses on its
/// own instead of waiting for a success the exclusion itself prevents.
pub(crate) const MODEL_REFUSAL_WINDOW_HOURS: i64 = 12;

/// The most recent runs of each local pipeline job the workspace-wide scan
/// reads; older runs are past the window in any realistic history.
const WORKSPACE_SCAN_RUN_LIMIT: usize = 200;

/// Canonical provider, exact model and crew account.
type ModelAccount = (&'static str, String, Option<String>);

#[derive(Clone, Default)]
pub(crate) struct ModelRefusals(BTreeMap<ModelAccount, DateTime<Utc>>);

impl ModelRefusals {
    pub(crate) fn rejects_crew_model(&self, crew: &Crew) -> bool {
        self.refused_at(crew).is_some()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// When the provider last refused `crew`'s exact model on its account.
    pub(crate) fn refused_at(&self, crew: &Crew) -> Option<DateTime<Utc>> {
        let crew_provider = Provider::parse(&crew.assignment.provider).ok()?;
        self.0
            .iter()
            .find(|((provider, model, account), _)| {
                *provider == crew_provider.as_str()
                    && model == &crew.assignment.model
                    && account.as_deref() == crew.account()
            })
            .map(|(_, refused_at)| *refused_at)
    }
}

thread_local! {
    static MODEL_ACCESS_PASS_DEPTH: Cell<u32> = const { Cell::new(0) };
    static MODEL_ACCESS_PASS: RefCell<Option<ModelRefusals>> = const { RefCell::new(None) };
}

/// Caches the workspace-wide model-access scan lazily across one backlog
/// snapshot so admission does not re-query run history per backlog task.
#[must_use = "dropping the guard ends the admission model-access pass"]
pub(crate) struct AdmissionModelAccessPass;

impl AdmissionModelAccessPass {
    /// Enter a snapshot pass. A nested pass reuses the outer cache.
    pub(crate) fn enter() -> Self {
        let depth = MODEL_ACCESS_PASS_DEPTH.with(|depth| {
            let next = depth.get().saturating_add(1);
            depth.set(next);
            next
        });
        if depth == 1 {
            MODEL_ACCESS_PASS.with(|state| *state.borrow_mut() = None);
        }
        Self
    }
}

impl Drop for AdmissionModelAccessPass {
    fn drop(&mut self) {
        MODEL_ACCESS_PASS_DEPTH.with(|depth| {
            let next = depth.get().saturating_sub(1);
            depth.set(next);
            if next == 0 {
                MODEL_ACCESS_PASS.with(|state| *state.borrow_mut() = None);
            }
        });
    }
}

/// Model refusals this follower's own claimed leaves of `task_id`
/// recorded in the last [`MODEL_REFUSAL_WINDOW_HOURS`] hours, net of
/// a newer verified success of the same model and account.
///
/// Only claimed delivery leaves this host executed count: the owner's
/// runs, another follower's leaves and this host's owner-local runs of a
/// same-id local task are not evidence about this host's account for the
/// claimed task. A host with no automation identity reads none. The
/// window lets a refusal lapse, as on the owner's after-landing review
/// pool, because the exclusion itself prevents the success that would
/// clear it.
pub(super) fn claimed_leaf_model_refusals(
    rt: &Stored,
    task_id: &str,
    now: DateTime<Utc>,
) -> Result<ModelRefusals, OrbitError> {
    let Some(machine) = rt.automation_machine_identity() else {
        return Ok(ModelRefusals::default());
    };
    let since = now - Duration::hours(MODEL_REFUSAL_WINDOW_HOURS);
    let runs = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
        task_id: Some(task_id.to_string()),
        states: vec![JobRunState::Success, JobRunState::Failed, JobRunState::Held],
        include_steps: false,
        input_keys: Some(&["task_id", "task_ids"]),
        ..Default::default()
    })?;
    let run_ids = runs
        .into_iter()
        .filter(|run| {
            CLAIMED_DELIVERY_LEAF_JOBS.contains(&run.job_id.as_str())
                && run.input.as_ref().and_then(auto_task_id) == Some(task_id)
                && run
                    .executed_on
                    .as_ref()
                    .is_some_and(|host| host.machine_id == machine)
        })
        .map(|run| run.run_id)
        .collect::<Vec<_>>();
    if run_ids.is_empty() {
        return Ok(ModelRefusals::default());
    }
    model_refusals_in_runs(rt, &run_ids, Some(since))
}

/// Workspace-wide recent model refusals, cached lazily for the active
/// [`AdmissionModelAccessPass`] so backlog snapshots query run history once.
pub(crate) fn pass_workspace_model_refusals(rt: &Stored) -> Result<ModelRefusals, OrbitError> {
    let in_pass = MODEL_ACCESS_PASS_DEPTH.with(|depth| depth.get()) > 0;
    if in_pass && let Some(cached) = MODEL_ACCESS_PASS.with(|state| state.borrow().clone()) {
        return Ok(cached);
    }
    let refusals = workspace_model_refusals(rt, Utc::now())?;
    if in_pass {
        MODEL_ACCESS_PASS.with(|state| *state.borrow_mut() = Some(refusals.clone()));
    }
    Ok(refusals)
}

/// Model refusals the owner-local implementation runs of any task
/// recorded in the last [`MODEL_REFUSAL_WINDOW_HOURS`] hours, net of
/// a newer verified success of the same model and account. Only runs with
/// this host's machine identity (or unattributed local runs when this
/// runtime has none) count, so a follower's claimed leaf, another host and
/// another provider account cannot exclude a model here.
pub(crate) fn workspace_model_refusals(
    rt: &Stored,
    now: DateTime<Utc>,
) -> Result<ModelRefusals, OrbitError> {
    recent_model_refusals(rt, &[TASK_LOCAL_PIPELINE_JOB, TASK_PR_PIPELINE_JOB], now)
}

/// Model refusals any delivery leaf this host executed recorded in the
/// window: its owner-local runs and the claimed leaves it ran as a follower.
/// A final-recovery draw picks a crew to run on this host's accounts, so it
/// reads both; admission keeps the two apart, since each decides for a
/// different set of tasks.
pub(super) fn host_model_refusals(
    rt: &Stored,
    now: DateTime<Utc>,
) -> Result<ModelRefusals, OrbitError> {
    recent_model_refusals(rt, DELIVERY_LEAF_JOBS, now)
}

fn recent_model_refusals(
    rt: &Stored,
    job_ids: &[&str],
    now: DateTime<Utc>,
) -> Result<ModelRefusals, OrbitError> {
    let machine = rt.automation_machine_identity();
    let since = now - Duration::hours(MODEL_REFUSAL_WINDOW_HOURS);
    let mut run_ids = Vec::new();
    for job_id in job_ids {
        let runs = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
            job_id: Some(job_id.to_string()),
            states: vec![JobRunState::Success, JobRunState::Failed, JobRunState::Held],
            include_steps: false,
            input_keys: Some(&[]),
            recency_since: Some(since),
            order_by: JobRunOrder::Recency,
            limit: Some(WORKSPACE_SCAN_RUN_LIMIT),
            ..Default::default()
        })?;
        run_ids.extend(
            runs.into_iter()
                .filter(|run| {
                    run.executed_on
                        .as_ref()
                        .map(|host| host.machine_id.as_str())
                        == machine
                })
                .map(|run| run.run_id),
        );
    }
    if run_ids.is_empty() {
        return Ok(ModelRefusals::default());
    }
    model_refusals_in_runs(rt, &run_ids, Some(since))
}

/// Fold the verified implementation evidence of `run_ids`: the latest
/// refusal of each model and account, unless a success of it is newer.
/// With `since`, evidence that finished earlier is ignored.
fn model_refusals_in_runs(
    rt: &Stored,
    run_ids: &[String],
    since: Option<DateTime<Utc>>,
) -> Result<ModelRefusals, OrbitError> {
    let mut refusals = BTreeMap::new();
    let mut successes = BTreeMap::new();
    for (_, state) in rt.stores().jobs().read_run_states(run_ids)? {
        let Some(state) = state else { continue };
        let Some(evidence) = state
            .pipeline
            .get(IMPLEMENT_ONE_STEP_ID)
            .and_then(ProviderModelAccess::from_step_output)
        else {
            continue;
        };
        if evidence.started_at > evidence.finished_at
            || since.is_some_and(|since| evidence.finished_at < since)
        {
            continue;
        }
        let (outcomes, at) = if evidence.refused {
            (&mut refusals, evidence.finished_at)
        } else {
            (&mut successes, evidence.started_at)
        };
        let latest = outcomes
            .entry((
                evidence.provider.as_str(),
                evidence.model,
                evidence.crew_account,
            ))
            .or_insert(at);
        *latest = (*latest).max(at);
    }
    refusals.retain(|key, refused_at| {
        successes
            .get(key)
            .is_none_or(|success_at| success_at <= refused_at)
    });
    Ok(ModelRefusals(refusals))
}

/// Whether `crew` runs on a provider whose model refusals are recorded.
pub(crate) fn reports_model_access(crew: &Crew) -> bool {
    Provider::parse(&crew.assignment.provider).is_ok_and(ProviderModelAccess::is_reported_by)
}

pub(super) fn model_access_hold(models: &BTreeSet<String>) -> OrbitError {
    let models = models
        .iter()
        .map(|model| format!("`{model}`"))
        .collect::<Vec<_>>()
        .join(", ");
    OrbitError::ProviderModelAccessHold(format!(
        "The provider refused access to {models} in this execution context. No eligible \
         configured crew remains. Select an explicit crew, make an eligible crew available, or run on a host or \
         provider account with access. A verified successful invocation of the model in this \
         context clears its refusal."
    ))
}
