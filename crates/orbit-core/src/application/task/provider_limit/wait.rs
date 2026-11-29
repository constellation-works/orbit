//! Whether a backlog task waits out a provider usage limit, and on which
//! host, for owner readiness and the `provider_limit_wait` attention kind.
//!
//! The owner reads what each executor last declared it can run (the
//! executor census) and its own readings. A task waits on a provider limit
//! when an executor holds its crew back for a live limit and no live
//! executor would take it: none can run its crew, and none can run a member
//! of its pool when its crew was drawn from one (the redraw a pull claim
//! makes). With no census row of its own, the owner's own readings count as
//! one more executor. Only the census rows declared within the liveness
//! window count. This is an observation, never admission authority.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{
    ExecutorCensusEntry, browser_kit_unavailable, labels_unavailable_with_tag_requirements,
    os_unavailable,
};
use orbit_types::identity::{Crew, same_crew_family};
use orbit_types::task::{CrewSource, ExecutorOsLimit, TagLabelRequirements, Task, TaskStatus};
use orbit_types::workflow::provider_account_label;
use serde::Serialize;

use super::gate::ProviderLimitGate;
use crate::OrbitRuntime;
use crate::application::task::{CrewPools, TaskJobPort};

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
/// [`OrbitRuntime::provider_limit_waits`].
pub(crate) struct ProviderLimitWaits<'a> {
    pub(super) runtime: &'a OrbitRuntime,
    pub(super) census: Vec<ExecutorCensusEntry>,
    pub(super) gate: ProviderLimitGate,
    pub(super) pools: CrewPools,
    pub(super) os_limits: BTreeMap<String, ExecutorOsLimit>,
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
        if task.status != TaskStatus::Backlog || runtime.is_human_crew(task.crew.as_deref()) {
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
            if crews.unrunnable_reason(task.crew.as_deref()).is_none()
                || runtime
                    .executor_pool_redraw(
                        task,
                        crews,
                        capability.os,
                        &format!("wait:{}:{}", row.machine_id, task.id),
                    )?
                    .is_some()
            {
                return Ok(None);
            }
            if let Some(exclusion) = crews.provider_limit_exclusion(task.crew.as_deref())
                && let Some(until) = exclusion.until.filter(|until| *until > self.now)
            {
                held.push(Held {
                    crew: exclusion.crew.clone(),
                    reading: exclusion.reason.clone(),
                    host: row.machine_id.clone(),
                    until,
                });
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
            .configured_crew(task.crew.as_deref().unwrap_or(&crew))
            .or_else(|| self.configured_crew(&crew))
            .map(|crew| provider_account_label(&crew.assignment.provider, crew.account()));
        let pool_drawn = runtime
            .recorded_crew_source(task)?
            .as_ref()
            .is_some_and(CrewSource::is_automatic);
        Ok(Some(ProviderLimitWait {
            crew: task.crew.clone().unwrap_or(crew),
            provider,
            reading,
            resets_at,
            host,
            pool_drawn,
        }))
    }

    /// The owner's own readings as one more executor: the task waits when
    /// every crew it may run as here is limited, until the task's crew's
    /// limit resets.
    fn local_wait(&self, task: &Task) -> Result<Option<Held>, OrbitError> {
        let runtime = self.runtime;
        if self.gate.is_empty() {
            return Ok(None);
        }
        let Some(reading) = runtime.provider_limit_deferral(task, &self.pools, &self.gate)? else {
            return Ok(None);
        };
        let crew = task
            .crew
            .as_deref()
            .map(str::trim)
            .filter(|crew| !crew.is_empty())
            .map(str::to_string)
            .or_else(|| runtime.settings().default_crew().map(str::to_string));
        let Some(crew) = crew else {
            return Ok(None);
        };
        let Some(until) = self
            .configured_crew(&crew)
            .and_then(|configured| self.gate.limit_for(configured))
            .map(|limit| limit.until)
        else {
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
        let crews = self.runtime.settings().crews();
        crews.get(name).or_else(|| {
            crews
                .values()
                .find(|crew| same_crew_family(&crew.name, name))
        })
    }
}
