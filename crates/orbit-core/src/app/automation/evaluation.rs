//! Delivery evaluation of auto-tasks and routines against this host.

use chrono::{DateTime, Utc};
use orbit_automation::delivery::{self, ActionOutcome, DeliveryHost};
use orbit_automation::{AutomationError, DeferredReason, automation_error_to_orbit};
use orbit_common::OrbitError;
use orbit_types::workflow::automation::*;
use orbit_types::workflow::{AutoTaskDefinition, RoutineDefinition};

use super::{AutomationReviewPort, SourceCache, consumer_key, direct, ownership, provider, stall};
use crate::app::automation::AutomationAutoTaskPort;
use crate::app::automation::condition::evaluate_guard;
use crate::app::automation::{members, source, task};
use crate::app::port::AutomationAutoTask;
use crate::app::port::AutomationReview;
use crate::app::run::submit_automation_pipeline_run;
use crate::runtime::Run;

enum Action<'a> {
    Task(&'a AutoTaskDefinition),
    Job(&'a RoutineDefinition),
}

/// How an open-instance admission deferral is formatted when `dedupe` is
/// `skip_if_open` and an instance is already open.
#[derive(Clone, Copy)]
pub(super) enum OpenInstanceDeferral {
    /// Bare `"open_instance"` token used by delivery evaluation and inspection.
    Token,
    /// `"open_instance <id>"` used by condition triggers so the deferred
    /// subject names the blocking task.
    WithTaskId,
}

struct Host<'a> {
    runtime: &'a Run,
    action: Action<'a>,
    coverage: CoverageClass,
    classifies_security_risk: bool,
    dry_run: bool,
    now: DateTime<Utc>,
    source: source::Source<'a>,
}

impl DeliveryHost for Host<'_> {
    fn admission_deferral(&self) -> Result<Option<String>, AutomationError> {
        // A false or unknown `when:` guard dispatches nothing; the pending
        // deliveries and their coverage debt stay owed, and `max_wait_minutes`
        // does not override it (§11).
        let (guard, clause, carrier) = match self.action {
            Action::Task(definition) => (
                definition
                    .schedule
                    .guard()
                    .and_then(|guard| guard.when.as_deref()),
                "schedule.when",
                orbit_automation::condition::ConditionCarrier::AutoTask,
            ),
            Action::Job(definition) => (
                definition.trigger.when.as_deref(),
                "trigger.when",
                orbit_automation::condition::ConditionCarrier::Routine,
            ),
        };
        if let Some(when) = guard
            && let Some(held) =
                evaluate_guard(self.runtime, when, clause, carrier, self.now).describe()
        {
            return Ok(Some(held));
        }
        if let Action::Task(definition) = self.action {
            return auto_task_admission_deferral(
                self.runtime.host(),
                definition,
                OpenInstanceDeferral::Token,
            )
            .map_err(Into::into);
        }

        Ok(None)
    }

    fn admission_hold(
        &self,
        _attempt: &BatchAttempt,
    ) -> Result<Option<orbit_types::workflow::automation::recovery::CrewOsHold>, AutomationError>
    {
        match self.action {
            Action::Task(definition) => {
                super::after_landing::review_crew_hold(self.runtime, definition).map_err(Into::into)
            }
            Action::Job(_) => Ok(None),
        }
    }

    fn replay_history(
        &self,
        branch: &str,
        state: &AutomationState,
    ) -> Result<delivery::recovery::HistoryReplayInput, AutomationError> {
        let receipts = self
            .runtime
            .stored()
            .sqlite_store()?
            .read()
            .and_then(|snapshot| snapshot.automation().receipt_count(&state.consumer))?;
        replay_delivery_history(
            self.runtime.stored(),
            &self.source,
            branch,
            state,
            receipts,
            self.classifies_security_risk,
        )
    }

    fn history_converged(
        &self,
        branch: &str,
        state: &AutomationState,
    ) -> Result<bool, AutomationError> {
        let (_, head) = self.source.head(branch)?;

        Ok(matches!(
            self.source
                .is_ancestor(&state.observed.commit, &head.commit),
            Ok(true)
        ))
    }

    fn report_stall(
        &self,
        report: &delivery::stall::StallReport<'_>,
    ) -> Result<Option<String>, AutomationError> {
        stall::report(self.runtime.host(), report).map_err(Into::into)
    }

    fn adopts_settings(&self) -> bool {
        // Routines still follow the restore-the-definition path.
        matches!(self.action, Action::Task(_))
    }

    fn report_adoption(
        &self,
        report: &delivery::adopt::AdoptionReport<'_>,
    ) -> Result<Option<String>, AutomationError> {
        stall::report_adoption(self.runtime.host(), report).map_err(Into::into)
    }

    fn head(&self, branch: &str) -> Result<(String, SourceRevision), AutomationError> {
        self.source.head(branch)
    }

    fn repository(&self, _branch: &str) -> Result<String, AutomationError> {
        self.source.repository()
    }

    fn observe(
        &self,
        branch: &str,
        state: &AutomationState,
    ) -> Result<SourcePage, AutomationError> {
        let mut page = self.source.observe(branch, state)?;
        direct::observe(
            &self.source,
            &self.runtime.stored().sqlite_store()?,
            state,
            &mut page,
        )?;
        provider::attribute(self.runtime.stored(), &mut page.deliveries)?;
        if self.coverage == CoverageClass::ScopedSecurityReviewV1 {
            // Scoped security review includes unattributed/manual commits and
            // never excludes landings on ordinary before-PR or skip-review tags.
            self.source
                .promote_unattributed_commits(branch, state, &mut page)?;
        } else {
            // [ORB-11333] Accepted before-PR certificates become exclusions only
            // after the shared rule proves the landed trees; the evaluator then
            // applies them for review consumers alone.
            AutomationReview(self.runtime).certified_review_exclusions(
                &self.source,
                state,
                &mut page,
                self.dry_run,
            )?;
        }
        if self.classifies_security_risk {
            self.source.populate_delivery_paths(&mut page)?;
        }

        Ok(page)
    }

    fn admit(&self, attempt: &BatchAttempt) -> Result<String, AutomationError> {
        self.runtime
            .stored()
            .ensure_coordination_task_write_permitted()?;

        // The claim this host was handed must still be the one recorded.
        let state = self
            .runtime
            .stored()
            .sqlite_store()?
            .read()
            .and_then(|snapshot| snapshot.automation().state(&attempt.batch.consumer))?
            .ok_or_else(|| AutomationError::Deferred(DeferredReason::ClaimMissing))?;
        if state.active.as_ref() != Some(attempt) {
            return Err(AutomationError::Deferred(DeferredReason::ClaimSuperseded));
        }

        self.source.retain_batch(&attempt.batch)?;

        match self.action {
            Action::Task(definition) => {
                task::mint(self.runtime, definition, attempt).map_err(Into::into)
            }
            Action::Job(definition) => submit_automation_pipeline_run(
                self.runtime,
                definition.target.job_name(),
                serde_json::json!({"automation":attempt}),
                &attempt.action_key,
                orbit_types::workflow::JobRunTrigger::state_routine(
                    &definition.name,
                    &attempt.batch.consumer,
                ),
            )
            .map(|run| run.run_id)
            .map_err(Into::into),
        }
    }

    fn outcome(&self, attempt: &BatchAttempt) -> Result<ActionOutcome, AutomationError> {
        match self.action {
            Action::Task(_) => task::outcome(self.runtime, &self.source, attempt),
            Action::Job(_) => task::job_outcome(self.runtime, &self.source, attempt),
        }
    }

    fn action_id(&self, attempt: &BatchAttempt) -> Result<Option<String>, AutomationError> {
        if let Some(id) = &attempt.action_id {
            return Ok(Some(id.clone()));
        }
        match self.action {
            Action::Task(_) => task::action_id(self.runtime.stored(), attempt).map_err(Into::into),
            Action::Job(_) => self
                .runtime
                .stored()
                .stores()
                .jobs()
                .automation_job_for_key(&attempt.action_key)
                .map_err(Into::into),
        }
    }
}

pub fn evaluate_auto_task(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    dry_run: bool,
    now: DateTime<Utc>,
) -> Result<AutomationDiagnostic, OrbitError> {
    evaluate_auto_task_with_cache(runtime, definition, dry_run, now, None)
}

pub(crate) fn evaluate_auto_task_with_cache(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    dry_run: bool,
    now: DateTime<Utc>,
    cache: Option<&SourceCache>,
) -> Result<AutomationDiagnostic, OrbitError> {
    let (ownership, trigger, epoch) =
        ownership::resolve_delivery_auto_task(runtime.stored(), definition)?;

    evaluate(
        runtime,
        Action::Task(definition),
        ownership,
        cache,
        delivery::Evaluation {
            consumer: &consumer_key(runtime.stored(), "auto-task", &definition.name)?,
            epoch: &epoch,
            trigger: &trigger,
            enabled: super::auto_task_enabled(runtime.base(), definition),
            dry_run,
            now,
        },
    )
}

#[cfg(feature = "test-support")]
pub fn evaluate_routine(
    runtime: &Run,
    definition: &RoutineDefinition,
    dry_run: bool,
    now: DateTime<Utc>,
) -> Result<AutomationDiagnostic, OrbitError> {
    evaluate_routine_with_cache(runtime, definition, dry_run, now, None)
}

pub(crate) fn evaluate_routine_with_cache(
    runtime: &Run,
    definition: &RoutineDefinition,
    dry_run: bool,
    now: DateTime<Utc>,
    cache: Option<&SourceCache>,
) -> Result<AutomationDiagnostic, OrbitError> {
    if definition.trigger.state.is_some() {
        return members::evaluate(runtime, definition, dry_run, now, cache);
    }

    let (ownership, effective_trigger, epoch) =
        ownership::resolve_delivery_routine(runtime.stored(), definition)?;

    evaluate(
        runtime,
        Action::Job(definition),
        ownership,
        cache,
        delivery::Evaluation {
            consumer: &consumer_key(runtime.stored(), "routine", &definition.name)?,
            epoch: &epoch,
            trigger: &effective_trigger,
            enabled: definition.enabled,
            dry_run,
            now,
        },
    )
}

fn evaluate(
    runtime: &Run,
    action: Action<'_>,
    ownership: DeliveryOwnership,
    cache: Option<&SourceCache>,
    mut request: delivery::Evaluation<'_>,
) -> Result<AutomationDiagnostic, OrbitError> {
    let configured_enabled = request.enabled;
    // Only the owner admits new work; any other host still reconciles what it
    // already admitted. Preview remains read-only and exposes the actual
    // consumer/baseline.
    request.enabled &= ownership.owned_here;

    let store = runtime.stored().sqlite_store()?;
    let host = Host {
        runtime,
        action,
        coverage: request.trigger.coverage,
        classifies_security_risk: request.trigger.classifies_security_risk(),
        dry_run: request.dry_run,
        now: request.now,
        source: match cache {
            Some(cache) => source::Source::with_cache(
                &runtime.base().paths().repo_root,
                cache,
                request.now,
                runtime.base().env(),
            ),
            None => source::Source::at(
                &runtime.base().paths().repo_root,
                request.now,
                runtime.base().env(),
            ),
        },
    };

    let mut diagnostic =
        delivery::evaluate(&store, &host, request).map_err(automation_error_to_orbit)?;

    // An enabled definition this host cannot admit for reports why, so
    // `disabled` keeps meaning the operator disabled it. Preview reports the
    // same refusal rather than promising an admission that cannot happen.
    if configured_enabled
        && diagnostic.reason != delivery::DEFINITION_CHANGED
        && let Some(refusal) = ownership.refusal()
    {
        diagnostic.reason = refusal.into();
    }
    diagnostic.ownership = Some(ownership);

    Ok(diagnostic)
}

/// Liveness and evidence facts for a claimed or admitted delivery auto-task action, as
/// used by reset, recovery and `orbit doctor`. A consumer without state has
/// no action. An unreadable outcome stays unknown, so `--force` remains the
/// only way past an action whose liveness cannot be proved. Inspection verifies
/// evidence against existing refs and never fetches from origin.
pub(super) fn auto_task_action_liveness(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    state: Option<&AutomationState>,
    now: DateTime<Utc>,
) -> orbit_automation::delivery::ActionLiveness {
    let Some(state) = state else {
        return orbit_automation::delivery::ActionLiveness::default();
    };
    let (coverage, classifies_security_risk) = state
        .trigger
        .as_ref()
        .map(|trigger| (trigger.coverage, trigger.classifies_security_risk()))
        .unwrap_or((CoverageClass::LandedCodeReviewV1, false));
    let host = Host {
        runtime,
        action: Action::Task(definition),
        coverage,
        classifies_security_risk,
        dry_run: true,
        now,
        source: source::Source::read_only(&runtime.base().paths().repo_root, runtime.base().env()),
    };

    delivery::action_liveness(&host, state, now).unwrap_or_else(|error| {
        tracing::warn!(
            consumer = state.consumer,
            %error,
            "cannot read the action's outcome; treating it as executing"
        );
        orbit_automation::delivery::ActionLiveness::default()
    })
}

/// Collect and attribute a canonical history replay for `state`, populating
/// delivery changed paths when security risk classification is active.
pub(super) fn replay_delivery_history(
    runtime: &crate::runtime::Stored,
    source: &source::Source<'_>,
    branch: &str,
    state: &AutomationState,
    receipts: usize,
    classifies_security_risk: bool,
) -> Result<delivery::recovery::HistoryReplayInput, AutomationError> {
    let (mut page, record) = source.replay_history(branch, state, receipts)?;
    // Replayed deliveries are attributed and risk-classified exactly as
    // observed ones are.
    provider::attribute(runtime, &mut page.deliveries)?;
    if classifies_security_risk {
        source.populate_delivery_paths(&mut page)?;
    }

    Ok(delivery::recovery::HistoryReplayInput { page, record })
}

/// Why an auto-task admission is currently deferred: a stale bundled contract
/// hold (regardless of `dedupe`, ahead of `skip_if_open`), or an existing open
/// instance under `skip_if_open`.
pub(super) fn auto_task_admission_deferral_with(
    runtime: &crate::runtime::Host,
    definition: &AutoTaskDefinition,
    format: OpenInstanceDeferral,
    open_instance: impl FnOnce() -> Result<Option<String>, OrbitError>,
) -> Result<Option<String>, OrbitError> {
    // Before skip_if_open, and before the evaluator claims the batch. A
    // refusal after the claim would leave the consumer on batch_pending
    // with nothing minted.
    if let Err(error) = AutomationAutoTask(runtime).auto_task_stale_contract_hold(definition) {
        return Ok(Some(error.to_string()));
    }
    if definition.dedupe == orbit_types::workflow::DedupePolicy::SkipIfOpen
        && let Some(open) = open_instance()?
    {
        let reason = match format {
            OpenInstanceDeferral::Token => "open_instance".into(),
            OpenInstanceDeferral::WithTaskId => format!("open_instance {open}"),
        };
        return Ok(Some(reason));
    }

    Ok(None)
}

/// [`auto_task_admission_deferral_with`] querying the live task store for an
/// open instance of `definition`.
pub(super) fn auto_task_admission_deferral(
    runtime: &crate::runtime::Host,
    definition: &AutoTaskDefinition,
    format: OpenInstanceDeferral,
) -> Result<Option<String>, OrbitError> {
    auto_task_admission_deferral_with(runtime, definition, format, || {
        AutomationAutoTask(runtime).open_auto_task_instance_id(definition)
    })
}
