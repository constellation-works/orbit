use chrono::{DateTime, Utc};
use orbit_types::workflow::{JobRun, JobRunState, JobTargetType, PipelineState, RunRootCause};
use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use super::{Command, Operation, RunRead};
use crate::app::run::read_job_run_list_states;
use crate::app::run::run_root_cause;
use crate::app::run::{
    JobRunListParams, JobRunListStates, JobRunOrder, fold_run_incidents, job_run_task_ids,
    run_error_step,
};
use crate::runtime::Run;
use crate::runtime::Stored;

/// The failure outcomes the dashboard's `failed` filter and failure tile mean.
pub const RUN_FAILURE_OUTCOMES: [JobRunState; 3] = [
    JobRunState::Failed,
    JobRunState::Timeout,
    JobRunState::Interrupted,
];

/// The states the `active` group selects.
const ACTIVE_RUN_STATES: [JobRunState; 2] = [JobRunState::Pending, JobRunState::Running];

/// Every concrete run state, in the order run-list vocabularies list them.
const CONCRETE_RUN_STATES: [JobRunState; 10] = [
    JobRunState::Pending,
    JobRunState::Running,
    JobRunState::Success,
    JobRunState::Failed,
    JobRunState::Timeout,
    JobRunState::Skipped,
    JobRunState::Retrying,
    JobRunState::Cancelled,
    JobRunState::Interrupted,
    JobRunState::Held,
];

// A new run state must join `CONCRETE_RUN_STATES` above.
const _: fn(JobRunState) = |state| match state {
    JobRunState::Pending
    | JobRunState::Running
    | JobRunState::Success
    | JobRunState::Failed
    | JobRunState::Timeout
    | JobRunState::Skipped
    | JobRunState::Retrying
    | JobRunState::Cancelled
    | JobRunState::Interrupted
    | JobRunState::Held => {}
};

/// Which state vocabulary and order a run-list surface exposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunListProfile {
    /// `orbit run history`: concrete states only, newest created first.
    History,
    /// MCP `orbit.workflow.run.list`, both views: concrete states and
    /// `terminal`, newest created first.
    Workflow,
    /// The dashboard's run lists: concrete states plus `all`, `active`,
    /// `terminal`, and `failed` as the failure-outcome group, by recency.
    Dashboard,
}

impl RunListProfile {
    /// The state tokens this profile accepts, groups first.
    pub fn state_tokens(self) -> Vec<String> {
        let groups: &[&str] = match self {
            Self::History => &[],
            Self::Workflow => &["terminal"],
            Self::Dashboard => &["all", "active", "failed", "terminal"],
        };
        groups
            .iter()
            .map(|group| (*group).to_string())
            .chain(
                CONCRETE_RUN_STATES
                    .into_iter()
                    .map(|state| state.to_string())
                    .filter(|token| !groups.contains(&token.as_str())),
            )
            .collect()
    }

    /// Parse one state token. `failed` is the concrete state everywhere but
    /// the dashboard, where it is the failure-outcome group.
    pub fn parse_state(self, token: &str) -> Result<RunStateSelector, RunStateRefusal> {
        let dashboard = self == Self::Dashboard;
        match token {
            "all" if dashboard => Ok(RunStateSelector::All),
            "active" if dashboard => Ok(RunStateSelector::Active),
            "failed" if dashboard => Ok(RunStateSelector::FailureOutcomes),
            "terminal" if self != Self::History => Ok(RunStateSelector::Terminal),
            _ => JobRunState::from_str(token)
                .map(RunStateSelector::Concrete)
                .map_err(|_| RunStateRefusal {
                    expected: self.state_tokens().join(", "),
                }),
        }
    }

    /// The store page parameters for `filter` under this profile.
    pub fn params(self, filter: RunListFilter) -> JobRunListParams {
        let selectors = filter
            .states
            .into_iter()
            .filter(|selector| *selector != RunStateSelector::All)
            .collect::<Vec<_>>();
        let (state, states, terminal_only) = match selectors.as_slice() {
            [] => (None, Vec::new(), false),
            [RunStateSelector::Terminal] => (None, Vec::new(), true),
            [RunStateSelector::Concrete(state)] => (Some(*state), Vec::new(), false),
            selectors => {
                let mut states = Vec::new();
                for state in selectors.iter().flat_map(|selector| selector.states()) {
                    if !states.contains(&state) {
                        states.push(state);
                    }
                }
                (None, states, false)
            }
        };
        JobRunListParams {
            job_id: filter.job_id,
            task_id: filter.task_id,
            state,
            states,
            terminal_only,
            since: filter.since,
            limit: filter.limit,
            order_by: self.order(),
        }
    }

    fn order(self) -> JobRunOrder {
        match self {
            Self::History | Self::Workflow => JobRunOrder::CreatedAt,
            Self::Dashboard => JobRunOrder::Recency,
        }
    }
}

/// One state token a run list accepts, parsed under a [`RunListProfile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStateSelector {
    /// No state restriction.
    All,
    /// Exactly this state.
    Concrete(JobRunState),
    /// Every terminal state.
    Terminal,
    /// Pending and running runs.
    Active,
    /// [`RUN_FAILURE_OUTCOMES`].
    FailureOutcomes,
}

impl RunStateSelector {
    /// The token this selector was parsed from.
    pub fn token(self) -> String {
        match self {
            Self::All => "all".to_string(),
            Self::Concrete(state) => state.to_string(),
            Self::Terminal => "terminal".to_string(),
            Self::Active => "active".to_string(),
            Self::FailureOutcomes => "failed".to_string(),
        }
    }

    fn states(self) -> Vec<JobRunState> {
        match self {
            Self::All => Vec::new(),
            Self::Concrete(state) => vec![state],
            Self::Terminal => CONCRETE_RUN_STATES
                .into_iter()
                .filter(|state| state.is_terminal())
                .collect(),
            Self::Active => ACTIVE_RUN_STATES.to_vec(),
            Self::FailureOutcomes => RUN_FAILURE_OUTCOMES.to_vec(),
        }
    }
}

/// A state token outside the vocabulary a run list accepts.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid state; expected one of: {expected}")]
pub struct RunStateRefusal {
    expected: String,
}

/// A surface's run-list filter, with its limit already resolved.
#[derive(Clone, Debug, Default)]
pub struct RunListFilter {
    /// Selected states; empty or only [`RunStateSelector::All`] is unrestricted.
    pub states: Vec<RunStateSelector>,
    pub job_id: Option<String>,
    pub task_id: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub limit: Option<usize>,
}

pub struct RunHistory {
    pub runs: Vec<JobRun>,
    pub states: JobRunListStates,
    pub failures: Option<(Vec<FailureRow>, usize)>,
}

impl Command<'static, RunHistory> {
    pub fn history(params: JobRunListParams, read: RunRead, failures: bool) -> Self {
        Self::new(
            Operation::command("run", "history").target(Some("job_run"), params.job_id.clone()),
            move |core| {
                let rt = core.run()?;
                let runs = read.list(rt, params)?;
                let states = read_job_run_list_states(rt.stored(), &runs)?;
                let failures =
                    failures.then(|| failure_rows(rt, read, &runs, &states.for_runs(&runs)));
                Ok(RunHistory {
                    runs,
                    states,
                    failures,
                })
            },
        )
    }
}

/// One `--failures` row: a task and the root-cause run behind it.
pub struct FailureRow {
    pub task_id: Option<String>,
    pub run_id: String,
    pub step: Option<String>,
    pub crew: Option<String>,
    pub cause: Option<String>,
}

/// Task ids, failing step, crew and first cause line of the root-cause run.
type FailureFacts = (Vec<String>, Option<String>, Option<String>, Option<String>);

/// Fold the listing into one row per task and root cause.
///
/// Echoes of the same leaf collapse, including a held or interrupted parent.
/// An upgrade's designed pause is left out and only counted. The cause is the root-cause run's own error, first line only, with no
/// character cap. `--limit` still bounds the runs scanned.
fn failure_rows(
    runtime: &Run,
    read: RunRead,
    runs: &[JobRun],
    states: &[Option<&PipelineState>],
) -> (Vec<FailureRow>, usize) {
    let listed = runs
        .iter()
        .enumerate()
        .map(|(index, run)| (run.run_id.as_str(), index))
        .collect::<HashMap<_, _>>();
    let mut loaded: HashMap<String, FailureFacts> = HashMap::new();
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let paused_leaves = fold_run_incidents(runs, states)
        .into_iter()
        .filter(|incident| incident.upgrade_paused)
        .map(|incident| incident.leaf_run_id)
        .collect::<HashSet<_>>();
    for (index, run) in runs.iter().enumerate() {
        if !is_reported_failure(run.state) {
            continue;
        }
        let recorded = states
            .get(index)
            .copied()
            .flatten()
            .and_then(|state| state.root_cause.as_ref());
        let root_id = recorded
            .map(|cause| cause.leaf_run_id.as_str())
            .unwrap_or(run.run_id.as_str());
        if paused_leaves.contains(root_id) {
            continue;
        }
        let (mut task_ids, mut step, crew, cause) =
            root_facts(runtime, read, runs, &listed, &mut loaded, root_id);
        if step.is_none() {
            step = recorded.and_then(|cause| cause.step.clone());
        }
        if task_ids.is_empty() {
            task_ids = recorded_or_echo_tasks(run, recorded);
        }
        let tasks = if task_ids.is_empty() {
            vec![None]
        } else {
            task_ids.into_iter().map(Some).collect::<Vec<_>>()
        };
        for task_id in tasks {
            let key = (task_id.clone().unwrap_or_default(), root_id.to_string());
            if !seen.insert(key) {
                continue;
            }
            rows.push(FailureRow {
                task_id,
                run_id: root_id.to_string(),
                step: step.clone(),
                crew: crew.clone(),
                cause: cause.clone(),
            });
        }
    }

    (rows, paused_leaves.len())
}

fn is_reported_failure(state: JobRunState) -> bool {
    matches!(
        state,
        JobRunState::Failed | JobRunState::Held | JobRunState::Interrupted | JobRunState::Timeout
    )
}

/// Cache each root's facts so folded echoes share one checkpoint/audit read.
/// Missing runs contribute nothing; the caller fills step and tasks from the
/// recorded cause.
fn root_facts(
    runtime: &Run,
    read: RunRead,
    runs: &[JobRun],
    listed: &HashMap<&str, usize>,
    loaded: &mut HashMap<String, FailureFacts>,
    root_id: &str,
) -> FailureFacts {
    loaded
        .entry(root_id.to_string())
        .or_insert_with(|| {
            if let Some(&index) = listed.get(root_id) {
                return facts_of(runtime.stored(), &runs[index]);
            }
            read.show(runtime, root_id)
                .ok()
                .as_ref()
                .map(|run| facts_of(runtime.stored(), run))
                .unwrap_or_default()
        })
        .clone()
}

fn facts_of(runtime: &Stored, run: &JobRun) -> FailureFacts {
    let step = run_root_cause(runtime, &run.run_id)
        .ok()
        .flatten()
        .and_then(|cause| cause.step)
        .or_else(|| {
            // Keep activity-row evidence if the checkpoint cannot be read.
            run_error_step(run)
                .filter(|step| step.target_type != JobTargetType::Job)
                .map(|step| step.target_id.clone())
        });
    (
        job_run_task_ids(run),
        step,
        run.resolved_crew.clone(),
        failure_cause_line(run),
    )
}

fn recorded_or_echo_tasks(run: &JobRun, recorded: Option<&RunRootCause>) -> Vec<String> {
    if let Some(task_id) = recorded.and_then(|cause| cause.task_id.clone()) {
        return vec![task_id];
    }
    job_run_task_ids(run)
}

/// The root-cause run's error on one line. Later lines stay off the row, and
/// nothing here applies the history table's 60-character cap.
fn failure_cause_line(run: &JobRun) -> Option<String> {
    let step = run_error_step(run)?;
    let text = match (step.error_code.as_deref(), step.error_message.as_deref()) {
        (Some(code), Some(message)) => format!("{code}: {}", first_line(message)),
        (Some(text), None) | (None, Some(text)) => first_line(text),
        (None, None) => return None,
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The first line of `text`, with whitespace runs collapsed so a cell cannot
/// split a tab-separated row.
fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
