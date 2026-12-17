//! Whether a backlog task waits out a provider usage limit, and on which
//! host, for owner readiness and the `provider_limit_wait` attention kind.
//!
//! The owner reads what each executor last declared it can run (the
//! executor census) and its own readings. A task waits on a provider limit
//! when an executor holds its crew back for a live limit and no live
//! executor would take it: none can run its crew, and none can run a member
//! of its pool when its crew was drawn from one (the redraw a pull claim
//! makes). With no live census row of its own, the owner's own readings
//! count as one more executor. Follower rows count within the liveness
//! window; the owner's row also requires its declaring drain to still be
//! running. This is an observation, never admission authority.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{
    ExecutorCensusEntry, browser_kit_unavailable, labels_unavailable_with_tag_requirements,
    os_unavailable,
};
use orbit_types::identity::{Crew, same_crew_family};
use orbit_types::task::{CrewSource, ExecutorOsLimit, TagLabelRequirements, Task, TaskStatus};
use orbit_types::workflow::{CrewExclusionSource, provider_account_label};
use serde::Serialize;

use super::gate::ProviderLimitGate;
use super::gate::first_local_limit_reset;
use crate::app::task::{CrewPools, TaskCrewPoolPort};
use crate::runtime::Run;

/// One task's provider-limit wait.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ProviderLimitWait {
    /// The crew the task would run as.
    pub(crate) crew: String,
    /// The crew's provider, with its account when the crew is its own; absent
    /// when this host does not configure the crew.
    pub(crate) provider: Option<String>,
    /// The reading against the limit, as the holding host words it.
    pub(crate) reading: String,
    /// When the reading resets and the crew may run again.
    pub(crate) resets_at: DateTime<Utc>,
    /// The machine whose reading holds the task.
    pub(crate) host: String,
    /// Whether the task's crew was drawn from a pool, so clearing it draws
    /// again.
    pub(crate) pool_drawn: bool,
}

/// One executor's hold on a task: the crew, the reading, the host and when
/// the limit resets.
struct Held {
    crew: String,
    reading: String,
    host: String,
    until: DateTime<Utc>,
}

/// What one read of every backlog task's provider-limit wait shares: the
/// census, this host's limits and the owner's policies, read once by
/// [`super::gate::provider_limit_waits`].
pub(crate) struct ProviderLimitWaits<'a> {
    pub(super) runtime: &'a Run,
    pub(super) census: Vec<ExecutorCensusEntry>,
    pub(super) gate: ProviderLimitGate,
    pub(super) pools: CrewPools,
    pub(super) os_limits: std::collections::BTreeMap<String, ExecutorOsLimit>,
    pub(super) tag_label_requirements: TagLabelRequirements,
    pub(super) machine_id: String,
    pub(super) now: DateTime<Utc>,
}

impl ProviderLimitWaits<'_> {
    /// `task`'s provider-limit wait, or `None` when it does not wait on one:
    /// it is not in `backlog`, it is operator work, a live executor would
    /// take it, or no executor holds it for a live limit.
    pub(crate) fn wait_for(&self, task: &Task) -> Result<Option<ProviderLimitWait>, OrbitError> {
        let runtime = self.runtime;
        if task.status != TaskStatus::Backlog || runtime.host().is_human_crew(task.crew.as_deref())
        {
            return Ok(None);
        }
        let mut held: Vec<Held> = Vec::new();
        let mut own_row = false;
        for row in &self.census {
            own_row |= row.machine_id == self.machine_id;
            let capability = &row.capability;
            // An executor that cannot run the task for its OS, browser kit or
            // labels neither takes it nor holds it for a limit.
            if os_unavailable(capability.os, task, &self.os_limits).is_some()
                || browser_kit_unavailable(capability.browser_kit, task).is_some()
                || labels_unavailable_with_tag_requirements(
                    capability.os,
                    &capability.labels,
                    task,
                    &self.tag_label_requirements,
                )
                .is_some()
            {
                continue;
            }
            let Some(crews) = capability.crews.as_ref() else {
                return Ok(None);
            };
            let redrawn = match read_limit_or_disabled(
                crate::app::port::TaskJob(runtime).executor_pool_redraw(
                    task,
                    crews,
                    capability.os,
                    &format!("wait:{}:{}", row.machine_id, task.id),
                ),
            )? {
                LimitRead::NotALimit => return Ok(None),
                LimitRead::Value(view) => view,
            };
            if crews.unrunnable_reason(task.crew.as_deref()).is_none() || redrawn.is_some() {
                return Ok(None);
            }
            // Replay the claim at each reset, retaining other exclusions and
            // the executor's OS. This uses the same pool and pin policy as a
            // fresh pull instead of guessing which excluded crews are eligible.
            let mut resets = crews
                .excluded
                .iter()
                .filter(|entry| entry.source == CrewExclusionSource::ProviderLimit)
                .filter_map(|entry| entry.until.filter(|until| *until > self.now))
                .collect::<Vec<_>>();
            resets.sort_unstable();
            resets.dedup();
            for until in resets {
                let mut future = crews.clone();
                let expired = future
                    .excluded
                    .iter()
                    .filter(|entry| {
                        entry.source == CrewExclusionSource::ProviderLimit
                            && entry.until.is_some_and(|reset| reset <= until)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                future.excluded.retain(|entry| !expired.contains(entry));
                if let Some(runnable) = &mut future.runnable {
                    runnable.extend(expired.iter().map(|entry| entry.crew.clone()));
                }
                let chosen = if future.unrunnable_reason(task.crew.as_deref()).is_none() {
                    task.crew.clone().or_else(|| future.default_crew.clone())
                } else {
                    match read_limit_or_disabled(
                        crate::app::port::TaskJob(runtime).executor_pool_redraw(
                            task,
                            &future,
                            capability.os,
                            &format!("wait:{}:{}", row.machine_id, task.id),
                        ),
                    )? {
                        LimitRead::NotALimit => return Ok(None),
                        LimitRead::Value(view) => view.and_then(|view| view.crew),
                    }
                };
                if let Some(exclusion) = chosen.as_deref().and_then(|crew| {
                    expired.iter().find(|entry| {
                        same_crew_family(&entry.crew, crew) && entry.until == Some(until)
                    })
                }) {
                    held.push(Held {
                        crew: exclusion.crew.clone(),
                        reading: exclusion.reason.clone(),
                        host: row.machine_id.clone(),
                        until,
                    });
                    break;
                }
            }
        }
        if !own_row && let Some(local) = self.local_wait(task)? {
            held.push(local);
        }
        // The task may run once the soonest of its limits resets.
        let Some(Held {
            crew,
            reading,
            host,
            until: resets_at,
        }) = held.into_iter().min_by_key(|held| held.until)
        else {
            return Ok(None);
        };
        let provider = self
            .configured_crew(&crew)
            .map(|crew| provider_account_label(&crew.assignment.provider, crew.account()));
        let pool_drawn = crate::app::port::TaskJob(runtime)
            .recorded_crew_source(task)?
            .as_ref()
            .is_some_and(CrewSource::is_automatic);
        Ok(Some(ProviderLimitWait {
            crew,
            provider,
            reading,
            resets_at,
            host,
            pool_drawn,
        }))
    }

    /// The owner's own readings as one more executor: the task waits when
    /// every crew it may run as here is limited, until one can run.
    fn local_wait(&self, task: &Task) -> Result<Option<Held>, OrbitError> {
        let runtime = self.runtime;
        if self.gate.is_empty() {
            return Ok(None);
        }
        let Some((crew, reading, until)) = (match read_limit_or_disabled(first_local_limit_reset(
            runtime,
            task,
            &self.pools,
            &self.gate,
        ))? {
            LimitRead::NotALimit => return Ok(None),
            LimitRead::Value(reset) => reset,
        }) else {
            return Ok(None);
        };
        Ok(Some(Held {
            crew,
            reading,
            host: self.machine_id.clone(),
            until,
        }))
    }

    /// The configured crew `name` names, exactly or by crew family.
    fn configured_crew(&self, name: &str) -> Option<&Crew> {
        let crews = self.runtime.base().settings().crews();
        crews.get(name).or_else(|| {
            crews
                .values()
                .find(|crew| same_crew_family(&crew.name, name))
        })
    }
}

/// A provider-limit read, or the signal that the failure is a disabled
/// crew rather than a usage limit.
enum LimitRead<T> {
    Value(T),
    /// `[crews.<name>] enabled = false`. Not a rate-limit wait.
    NotALimit,
}

/// Map a disabled-crew or retired built-in crew refusal to
/// [`LimitRead::NotALimit`]. Every other error still fails the read, so a real
/// store or policy failure is not reported as "this task is not waiting".
fn read_limit_or_disabled<T>(result: Result<T, OrbitError>) -> Result<LimitRead<T>, OrbitError> {
    match result {
        Ok(value) => Ok(LimitRead::Value(value)),
        Err(OrbitError::InvalidInput(message))
            if orbit_config::is_disabled_crew_message(&message) =>
        {
            Ok(LimitRead::NotALimit)
        }
        Err(
            OrbitError::InvalidInput(message) | OrbitError::InvalidInputDiagnostic { message, .. },
        ) if orbit_config::is_retired_builtin_crew_message(&message) => Ok(LimitRead::NotALimit),
        Err(error) => Err(error),
    }
}
