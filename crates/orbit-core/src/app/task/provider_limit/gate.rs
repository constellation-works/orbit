//! Keep delivery admission off crews whose provider is near or at its usage
//! limit on this host [ORB-14697].
//!
//! The host's provider-limit store holds the latest reading of each usage
//! window (`runtime::engine::invocation`). A reading gates the crews of its
//! provider account — or, when it names a model, only the crews on that
//! model — while
//! it is live and either exhausted or used at or above the provider's
//! `workflow.provider_limit_*` threshold. An override of `provider:off`
//! records and shows the reading and gates nothing. A reading is live until
//! the reset it reported; one with no reset lives for its window's length, or
//! an hour when that is unknown, and an exhausted error reading with no reset
//! for the first backoff a usage-limit hold uses. Nothing has to probe the
//! provider again:
//! the next admission pass after that simply draws the crew again.
//!
//! A stored reading below exhaustion gates for at most
//! [`THRESHOLD_GATE_LIFETIME`] after it was taken. Claude, Codex and Muse are
//! read only after one of their runs, and a gated crew does not run, so a
//! weekly reading at 94% would otherwise stand for days after the account had
//! reset or been raised. Past that the crew is drawn again and its run takes a
//! fresh reading. Antigravity is also read directly by the sweep
//! clock at most once every five minutes while the host has an enabled crew on
//! it. A ledger reading is already fresh on every read, so its gate uses
//! the spend expiry it computed; an exhausted reading gates until its reset
//! unless a newer reading below 100% of the same account covering its model
//! removes the `error` row earlier. A Claude reading covers a model only when
//! it names that model's window.
//!
//! [ORB-17288] A crew that sets `env` is its own account: only readings taken
//! under it, and its own budget, gate it, and a reading of the provider's
//! default login gates only the provider's crews without `env`. A crew
//! account's threshold is its own override, else its provider's.
//!
//! Limited crews are removed from a task's draw before it is made. A task
//! drawn from a purpose pool falls back to the unlimited members of that
//! pool first, keeping their weights. A task drawn from a pool, a purpose or
//! the default then falls back to the unlimited members of its complexity
//! pool, never to the workspace default. A task whose own crew is its
//! explicit choice waits under `wait`, and under `pool` is drawn from that
//! complexity pool too. When nothing unlimited is left the task waits, and the
//! local drain's backlog snapshot reports it as `provider_limit`. Only
//! delivery admission is gated; an explicit run-input crew is the operator's
//! call and records the limit it ran against instead.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_config::{ProviderLimitExplicitCrews, ProviderLimitPolicy, ProviderLimitThreshold};
use orbit_types::identity::Crew;
use orbit_types::task::{
    CREW_ASSIGNED_EVENT, CrewAssignmentCause, CrewSource, RecordedCrewAssignment, RedrawReason,
    Task, TaskComment,
};
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::{ProviderFailureClass, ProviderFailureHold, provider_account_label};
use std::collections::BTreeSet;

use super::ledger::PARTIAL_NOTE;
use super::ledger::provider_limit_observations;
use crate::app::port::TaskExperiment;
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::{CrewCandidate, PROVIDER_LIMIT_REASSIGNMENT_PREFIX, auto_task_minted};
use crate::app::task::{CrewPools, TaskCrewPoolPort, TaskExperimentPort};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run::task_coupling::provider_hold::{base_backoff, same_provider};
use crate::runtime::run_input::non_empty;

/// How long a reading that reported neither a reset nor its window's length
/// counts.
const UNKNOWN_WINDOW_LIFETIME: Duration = Duration::minutes(60);

/// How long a stored reading below exhaustion keeps its crews out of admission.
const THRESHOLD_GATE_LIFETIME: Duration = Duration::hours(6);

/// One live reading that keeps its provider's crews out of admission.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProviderLimit {
    provider: String,
    account: Option<String>,
    model: Option<String>,
    window: Option<String>,
    used_percent: Option<f64>,
    /// Whether the reading undercounts (a ledger budget missing costs).
    partial: bool,
    threshold: u8,
    /// When the reading stops counting.
    pub(crate) until: DateTime<Utc>,
}

impl ProviderLimit {
    /// The limit `observation` places at `now`, if it is live and gates.
    fn of(
        observation: &ProviderLimitObservation,
        policy: &ProviderLimitPolicy,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        if !observation.gating {
            return None;
        }
        let until = gate_lifetime(observation);
        if until <= now {
            return None;
        }
        // `off` is the operator's way to keep using a provider whose plan
        // window is exhausted while paid credits remain. The reading stays
        // in the store; this gate simply does not act on it.
        let ProviderLimitThreshold::Percent(threshold) =
            policy.account_threshold(&observation.provider, observation.account.as_deref())
        else {
            return None;
        };
        reading_at_limit(observation, threshold).then(|| Self {
            provider: observation.provider.clone(),
            account: observation.account.clone(),
            model: observation.model.clone(),
            window: observation.window.clone(),
            used_percent: observation.used_percent,
            partial: observation.partial,
            threshold,
            until,
        })
    }

    /// `<provider>[/<account>] <window> at <used>% (limit <threshold>%) until
    /// <reset>`.
    pub(crate) fn describe(&self) -> String {
        let window = self
            .window
            .clone()
            .or_else(|| self.model.as_ref().map(|model| format!("{model} window")))
            .unwrap_or_else(|| "usage window".to_string());
        let usage = self
            .used_percent
            .map_or_else(|| "exhausted".to_string(), |used| format!("at {used}%"));
        let partial = if self.partial {
            format!(" ({PARTIAL_NOTE})")
        } else {
            String::new()
        };
        format!(
            "{} {window} {usage}{partial} (limit {}%) until {}",
            provider_account_label(&self.provider, self.account.as_deref()),
            self.threshold,
            self.until.to_rfc3339()
        )
    }

    /// Whether the limit applies to `crew`: same provider account, and the
    /// limit's model, when it names one, is the crew's.
    fn covers(&self, crew: &Crew) -> bool {
        reading_covers(
            &self.provider,
            self.account.as_deref(),
            self.model.as_deref(),
            crew,
        )
    }
}

/// The host's live provider limits at one admission.
#[derive(Debug, Default, Clone)]
pub(crate) struct ProviderLimitGate {
    limits: Vec<ProviderLimit>,
    explicit_crews: ProviderLimitExplicitCrews,
}

impl ProviderLimitGate {
    pub(crate) fn new(
        observations: &[ProviderLimitObservation],
        policy: &ProviderLimitPolicy,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            limits: observations
                .iter()
                .filter_map(|observation| ProviderLimit::of(observation, policy, now))
                .collect(),
            explicit_crews: policy.explicit_crews,
        }
    }

    /// Whether no crew is limited.
    pub(crate) fn is_empty(&self) -> bool {
        self.limits.is_empty()
    }

    /// Whether a live limit holds any account or model of provider `name`.
    pub(crate) fn holds_provider(&self, name: &str) -> bool {
        self.limits
            .iter()
            .any(|limit| same_provider(Some(&limit.provider), Some(name)))
    }

    /// The limit holding `crew` back, the one lasting longest when several
    /// do.
    pub(crate) fn limit_for(&self, crew: &Crew) -> Option<&ProviderLimit> {
        self.limits
            .iter()
            .filter(|limit| limit.covers(crew))
            .max_by_key(|limit| limit.until)
    }

    /// `<limit>[, <limit>...]; crews <list> skipped` for the limited `crews`.
    pub(crate) fn skipped<'a>(&self, crews: impl IntoIterator<Item = &'a Crew>) -> String {
        let mut names = BTreeSet::new();
        let mut limits = Vec::new();
        for crew in crews {
            if let Some(limit) = self.limit_for(crew) {
                names.insert(crew.name.as_str());
                let limit = limit.describe();
                if !limits.contains(&limit) {
                    limits.push(limit);
                }
            }
        }
        format!(
            "{}; crews {} skipped",
            limits.join(", "),
            names.into_iter().collect::<Vec<_>>().join(", ")
        )
    }
}

/// What the host's provider limits leave of a task's draw.
pub(crate) enum LimitedDraw {
    /// No crew the task would be drawn from is limited.
    Unlimited,
    /// Draw from these unlimited crews; the flag says the original source was retained.
    Narrowed(Vec<CrewCandidate>, String, bool),
    /// Every crew the task may run as is limited; the detail says why.
    Wait(String),
}

/// The host's live provider limits at `now`. An unreadable store is
/// logged and gates nothing: the limits are advisory, and the provider
/// still refuses a run past its real limit.
pub(crate) fn provider_limit_gate(rt: &Host, now: DateTime<Utc>) -> ProviderLimitGate {
    match provider_limit_observations(rt, now) {
        Ok(observations) => ProviderLimitGate::new(&observations, &rt.provider_limit_policy(), now),
        Err(error) => {
            tracing::warn!("could not read this host's provider usage limits: {error}");
            ProviderLimitGate::default()
        }
    }
}

/// The shared reads behind
/// [`ProviderLimitWaits::wait_for`](super::ProviderLimitWaits::wait_for)
/// at `now`: the live executor census, this host's limits, the crew pools
/// and the owner's placement policies.
pub(crate) fn provider_limit_waits(
    rt: &Run,
    now: DateTime<Utc>,
) -> Result<super::ProviderLimitWaits<'_>, OrbitError> {
    let machine_id = rt
        .stored()
        .automation_machine_identity()
        .unwrap_or("unregistered")
        .to_string();
    let census = rt
        .stored()
        .stores()
        .tasks()
        .recorded_executor_census()?
        .into_iter()
        .filter(|row| {
            row.fresh(now)
                && row.seen_at <= now
                && (row.machine_id != machine_id
                    || matches!(
                        rt.stored().stores().jobs().get_job_run(&row.run_id),
                        Ok(Some(run)) if !run.state.is_terminal()
                    ))
        })
        .collect();
    Ok(super::ProviderLimitWaits {
        runtime: rt,
        census,
        gate: provider_limit_gate(rt.host(), now),
        pools: TaskJob(rt).crew_pools_for_input(&serde_json::Value::Null)?,
        os_limits: rt.host().executor_host_os_limits()?,
        tag_label_requirements: rt.base().tag_label_requirements().clone(),
        machine_id,
        now,
    })
}

/// Whether an operator crew change after a provider-limit reassignment
/// superseded that reassignment [ORB-17638]: a `crew_assigned` entry
/// later than the latest reassignment. Typed assignment history supplies
/// the comparison timestamp when present; tasks whose reassignment
/// predates [`CrewAssignmentCause`] fall back to the legacy warning
/// comment prefix. The reassignment's own history entry shares that
/// timestamp, so it never counts.
pub(crate) fn provider_limit_reassignment_overridden(
    rt: &Stored,
    task: &Task,
) -> Result<bool, OrbitError> {
    let history = task::get_task_history(rt, &task.id)?;
    let last_reassignment = match RecordedCrewAssignment::latest_cause_at(
        &history,
        CrewAssignmentCause::ProviderLimitReassignment,
    ) {
        Some(at) => at,
        None => {
            let comments = task::get_task_comments(rt, &task.id)?;
            let Some(at) = legacy_provider_limit_reassignment_at(&comments) else {
                return Ok(false);
            };
            at
        }
    };
    Ok(history
        .iter()
        .any(|entry| entry.event == CREW_ASSIGNED_EVENT && entry.at > last_reassignment))
}

/// Legacy fallback for tasks whose provider-limit reassignment predates
/// [`CrewAssignmentCause`]: recover the latest reassignment timestamp from
/// the prefixed warning comment.
// compat-until: 2027-01-02 (744f63b38bc0, ORB-31422)
fn legacy_provider_limit_reassignment_at(comments: &[TaskComment]) -> Option<DateTime<Utc>> {
    comments
        .iter()
        .filter(|comment| {
            comment
                .message
                .starts_with(PROVIDER_LIMIT_REASSIGNMENT_PREFIX)
        })
        .map(|comment| comment.at)
        .max()
}

/// Whether `task`'s crew is its own choice — an explicit assignment or a
/// legacy pin — rather than a purpose pool's, a complexity pool's, or the
/// default's.
pub(crate) fn explicit_task_crew(rt: &Run, task: &Task) -> Result<bool, OrbitError> {
    if TaskExperiment(rt).task_has_experiment_crew_pool(&task.id)? {
        return Ok(false);
    }
    let source = TaskJob(rt).recorded_crew_source(task)?;
    if source.as_ref().is_some_and(|source| source.is_automatic()) {
        return Ok(false);
    }
    Ok(rt
        .host()
        .crew_unless_retired(task.crew.as_deref())
        .and_then(non_empty)
        .is_some())
}

/// Why `task` waits out a provider limit at this admission: `Some` when
/// every crew it may run as is limited, `None` when it may be drawn.
pub(crate) fn provider_limit_deferral(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
    gate: &ProviderLimitGate,
) -> Result<Option<String>, OrbitError> {
    if gate.is_empty() {
        return Ok(None);
    }
    let (candidates, source, hold, _) = task::held_crew_candidates(rt, task, pools)?;
    Ok(
        match provider_limited_candidates(
            rt,
            task,
            pools,
            hold.as_ref(),
            gate,
            &candidates,
            &source,
        )? {
            LimitedDraw::Wait(detail) => Some(detail),
            LimitedDraw::Unlimited | LimitedDraw::Narrowed(..) => None,
        },
    )
}

/// Replay local admission as each live limit expires, preserving holds and
/// the explicit-crew policy. Return the first newly usable crew's evidence.
pub(super) fn first_local_limit_reset(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
    gate: &ProviderLimitGate,
) -> Result<Option<(String, String, DateTime<Utc>)>, OrbitError> {
    if provider_limit_deferral(rt, task, pools, gate)?.is_none() {
        return Ok(None);
    }
    let (candidates, source, hold, _) = task::held_crew_candidates(rt, task, pools)?;
    let mut resets = gate
        .limits
        .iter()
        .map(|limit| limit.until)
        .collect::<Vec<_>>();
    resets.sort_unstable();
    resets.dedup();
    for until in resets {
        let mut future = gate.clone();
        future.limits.retain(|limit| limit.until > until);
        let available = match provider_limited_candidates(
            rt,
            task,
            pools,
            hold.as_ref(),
            &future,
            &candidates,
            &source,
        )? {
            LimitedDraw::Narrowed(available, ..) => available,
            LimitedDraw::Unlimited => candidates
                .iter()
                .filter(|candidate| {
                    candidate.weight > 0
                        && !hold
                            .as_ref()
                            .is_some_and(|h| h.excludes(&candidate.crew.name))
                })
                .cloned()
                .collect(),
            LimitedDraw::Wait(_) => continue,
        };
        if let Some((candidate, limit)) = available
            .iter()
            .filter_map(|candidate| {
                gate.limit_for(&candidate.crew)
                    .map(|limit| (candidate, limit))
            })
            .find(|(_, limit)| limit.until == until)
        {
            return Ok(Some((candidate.crew.name.clone(), limit.describe(), until)));
        }
    }
    Ok(None)
}

/// What `gate` leaves of `task`'s draw over `candidates`, which `source`
/// produced and a standing `hold` has already narrowed.
pub(in crate::app::task) fn provider_limited_candidates(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
    hold: Option<&ProviderFailureHold>,
    gate: &ProviderLimitGate,
    candidates: &[CrewCandidate],
    source: &str,
) -> Result<LimitedDraw, OrbitError> {
    if gate.is_empty() {
        return Ok(LimitedDraw::Unlimited);
    }
    // A hold that excluded every crew left the draw as it was, so its
    // crews are still filtered here.
    let drawable = |candidate: &CrewCandidate| {
        candidate.weight > 0 && !hold.is_some_and(|hold| hold.excludes(&candidate.crew.name))
    };
    let limited = |candidate: &CrewCandidate| gate.limit_for(&candidate.crew).is_some();
    let mut skipped = candidates
        .iter()
        .filter(|candidate| drawable(candidate) && limited(candidate))
        .map(|candidate| candidate.crew.clone())
        .collect::<Vec<_>>();
    if skipped.is_empty() {
        return Ok(LimitedDraw::Unlimited);
    }
    let unlimited = candidates
        .iter()
        .filter(|candidate| drawable(candidate) && !limited(candidate))
        .cloned()
        .collect::<Vec<_>>();
    if !unlimited.is_empty() {
        return Ok(LimitedDraw::Narrowed(
            unlimited,
            format!("{source}; provider limit: {}", gate.skipped(&skipped)),
            true,
        ));
    }
    // A collapsed `purpose:` or `type:` assignment names only the chosen
    // member. Retry that pool's other enabled members, weights included,
    // before the complexity pool. A draw that already lists the pool is
    // left alone. The run allowlist is applied by the caller.
    if matches!(
        CrewSource::parse(source),
        CrewSource::Purpose(_) | CrewSource::Type { .. }
    ) && let Some((pool, pool_source)) = TaskJob(rt).assigned_pool_candidates(task)?
    {
        let permitted = pool
            .into_iter()
            .filter(|candidate| drawable(candidate))
            .collect::<Vec<_>>();
        skipped.extend(
            permitted
                .iter()
                .filter(|candidate| limited(candidate))
                .map(|candidate| candidate.crew.clone()),
        );
        let unlimited = permitted
            .into_iter()
            .filter(|candidate| !limited(candidate))
            .collect::<Vec<_>>();
        if !unlimited.is_empty() {
            return Ok(LimitedDraw::Narrowed(
                unlimited,
                format!("{pool_source}; provider limit: {}", gate.skipped(&skipped)),
                false,
            ));
        }
    }
    // No default fallback: the default is usually the most expensive
    // crew and often shares a provider with the pool.
    // [ORB-17638] An auto-task task's explicit crew is reassigned from
    // its complexity pool even under the `wait` policy, unless an
    // operator crew change after an earlier reassignment superseded it.
    let explicit = explicit_task_crew(rt, task)?;
    let auto_reassign = explicit
        && auto_task_minted(&task.tags)
        && !provider_limit_reassignment_overridden(rt.stored(), task)?;
    if (gate.explicit_crews == ProviderLimitExplicitCrews::Pool || !explicit || auto_reassign)
        && let Some((pool, pool_source)) =
            TaskJob(rt).complexity_pool_members(task.complexity, pools)?
    {
        let permitted = pool.into_iter().filter(drawable).collect::<Vec<_>>();
        skipped.extend(
            permitted
                .iter()
                .filter(|candidate| limited(candidate))
                .map(|candidate| candidate.crew.clone()),
        );
        let unlimited = permitted
            .into_iter()
            .filter(|candidate| !limited(candidate))
            .collect::<Vec<_>>();
        if !unlimited.is_empty() {
            return Ok(LimitedDraw::Narrowed(
                unlimited,
                format!("{pool_source}; provider limit: {}", gate.skipped(&skipped)),
                false,
            ));
        }
    }
    Ok(LimitedDraw::Wait(gate.skipped(&skipped)))
}

/// The crews `task` is drawn from, honouring a standing provider hold and
/// this host's provider limits when they leave any crew. When they leave
/// none, [`provider_backoff_deferral`](crate::app::task::provider_backoff_deferral) or
/// [`provider_limit_deferral`] reports why, and the draw stays as
/// it was, so an operator's explicit ship still runs.
pub(crate) fn admissible_crew_candidates(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
) -> Result<(Vec<CrewCandidate>, String, Option<RedrawReason>), OrbitError> {
    admissible_crew_candidates_for(rt, task, pools, false)
}

/// The owner-issued claim carries the task's assignment. Select from the
/// follower's normal current pool and local gates without consulting its
/// experiment assignment store.
pub(crate) fn admissible_claimed_leaf_crew_candidates(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
) -> Result<(Vec<CrewCandidate>, String, Option<RedrawReason>), OrbitError> {
    admissible_crew_candidates_for(rt, task, pools, true)
}

fn admissible_crew_candidates_for(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
    claimed_leaf: bool,
) -> Result<(Vec<CrewCandidate>, String, Option<RedrawReason>), OrbitError> {
    let (candidates, source, hold, hold_reason) = if claimed_leaf {
        task::held_claimed_leaf_crew_candidates(rt, task, pools)?
    } else {
        task::held_crew_candidates(rt, task, pools)?
    };
    let gate = provider_limit_gate(rt.host(), Utc::now());
    Ok(
        match provider_limited_candidates(
            rt,
            task,
            pools,
            hold.as_ref(),
            &gate,
            &candidates,
            &source,
        )? {
            LimitedDraw::Narrowed(candidates, source, retains_hold) => (
                candidates,
                source,
                Some(if retains_hold {
                    hold_reason.unwrap_or(RedrawReason::ProviderLimit)
                } else {
                    RedrawReason::ProviderLimit
                }),
            ),
            LimitedDraw::Unlimited | LimitedDraw::Wait(_) => (candidates, source, hold_reason),
        },
    )
}

/// When `observation` stops counting: the reset it reported; else, for an
/// exhausted error reading, the first backoff a usage-limit hold uses; else
/// its window's length, or an hour when that is unknown.
pub(in crate::app::task) fn reading_lifetime(
    observation: &ProviderLimitObservation,
) -> DateTime<Utc> {
    match (observation.resets_at, observation.window_minutes) {
        (Some(resets_at), _) => resets_at,
        (None, _) if observation.exhausted && observation.source == ProviderLimitSource::Error => {
            observation.observed_at + base_backoff(ProviderFailureClass::Limit)
        }
        (None, Some(minutes)) => observation.observed_at + Duration::minutes(minutes.into()),
        (None, None) => observation.observed_at + UNKNOWN_WINDOW_LIFETIME,
    }
}

/// When `observation` stops gating: its [`reading_lifetime`], except a stored
/// reading below exhaustion stops no later than [`THRESHOLD_GATE_LIFETIME`]
/// after it was taken, so its crews run again and refresh it. Ledger readings
/// are fresh on every read and keep their computed spend expiry.
pub(super) fn gate_lifetime(observation: &ProviderLimitObservation) -> DateTime<Utc> {
    let lifetime = reading_lifetime(observation);
    if observation.exhausted || observation.source == ProviderLimitSource::Ledger {
        lifetime
    } else {
        lifetime.min(observation.observed_at + THRESHOLD_GATE_LIFETIME)
    }
}

/// Whether `observation` is exhausted or used at or above `threshold`. A
/// threshold of 100 gates only on exhaustion.
pub(super) fn reading_at_limit(observation: &ProviderLimitObservation, threshold: u8) -> bool {
    observation.exhausted
        || (threshold < 100
            && observation
                .used_percent
                .is_some_and(|used| used >= f64::from(threshold)))
}

/// Whether a reading of `provider`'s `account`, scoped to `model` when it
/// names one, applies to `crew`. [ORB-17288] A crew account's reading
/// applies only to that crew, and the default login's (`None`) only to the
/// provider's crews without `env`.
pub(in crate::app::task) fn reading_covers(
    provider: &str,
    account: Option<&str>,
    model: Option<&str>,
    crew: &Crew,
) -> bool {
    same_provider(Some(&crew.assignment.provider), Some(provider))
        && crew.account() == account
        && model.is_none_or(|model| {
            crew.assignment
                .model
                .to_ascii_lowercase()
                .contains(&model.to_ascii_lowercase())
        })
}
