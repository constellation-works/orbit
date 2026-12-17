//! Admission under a provider failure hold [ORB-14266].
//!
//! Run finalization holds a task whose run its provider failed
//! (`runtime::run::task_coupling::provider_hold`). While the hold stands, the task's crew is
//! drawn from the crews it does not exclude: its own crew or pool first, then
//! the other enabled members of its purpose pool, then its complexity pool,
//! then the workspace default. When the hold excludes every one, the local
//! drain's backlog snapshot defers the task until the hold's `not_before`.
//!
//! [ORB-14697] A usage-limit hold on a task whose crew is its explicit choice
//! follows `workflow.provider_limit_explicit_crews`: under `wait` it does not
//! redirect the task, which waits out the hold instead.
//!
//! [ORB-16379] Local admission reads the task's hold as this machine sees
//! it, so an unavailable hold placed on another host excludes here only the
//! crews it carries from an earlier standing hold. It also widens the hold by
//! this host's live crew outages, so one failed login keeps every task off
//! that crew here until the outage lapses. Pull admission
//! reads the hold as the executor's machine sees it and leaves the owner's
//! outages out: they are not the executor's.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_config::ProviderLimitExplicitCrews;
use orbit_types::identity::Crew;
use orbit_types::task::{CrewSource, RedrawReason, Task, TaskHistoryEntry, TaskStatus};
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::{
    ProviderCrewOutage, ProviderFailureClass, ProviderFailureHold, V2AuditEvent, V2AuditEventKind,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use crate::app::task;
use crate::app::task::CrewCandidate;
use crate::app::task::provider_limit::{reading_covers, reading_lifetime};
use crate::app::task::{CrewPools, TaskCrewPoolPort};
use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run::task_coupling::provider_hold::{
    same_provider, standing_provider_hold_with_at_from_history,
};

thread_local! {
    static PROVIDER_PASS_DEPTH: Cell<u32> = const { Cell::new(0) };
    static PROVIDER_PASS: RefCell<Option<ProviderPassState>> = const { RefCell::new(None) };
}

/// The held draw, its standing hold, and the reason represented in its source.
type HeldCandidates = (
    Vec<CrewCandidate>,
    String,
    Option<ProviderFailureHold>,
    Option<RedrawReason>,
);

/// One admission snapshot's provider-outage and provider-limit reads and the
/// adjusted holds they produced. Nested snapshots share the outer read.
struct ProviderPassState {
    reads: ProviderPassReads,
    holds: BTreeMap<String, Option<ProviderFailureHold>>,
}

#[derive(Clone)]
struct ProviderPassReads {
    outages: Vec<ProviderCrewOutage>,
    limits: Vec<ProviderLimitObservation>,
    muse_successes: MuseSuccesses,
}

#[derive(Clone, Default)]
struct MuseAccountOutcome {
    success_started: Option<DateTime<Utc>>,
    unavailable_finished: Option<DateTime<Utc>>,
}

/// Local, completed Muse invocations that can release an unavailable hold.
/// Compare the invocation's start with the failure so an earlier in-flight
/// request finishing late cannot release a newer outage.
#[derive(Clone, Default)]
pub(super) struct MuseSuccesses {
    since: Option<DateTime<Utc>>,
    accounts: BTreeMap<Option<String>, MuseAccountOutcome>,
}

impl MuseSuccesses {
    pub(super) fn read(
        rt: &Stored,
        outages: &[ProviderCrewOutage],
        hold: Option<(&ProviderFailureHold, DateTime<Utc>)>,
        now: DateTime<Utc>,
    ) -> Self {
        let since = outages
            .iter()
            .filter(|outage| is_muse(outage.provider.as_deref()))
            .map(|outage| outage.observed_at)
            .chain(
                hold.filter(|(hold, _)| {
                    is_muse_unavailable(hold) && hold.applies_on(rt.automation_machine_identity())
                })
                .map(|(_, at)| at),
            )
            .min();
        let Some(since) = since else {
            return Self::default();
        };
        Self::read_since(rt, since, now).unwrap_or_else(|error| {
            tracing::warn!("could not read successful Muse invocations: {error}");
            Self::default()
        })
    }

    fn read_since(
        rt: &Stored,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Self, OrbitError> {
        let rows = rt.list_v2_audit_events(orbit_store::V2AuditEventFilter {
            since: Some(since),
            source: Some("v2_envelope".into()),
            event_type: Some("provider.invocation.observed".into()),
            limit: Some(1000),
            ..Default::default()
        })?;
        let mut accounts = BTreeMap::<_, MuseAccountOutcome>::new();
        for row in rows {
            let Ok(event) = serde_json::from_str::<V2AuditEvent>(&row.payload_json) else {
                continue;
            };
            let V2AuditEventKind::ProviderInvocationObserved {
                provider,
                account,
                started_at,
                finished_at,
                success,
                failure_class,
                ..
            } = event.kind
            else {
                continue;
            };
            if !is_muse(Some(&provider))
                || (!success && failure_class != Some(ProviderFailureClass::Unavailable))
                || finished_at <= since
                || started_at > finished_at
                || finished_at > now
            {
                continue;
            }
            let Some(run) = rt.stores().jobs().get_job_run(&row.run_id)? else {
                continue;
            };
            if run.executed_on.as_ref().is_some_and(|location| {
                Some(location.machine_id.as_str()) != rt.automation_machine_identity()
            }) {
                continue;
            }
            let latest = accounts.entry(account).or_default();
            if success {
                latest.success_started = latest.success_started.max(Some(started_at));
            } else {
                // A newer outage can have a shorter backoff and leave the
                // existing crew outage row in place.
                latest.unavailable_finished = latest.unavailable_finished.max(Some(finished_at));
            }
        }
        Ok(Self {
            since: Some(since),
            accounts,
        })
    }

    pub(super) fn retain_outages(&self, base: &Base, outages: &mut Vec<ProviderCrewOutage>) {
        outages.retain(|outage| {
            !is_muse(outage.provider.as_deref())
                || orbit_types::identity::find_crew(&outage.crew, base.settings().crews())
                    .is_none_or(|crew| {
                        !self.recovered(&crew.account().map(str::to_owned), outage.observed_at)
                    })
        });
    }

    pub(super) fn releases_hold(
        &self,
        rt: &Stored,
        hold: &ProviderFailureHold,
        at: DateTime<Utc>,
    ) -> bool {
        is_muse_unavailable(hold)
            && hold.applies_on(rt.automation_machine_identity())
            && self.recovered(&hold.account, at)
    }

    fn recovered(&self, account: &Option<String>, at: DateTime<Utc>) -> bool {
        self.accounts.get(account).is_some_and(|outcome| {
            outcome.success_started > Some(at).max(outcome.unavailable_finished)
        })
    }
}

/// Keeps one `provider_crew_outages` and `provider_limits` query for every
/// hold check in a backlog snapshot. Drop it when the snapshot returns; later
/// admission work must not reuse a hold cached for that population.
#[must_use = "dropping the guard ends the admission provider pass"]
pub(crate) struct AdmissionProviderPass;

impl AdmissionProviderPass {
    /// Read this host's crew outages and provider limits once. A nested
    /// snapshot reuses the outer read and does not clear it on the way out.
    pub(crate) fn enter(runtime: &Stored) -> Self {
        let depth = PROVIDER_PASS_DEPTH.with(|depth| {
            let next = depth.get().saturating_add(1);
            depth.set(next);
            next
        });
        if depth == 1 {
            let now = Utc::now();
            let mut outages = runtime.provider_crew_outages(now).unwrap_or_else(|error| {
                tracing::warn!("could not read this host's provider outages: {error}");
                Vec::new()
            });
            let muse_successes = MuseSuccesses::read(runtime, &outages, None, now);
            muse_successes.retain_outages(runtime.base(), &mut outages);
            let limits = runtime.provider_limits().unwrap_or_else(|error| {
                tracing::warn!("could not read this host's provider usage limits: {error}");
                Vec::new()
            });
            PROVIDER_PASS.with(|state| {
                *state.borrow_mut() = Some(ProviderPassState {
                    reads: ProviderPassReads {
                        outages,
                        limits,
                        muse_successes,
                    },
                    holds: BTreeMap::new(),
                });
            });
        }
        Self
    }
}

impl Drop for AdmissionProviderPass {
    fn drop(&mut self) {
        PROVIDER_PASS_DEPTH.with(|depth| {
            let next = depth.get().saturating_sub(1);
            depth.set(next);
            if next == 0 {
                PROVIDER_PASS.with(|state| *state.borrow_mut() = None);
            }
        });
    }
}

/// The hold this host's local admission draws `task` under: its standing
/// hold as this machine sees it, with any usage-limit exclusions cleared by a
/// newer below-100% host reading or a recovered Muse account released, then
/// widened by this host's open crew outages. A hold that excludes no crew already
/// defers the task, so it is not widened. Outages alone make an unavailable
/// hold naming the latest outage's run. An unreadable store is logged and
/// changes nothing.
pub(crate) fn admission_provider_hold(rt: &Stored, task: &Task) -> Option<ProviderFailureHold> {
    if let Some(hold) = cached_admission_hold(&task.id) {
        return hold;
    }
    let now = Utc::now();
    let standing = (task.status == TaskStatus::Backlog)
        .then(|| {
            task::get_task_history(rt, &task.id).unwrap_or_else(|error| {
                tracing::warn!(task_id = %task.id, "could not read provider failure hold: {error}");
                Vec::new()
            })
        })
        .and_then(|history| standing_provider_hold_with_at_from_history(task, &history, now));
    if let Some(reads) = pass_reads() {
        return admission_hold_from_reads(rt, standing, &reads, now);
    }
    let mut outages = rt.provider_crew_outages(now).unwrap_or_else(|error| {
        tracing::warn!("could not read this host's provider outages: {error}");
        Vec::new()
    });
    let successes = MuseSuccesses::read(
        rt,
        &outages,
        standing.as_ref().map(|(hold, at)| (hold, *at)),
        now,
    );
    successes.retain_outages(rt.base(), &mut outages);
    let hold = local_hold(rt, standing, &successes).and_then(|(hold, held_at)| {
        if hold.class != ProviderFailureClass::Limit {
            return Some(hold);
        }
        let limits = rt.provider_limits().unwrap_or_else(|error| {
            tracing::warn!("could not read this host's provider usage limits: {error}");
            Vec::new()
        });
        relieve_limit_hold(rt.base(), hold, held_at, &limits, now)
    });
    widen_with_outages(rt.base(), hold, &outages)
}

/// Cache the adjusted hold for `id` from history the snapshot already
/// read. A hold that excludes no crew is not widened. Outside a pass
/// this records nothing.
pub(crate) fn remember_admission_provider_holds<'a>(
    rt: &Stored,
    rows: impl Iterator<Item = (&'a str, &'a Task, &'a [TaskHistoryEntry])>,
) {
    let Some(reads) = pass_reads() else {
        return;
    };
    let now = Utc::now();
    let mut remembered = BTreeMap::new();
    for (id, task, history) in rows {
        let standing = standing_provider_hold_with_at_from_history(task, history, now);
        remembered.insert(
            id.to_string(),
            admission_hold_from_reads(rt, standing, &reads, now),
        );
    }
    PROVIDER_PASS.with(|state| {
        if let Some(pass) = state.borrow_mut().as_mut() {
            pass.holds.extend(remembered);
        }
    });
}

/// The crews `task` may be admitted to under a standing hold, or `None`
/// when the hold excludes every crew it could run as. A hold that excludes
/// no crew at all leaves nothing to narrow, so it is `None` as well.
/// `candidates` and `source` are the draw without the hold; the fallbacks
/// are the task's purpose pool, then its complexity pool, then the
/// workspace default.
pub(crate) fn provider_held_candidates(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
    hold: &ProviderFailureHold,
    candidates: &[CrewCandidate],
    source: &str,
) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
    if hold.excluded_crews.is_empty() {
        return Ok(None);
    }
    let permitted = |candidates: &[CrewCandidate]| -> Vec<CrewCandidate> {
        candidates
            .iter()
            .filter(|candidate| !hold.excludes(&candidate.crew.name))
            .cloned()
            .collect()
    };
    let drawable = |candidates: &[CrewCandidate]| candidates.iter().any(|c| c.weight > 0);
    let held = |source: &str| {
        format!(
            "{source}; provider hold excludes {} until {}",
            hold.excluded_crews.join(", "),
            hold.not_before.to_rfc3339()
        )
    };
    let own = permitted(candidates);
    if drawable(&own) {
        return Ok(Some((own, held(source))));
    }
    if hold.class == ProviderFailureClass::Limit
        && rt.host().provider_limit_policy().explicit_crews == ProviderLimitExplicitCrews::Wait
        && task::explicit_task_crew(rt, task)?
    {
        return Ok(None);
    }
    // A collapsed `purpose:` or `type:` assignment names only the chosen
    // member. Retry the pool's other enabled members before the
    // complexity pool.
    if matches!(
        CrewSource::parse(source),
        CrewSource::Purpose(_) | CrewSource::Type { .. }
    ) && let Some((pool, pool_source)) =
        crate::app::port::TaskJob(rt).assigned_pool_candidates(task)?
    {
        let pool = permitted(&pool);
        if drawable(&pool) {
            return Ok(Some((pool, held(&pool_source))));
        }
    }
    if let Some((pool, pool_source)) =
        crate::app::port::TaskJob(rt).complexity_pool_members(task.complexity, pools)?
    {
        let pool = permitted(&pool);
        if drawable(&pool) {
            return Ok(Some((pool, held(&pool_source))));
        }
    }
    if let Ok(default) = rt.host().resolve_crew_for_task(None, None)
        && !hold.excludes(&default.name)
    {
        return Ok(Some((
            vec![CrewCandidate {
                crew: default,
                weight: 1,
                auto_effort: None,
            }],
            held("default"),
        )));
    }
    Ok(None)
}

/// Why `task` waits out a provider failure hold at this admission:
/// `Some` when the hold excludes every crew it could run as, `None` when
/// no hold stands or another crew may take it.
pub(crate) fn provider_backoff_deferral(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
) -> Result<Option<String>, OrbitError> {
    let Some(hold) = admission_provider_hold(rt.stored(), task) else {
        return Ok(None);
    };
    // A hold that excludes no crew has no draw to narrow, so it defers
    // whatever the task would otherwise draw, even when that draw fails.
    if !hold.excluded_crews.is_empty() {
        let (candidates, source) =
            crate::app::port::TaskJob(rt).crew_candidates_before_holds(task, pools)?;
        if provider_held_candidates(rt, task, pools, &hold, &candidates, &source)?.is_some() {
            return Ok(None);
        }
    }
    let excluded = if hold.excluded_crews.is_empty() {
        "the run resolved no crew to exclude".to_string()
    } else {
        format!(
            "every crew the task may run as ({}) is excluded",
            hold.excluded_crews.join(", ")
        )
    };
    Ok(Some(format!(
        "run {} ended with {}; {excluded} until {}",
        hold.run_id,
        hold.class.as_str(),
        hold.not_before.to_rfc3339()
    )))
}

/// The crews `task` is drawn from before this host's provider limits:
/// its unheld draw, narrowed by a standing provider hold when the hold
/// leaves any crew, and that hold.
pub(crate) fn held_crew_candidates(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
) -> Result<HeldCandidates, OrbitError> {
    held_crew_candidates_for(rt, task, pools, false)
}

/// Candidate routing for an owner-issued claimed leaf. Its snapshot is
/// authoritative for assignment provenance, while follower-local holds
/// still narrow the normal current pool.
pub(crate) fn held_claimed_leaf_crew_candidates(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
) -> Result<HeldCandidates, OrbitError> {
    held_crew_candidates_for(rt, task, pools, true)
}

fn held_crew_candidates_for(
    rt: &Run,
    task: &Task,
    pools: &CrewPools,
    claimed_leaf: bool,
) -> Result<HeldCandidates, OrbitError> {
    let (candidates, source) = if claimed_leaf {
        crate::app::port::TaskJob(rt).claimed_leaf_candidates_before_holds(task, pools)?
    } else {
        crate::app::port::TaskJob(rt).crew_candidates_before_holds(task, pools)?
    };
    let Some(hold) = admission_provider_hold(rt.stored(), task) else {
        return Ok((candidates, source, None, None));
    };
    let held = provider_held_candidates(rt, task, pools, &hold, &candidates, &source)?;
    let reason = held.is_some().then_some(RedrawReason::ProviderHold);
    let (candidates, source) = held.unwrap_or((candidates, source));
    Ok((candidates, source, Some(hold), reason))
}

fn cached_admission_hold(id: &str) -> Option<Option<ProviderFailureHold>> {
    if PROVIDER_PASS_DEPTH.with(|depth| depth.get()) == 0 {
        return None;
    }
    PROVIDER_PASS.with(|state| {
        state
            .borrow()
            .as_ref()
            .and_then(|pass| pass.holds.get(id).cloned())
    })
}

fn pass_reads() -> Option<ProviderPassReads> {
    if PROVIDER_PASS_DEPTH.with(|depth| depth.get()) == 0 {
        return None;
    }
    PROVIDER_PASS.with(|state| state.borrow().as_ref().map(|pass| pass.reads.clone()))
}

fn admission_hold_from_reads(
    rt: &Stored,
    standing: Option<(ProviderFailureHold, DateTime<Utc>)>,
    reads: &ProviderPassReads,
    now: DateTime<Utc>,
) -> Option<ProviderFailureHold> {
    let task_successes = standing
        .as_ref()
        .filter(|(hold, at)| {
            is_muse_unavailable(hold) && reads.muse_successes.since.is_none_or(|since| since > *at)
        })
        .map(|(hold, at)| MuseSuccesses::read(rt, &[], Some((hold, *at)), now));
    let successes = task_successes.as_ref().unwrap_or(&reads.muse_successes);
    let hold = local_hold(rt, standing, successes)
        .and_then(|(hold, at)| relieve_limit_hold(rt.base(), hold, at, &reads.limits, now));
    widen_with_outages(rt.base(), hold, &reads.outages)
}

fn is_muse(provider: Option<&str>) -> bool {
    same_provider(provider, Some("muse"))
}

fn is_muse_unavailable(hold: &ProviderFailureHold) -> bool {
    hold.class == ProviderFailureClass::Unavailable && is_muse(hold.provider.as_deref())
}

fn local_hold(
    rt: &Stored,
    standing: Option<(ProviderFailureHold, DateTime<Utc>)>,
    successes: &MuseSuccesses,
) -> Option<(ProviderFailureHold, DateTime<Utc>)> {
    let (mut hold, at) = standing?;
    let machine = rt.automation_machine_identity();
    if successes.releases_hold(rt, &hold, at) {
        let crews = rt.base().settings().crews();
        hold.excluded_crews.retain(|name| {
            orbit_types::identity::find_crew(name, crews).is_none_or(|crew| {
                !is_muse(Some(&crew.assignment.provider))
                    || crew.account() != hold.account.as_deref()
            })
        });
        if hold.excluded_crews.is_empty() && hold.carried_crews.is_empty() {
            return None;
        }
    }
    Some((hold.on_machine(machine)?, at))
}

/// Drop crews covered by a newer below-100% host reading of the same provider
/// account from a standing usage-limit hold. Capacity, unavailable and refusal
/// holds are returned unchanged.
fn relieve_limit_hold(
    runtime: &Base,
    mut hold: ProviderFailureHold,
    held_at: DateTime<Utc>,
    observations: &[ProviderLimitObservation],
    now: DateTime<Utc>,
) -> Option<ProviderFailureHold> {
    if hold.class != ProviderFailureClass::Limit || observations.is_empty() {
        return Some(hold);
    }
    let is_clearing = |observation: &ProviderLimitObservation| {
        observation.source == ProviderLimitSource::Event
            && observation.gating
            && !observation.exhausted
            && observation
                .used_percent
                .is_some_and(|used| used.is_finite() && used < 100.0)
            && observation.observed_at > held_at
    };
    let is_exhausted = |observation: &ProviderLimitObservation| {
        observation.gating
            && (observation.exhausted
                || observation
                    .used_percent
                    .is_some_and(|used| !used.is_finite() || used >= 100.0))
    };
    if hold.excluded_crews.is_empty() {
        let Some(provider) = hold.provider.as_deref() else {
            return Some(hold);
        };
        let newest_clearing = observations
            .iter()
            .filter(|observation| {
                is_clearing(observation)
                    && same_provider(Some(provider), Some(&observation.provider))
                    && observation.account == hold.account
            })
            .map(|observation| observation.observed_at)
            .max();
        let Some(clearing_at) = newest_clearing else {
            return Some(hold);
        };
        let still_exhausted = observations.iter().any(|observation| {
            is_exhausted(observation)
                && same_provider(Some(provider), Some(&observation.provider))
                && observation.account == hold.account
                && reading_lifetime(observation) > now
                && (observation.source == ProviderLimitSource::Event
                    || observation.observed_at >= clearing_at)
        });
        return still_exhausted.then_some(hold);
    }
    let registry = runtime.settings().crews();
    let crew_released =
        |crew: &Crew| -> bool {
            if !hold.provider.as_deref().is_none_or(|provider| {
                same_provider(Some(provider), Some(&crew.assignment.provider))
            }) || crew.account() != hold.account.as_deref()
            {
                return false;
            }
            let newest_clearing = observations
                .iter()
                .filter(|observation| {
                    is_clearing(observation)
                        && reading_covers(
                            &observation.provider,
                            observation.account.as_deref(),
                            observation.model.as_deref(),
                            crew,
                        )
                })
                .map(|observation| observation.observed_at)
                .max();
            let Some(clearing_at) = newest_clearing else {
                return false;
            };
            !observations.iter().any(|observation| {
                is_exhausted(observation)
                    && reading_lifetime(observation) > now
                    && reading_covers(
                        &observation.provider,
                        observation.account.as_deref(),
                        observation.model.as_deref(),
                        crew,
                    )
                    && (observation.source == ProviderLimitSource::Event
                        || observation.observed_at >= clearing_at)
            })
        };
    hold.excluded_crews.retain(|excluded| {
        orbit_types::identity::find_crew(excluded, registry)
            .is_none_or(|crew| !crew_released(&crew))
    });
    (!hold.excluded_crews.is_empty()).then_some(hold)
}

/// Widen `hold` by `outages`. A hold that already excludes no crew is
/// returned unchanged: it defers the task, so outages must not narrow it.
fn widen_with_outages(
    runtime: &Base,
    hold: Option<ProviderFailureHold>,
    outages: &[ProviderCrewOutage],
) -> Option<ProviderFailureHold> {
    if hold
        .as_ref()
        .is_some_and(|hold| hold.excluded_crews.is_empty())
    {
        return hold;
    }
    // A crew of the same name configured on another provider is not the
    // one whose login failed.
    let registry = runtime.settings().crews();
    let mut matching = outages.iter().filter(|outage| {
        outage.provider.is_none()
            || orbit_types::identity::find_crew(&outage.crew, registry).is_none_or(|crew| {
                same_provider(Some(&crew.assignment.provider), outage.provider.as_deref())
            })
    });
    let Some(latest) = matching.next() else {
        return hold;
    };
    let mut hold = hold.unwrap_or_else(|| ProviderFailureHold {
        class: ProviderFailureClass::Unavailable,
        provider: latest.provider.clone(),
        account: None,
        excluded_crews: Vec::new(),
        machine: None,
        carried_crews: Vec::new(),
        not_before: latest.until,
        run_id: latest.run_id.clone(),
    });
    for outage in std::iter::once(latest).chain(matching) {
        hold.excluded_crews.push(outage.crew.clone());
        hold.not_before = hold.not_before.max(outage.until);
    }
    hold.excluded_crews.sort();
    hold.excluded_crews.dedup();
    Some(hold)
}
