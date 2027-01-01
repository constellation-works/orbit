//! The state consumer's entry point and its per-evaluation caches.

use chrono::{DateTime, Utc};
use orbit_automation::delivery::definition_epoch;
use orbit_automation::members::{self, MemberEvaluation};
use orbit_automation::{AutomationError, automation_error_to_orbit};
use orbit_common::OrbitError;
use orbit_types::workflow::RoutineDefinition;
use orbit_types::workflow::automation::members::*;
use orbit_types::workflow::automation::*;
use std::cell::RefCell;
use std::collections::BTreeMap;

use super::Host;
use crate::app::automation::SourceCache;
use crate::app::automation::incidents::IncidentSession;
use crate::app::automation::preparation::InstructionSnapshot;
use crate::app::automation::source::Source;
use crate::app::automation::{PinOwner, consumer_key, preparation};
use crate::runtime::Run;

impl<'a> Host<'a> {
    pub(crate) fn new(
        runtime: &'a Run,
        routine: &'a str,
        trigger: &'a StateTrigger,
        dry_run: bool,
        now: DateTime<Utc>,
    ) -> Self {
        let task_pilot_routine = trigger.kind == StateTriggerKind::PreparationEligible
            && preparation::is_task_pilot_routine(runtime.base(), routine);
        Self {
            runtime,
            routine,
            task_pilot_routine,
            trigger,
            dry_run,
            now,
            policy: preparation::resolve_policy(runtime.base(), Some(trigger)),
            incidents: RefCell::new(IncidentSession::new()),
            instructions: RefCell::new(BTreeMap::new()),
            owner: RefCell::new(None),
            head: RefCell::new(None),
            inspection_cache: None,
            pass_cache: None,
            pilot_hold: RefCell::new(None),
            resident_now: std::cell::Cell::new(None),
            notice_now: std::cell::Cell::new(None),
            notice_scan: RefCell::new(None),
            guard: None,
            guard_verdict: RefCell::new(None),
        }
    }

    pub(super) fn source(&self) -> Source<'_> {
        let root = &self.runtime.base().paths().repo_root;
        if self.dry_run {
            match self.inspection_cache {
                Some(cache) => Source::read_only_with_cache(root, cache, self.runtime.base().env()),
                None => Source::read_only(root, self.runtime.base().env()),
            }
        } else {
            Source::new(root, self.runtime.base().env())
        }
    }

    pub(super) fn owner(&self) -> Result<PinOwner, AutomationError> {
        if let Some(owner) = self.owner.borrow().as_ref() {
            return Ok(owner.clone());
        }
        let owner = PinOwner::of(self.runtime.stored(), &self.source())?;
        *self.owner.borrow_mut() = Some(owner.clone());
        Ok(owner)
    }

    pub(super) fn eligibility(&self) -> &PreparationEligibility {
        &self.policy.eligibility
    }

    /// One instruction snapshot per revision serves every task on a page.
    fn instructions(&self, revision: &str) -> Result<InstructionSnapshot, AutomationError> {
        if let Some(snapshot) = self.instructions.borrow().get(revision) {
            return Ok(snapshot.clone());
        }
        let snapshot = preparation::instructions(self.runtime.base(), revision)?;
        self.instructions
            .borrow_mut()
            .insert(revision.to_string(), snapshot.clone());
        Ok(snapshot)
    }

    pub(super) fn fingerprint(
        &self,
        task: &orbit_types::task::Task,
        revision: &str,
    ) -> Result<String, AutomationError> {
        preparation::fingerprint_with_instructions(
            self.runtime.host(),
            task,
            revision,
            &|revision| self.instructions(revision),
            &self.policy,
        )
    }

    #[cfg(test)]
    pub(crate) fn set_guard_for_test(&mut self, guard: Option<String>) {
        self.guard = guard;
    }
}

pub(crate) fn evaluate(
    runtime: &Run,
    definition: &RoutineDefinition,
    dry_run: bool,
    now: DateTime<Utc>,
    pass_cache: Option<&SourceCache>,
) -> Result<AutomationDiagnostic, OrbitError> {
    evaluate_with_caches(runtime, definition, dry_run, now, None, pass_cache)
}

pub(crate) fn evaluate_with_cache(
    runtime: &Run,
    definition: &RoutineDefinition,
    dry_run: bool,
    now: DateTime<Utc>,
    cache: Option<&SourceCache>,
) -> Result<AutomationDiagnostic, OrbitError> {
    evaluate_with_caches(runtime, definition, dry_run, now, cache, None)
}

fn evaluate_with_caches(
    runtime: &Run,
    definition: &RoutineDefinition,
    dry_run: bool,
    now: DateTime<Utc>,
    inspection_cache: Option<&SourceCache>,
    pass_cache: Option<&SourceCache>,
) -> Result<AutomationDiagnostic, OrbitError> {
    let trigger = definition
        .trigger
        .state
        .as_ref()
        .ok_or_else(|| OrbitError::InvalidInput("not a state routine".into()))?;

    let consumer = consumer_key(runtime.stored(), "routine", &definition.name)?;

    // Timing edits apply to pending work; the active attempt retains its budget.
    let epoch = definition_epoch(&(
        &trigger.kind,
        &trigger.owner_machine,
        &trigger.branch,
        &definition.target,
    ))
    .map_err(automation_error_to_orbit)?;

    let owned =
        Some(trigger.owner_machine.as_str()) == runtime.stored().automation_machine_identity();

    let mut effective = trigger.clone();
    effective.retries = effective.retries.min(definition.policy.retries.max);

    let mut host = Host::new(runtime, &definition.name, &effective, dry_run, now);
    host.resident_now.set(Some(now));
    host.notice_now.set(Some(now));
    host.inspection_cache = inspection_cache;
    host.pass_cache = pass_cache;
    host.guard = definition.trigger.when.clone();
    members::evaluate(
        &runtime.stored().sqlite_store()?,
        &host,
        MemberEvaluation {
            consumer: &consumer,
            epoch: &epoch,
            trigger: &effective,
            enabled: definition.enabled && owned,
            dry_run,
            now,
        },
    )
    .map_err(automation_error_to_orbit)
}
