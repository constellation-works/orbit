//! One evaluation pass: baseline, reconcile, observe, then admit what is due.

use chrono::{DateTime, Utc};
use orbit_store::Store;
use orbit_types::workflow::automation;
use orbit_types::workflow::automation::*;

use super::adopt::{Adoption, adopt};
use super::reconcile::{reconcile, retire_covered_prefix};
use super::{DEFINITION_CHANGED, DeliveryHost, Evaluation, input_digest, observe, risk, stall};
use crate::checkpoint::{commit, diagnostic};
use crate::{AutomationError, DeferredReason};

/// What admitting the claimed attempt left behind.
enum Admission {
    /// The action was minted and its id recorded.
    Admitted(AutomationState),
    /// The host holds the claim; the consumer is stalled until it clears.
    Held(AutomationDiagnostic),
}

/// Pure scheduling classification of a baselined delivery consumer from
/// persisted state alone, before consulting host admission deferrals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulingClassification {
    /// An active batch ended in `Exhausted` or `Failed`.
    NeedsAttention,
    /// A claimed retry passed its deadline before admission.
    RetryDeadlineExpired,
    /// A claimed retry is still inside its backoff window.
    RetryBackoff,
    /// Another active batch is currently in flight.
    BatchPending,
    /// Pending debt is due for admission with the given evaluator reason.
    Due(&'static str),
    /// Pending debt is not yet due (`evidence_unavailable`, `low_risk_only`, or `not_due`).
    NotDue(&'static str),
}

impl SchedulingClassification {
    /// The operator-facing scheduling reason, applying `admission_deferral`
    /// when pending debt is due for admission.
    pub fn reason(self, admission_deferral: Option<&str>) -> &str {
        match self {
            Self::NeedsAttention => "needs_attention",
            Self::RetryDeadlineExpired => "retry_deadline_expired",
            Self::RetryBackoff => "retry_backoff",
            Self::BatchPending => "batch_pending",
            Self::Due(reason) => admission_deferral.unwrap_or(reason),
            Self::NotDue(reason) => reason,
        }
    }

    /// Whether an active batch is in flight (including parked or waiting retries).
    pub fn has_active_batch(self) -> bool {
        matches!(
            self,
            Self::NeedsAttention
                | Self::RetryDeadlineExpired
                | Self::RetryBackoff
                | Self::BatchPending
        )
    }

    /// Whether pending debt is due for admission now.
    pub fn is_due(self) -> bool {
        matches!(self, Self::Due(_))
    }
}

/// Classify a baselined delivery consumer's scheduling position from persisted
/// state alone. Shared by evaluation, read-only inspection, and health views
/// so their precedence ladder and `max_wait_minutes` boundary cannot drift.
pub fn classify_scheduling(
    state: &AutomationState,
    trigger: &DeliveryTrigger,
    now: DateTime<Utc>,
) -> SchedulingClassification {
    if let Some(active) = &state.active {
        if matches!(active.state, BatchState::Exhausted | BatchState::Failed) {
            return SchedulingClassification::NeedsAttention;
        }
        if active.action_id.is_none() && active.state == BatchState::Claimed {
            if active.attempt > 1 && now > active.deadline() {
                return SchedulingClassification::RetryDeadlineExpired;
            }
            if active.retry_after.is_some_and(|at| now < at) {
                return SchedulingClassification::RetryBackoff;
            }
        }
        return SchedulingClassification::BatchPending;
    }

    classify_pending_due(state, trigger, now)
}

fn classify_pending_due(
    state: &AutomationState,
    trigger: &DeliveryTrigger,
    now: DateTime<Utc>,
) -> SchedulingClassification {
    let security_trigger_risk = if trigger.classifies_security_risk() {
        highest_pending_security_risk(state).max(
            state
                .security_lookahead
                .as_ref()
                .and_then(|probe| (!state.pending.is_empty()).then_some(probe.risk).flatten()),
        )
    } else {
        None
    };
    let due_security =
        security_trigger_risk.is_some_and(SecurityRiskLevel::requires_security_review);
    let due_count = trigger.coverage != CoverageClass::ScopedSecurityReviewV1
        && state.pending.len() >= trigger.threshold;
    let due_age = trigger.coverage != CoverageClass::ScopedSecurityReviewV1
        && state.pending.first().is_some_and(|oldest| {
            now.signed_duration_since(oldest.landed_at).num_minutes()
                >= i64::from(trigger.max_wait_minutes)
        });

    if !due_security && !due_count && !due_age {
        let reason = if !state.unresolved.is_empty() {
            "evidence_unavailable"
        } else if trigger.coverage == CoverageClass::ScopedSecurityReviewV1
            && !state.pending.is_empty()
        {
            "low_risk_only"
        } else {
            "not_due"
        };
        return SchedulingClassification::NotDue(reason);
    }

    let due_reason = match security_trigger_risk {
        Some(SecurityRiskLevel::TrustBoundary) => "security_boundary_triggered",
        Some(SecurityRiskLevel::Unmapped) => "unmapped_security_change",
        _ if due_count => "threshold_reached",
        _ => "max_wait_reached",
    };
    SchedulingClassification::Due(due_reason)
}

/// Evaluate explicit configuration without another scheduler or ticking loop.
///
/// A deferred reason that survives the pass is classified rather than simply
/// returned: `stall` decides whether the next tick may retry it silently, or
/// whether the consumer has to stop and say so. Preview never writes, so it
/// reports the deferral exactly as the evaluator saw it.
pub fn evaluate(
    store: &Store,
    host: &dyn DeliveryHost,
    request: Evaluation<'_>,
) -> Result<AutomationDiagnostic, AutomationError> {
    match evaluate_pass(store, host, request) {
        Err(AutomationError::Deferred(reason)) if !request.dry_run => {
            stall::deferred(store, host, &request, reason)
        }
        outcome => outcome,
    }
}

/// One ordinary evaluation pass: reconcile, observe, then admit what is due.
fn evaluate_pass(
    store: &Store,
    host: &dyn DeliveryHost,
    request: Evaluation<'_>,
) -> Result<AutomationDiagnostic, AutomationError> {
    let Evaluation {
        consumer,
        epoch,
        trigger,
        enabled,
        dry_run,
        now,
    } = request;

    trigger.validate().map_err(orbit_common::OrbitError::from)?;
    risk::validate_policy(trigger.security_policy.as_ref())?;

    // The first evaluation pins a baseline at the branch head; nothing before it is debt.
    let mut state = match store
        .read()
        .and_then(|snapshot| snapshot.automation().state(consumer))?
    {
        Some(state) => state,
        None => {
            // Disabled definitions never pin a baseline. Preview must match the
            // real pass here: probing git would invent `would_baseline` or an
            // `evidence_unavailable` error the scheduled tick never sees.
            if !enabled {
                return diagnostic(store, consumer, "disabled", None);
            }

            let (repository, head) = host.head(&trigger.branch)?;
            let state = AutomationState {
                members: None,
                consumer: consumer.into(),
                epoch: epoch.into(),
                trigger: Some(trigger.clone()),
                repository,
                branch: trigger.branch.clone(),
                generation: 0,
                baseline: head.clone(),
                observed: head.clone(),
                covered: head,
                pending_commits: vec![],
                pending: vec![],
                waived: vec![],
                excluded: vec![],
                unresolved: Default::default(),
                associations: Default::default(),
                lookup_retries: Default::default(),
                risk_classifications: Default::default(),
                security_lookahead: None,
                active: None,
                stall: None,
            };

            // Another evaluator may have pinned its own baseline since the
            // read above. Its state is the persisted one; this pass's
            // candidate was never written, so it must not be reported.
            if !dry_run && !store.write(|tx| crate::checkpoint::initialize(tx, &state))? {
                return Err(AutomationError::Deferred(
                    DeferredReason::ConcurrentEvaluation,
                ));
            }

            return diagnostic(
                store,
                consumer,
                if dry_run {
                    "would_baseline"
                } else {
                    "baselined"
                },
                Some(state),
            );
        }
    };

    // Resolve minted claims and reconcile even when disabled or edited. A
    // crash can leave a task behind before its action id was checkpointed.
    let mut retry_scheduled = false;
    if !dry_run && let Some(active) = &state.active {
        if matches!(active.state, BatchState::Claimed | BatchState::Admitted)
            && active.action_id.is_none()
            && let Some(id) = host.action_id(active)?
        {
            let mut next = state.clone();
            if let Some(active) = &mut next.active {
                active.action_id = Some(id);
            }
            state = commit(store, &state, next, None)?;
        }
        if state
            .active
            .as_ref()
            .is_some_and(|active| active.action_id.is_some())
        {
            let previous_attempt = state.active.as_ref().map(|active| active.attempt);
            state = reconcile(store, host, state, now)?;
            // A retry just scheduled by settlement has no executing action.
            // It can carry the compatible settings forward in this pass,
            // before admission, while retaining its frozen batch and backoff.
            retry_scheduled = state.active.as_ref().is_some_and(|active| {
                active.state == BatchState::Claimed
                    && active.action_id.is_none()
                    && Some(active.attempt) != previous_attempt
            });
        }
    }

    // A settings-only edit is adopted in place and the pass carries on; any
    // other edit holds the consumer and names why.
    if state.epoch != epoch || state.branch != trigger.branch {
        let action_terminal =
            retry_scheduled || super::reconcile::action_liveness(host, &state, now)?.terminal;
        match adopt(store, host, &request, &state, action_terminal)? {
            Adoption::Adopted(adopted) => state = *adopted,
            Adoption::Refused(refusals) => {
                let mut changed = diagnostic(store, consumer, DEFINITION_CHANGED, Some(state))?;
                changed.refusals = refusals;
                return Ok(changed);
            }
        }
    }

    if !enabled {
        return diagnostic(store, consumer, "disabled", Some(state));
    }

    // Parked batches retain their debt until recovery. Reconciliation and
    // definition adoption above still run, but source observation cannot help
    // a batch whose executor budget has already ended.
    if classify_scheduling(&state, trigger, now) == SchedulingClassification::NeedsAttention {
        return diagnostic(store, consumer, "needs_attention", Some(state));
    }

    // A consumer an operator has to repair observes nothing: retrying the same
    // unprovable source fact every minute is what hid this debt before. Work
    // already admitted was reconciled above, so evidence can still arrive.
    if let Some(suspended) = stall::suspended(store, host, &request, &mut state)? {
        return Ok(suspended);
    }

    // A claim that never reached admission resumes here, subject to its retry budget.
    if let Some(active) = &state.active
        && active.action_id.is_none()
        && active.state == BatchState::Claimed
        && !dry_run
    {
        match classify_scheduling(&state, trigger, now) {
            SchedulingClassification::RetryDeadlineExpired => {
                let mut next = state.clone();
                if let Some(attempt) = &mut next.active {
                    attempt.state = BatchState::Exhausted;
                    attempt.reason = Some("retry_deadline_expired".into());
                }

                state = commit(store, &state, next, None)?;

                return diagnostic(store, consumer, "retry_deadline_expired", Some(state));
            }
            SchedulingClassification::RetryBackoff => {
                return diagnostic(store, consumer, "retry_backoff", Some(state));
            }
            _ => {}
        }

        state = match admit_active(store, host, &request, &state)? {
            Admission::Admitted(admitted) => admitted,
            Admission::Held(held) => return Ok(held),
        };
    }

    // Proven-covered prefixes are not debt. Retire them before backpressure so
    // an already-stalled excluded-only consumer can observe again.
    state = retire_covered_prefix(store, state, dry_run)?;

    // Backpressure pauses observation, never admission of already retained debt.
    if state.pending.len() < 950 && state.pending_commits.len() <= 4800 {
        let page = host.observe(&trigger.branch, &state)?;
        let mut next = observe::apply(
            &state,
            page,
            trigger.coverage,
            trigger.security_policy.as_ref(),
            now,
        )?;
        if next.security_lookahead.as_ref().is_some_and(|probe| {
            (next.observed == probe.through || next.pending_commits.contains(&probe.through.commit))
                && (probe.risk.is_none()
                    || (next.unresolved.is_empty()
                        && next.pending_commits.iter().all(|sha| {
                            next.pending
                                .iter()
                                .any(|delivery| delivery.commits.contains(sha))
                        })))
        }) {
            next.security_lookahead = None;
        }
        state = if dry_run {
            next
        } else {
            commit(store, &state, next, None)?
        };
        state = retire_covered_prefix(store, state, dry_run)?;
    } else if trigger.coverage == CoverageClass::ScopedSecurityReviewV1
        && state.active.is_none()
        && !highest_pending_security_risk(&state)
            .is_some_and(SecurityRiskLevel::requires_security_review)
        && !state
            .security_lookahead
            .as_ref()
            .is_some_and(|probe| probe.risk.is_some())
    {
        // Probe one bounded page beyond retained debt. The independent cursor
        // never certifies coverage and the real source range is replayed when
        // the debt has been examined. Keep unresolved identities in the probe
        // so ordinary provider lookup delays do not create low-risk reviews.
        let probe = lookahead_probe(&state);
        let observed = if probe.pending_commits.len() > 4800 {
            // No room for another page: the retained tail alone is the
            // incomplete capacity the risk rule below fails closed on.
            probe
        } else {
            let page = host.observe(&trigger.branch, &probe)?;
            observe::apply(
                &probe,
                page,
                trigger.coverage,
                trigger.security_policy.as_ref(),
                now,
            )?
        };
        let incomplete = !observed.unresolved.is_empty()
            || observed.pending_commits.iter().any(|sha| {
                !observed
                    .pending
                    .iter()
                    .any(|delivery| delivery.commits.contains(sha))
            });
        let risk = highest_pending_security_risk(&observed)
            .filter(|risk| risk.requires_security_review())
            .or_else(|| {
                (incomplete
                    && (observed.pending.len() >= 950 || observed.pending_commits.len() > 4800))
                    .then_some(SecurityRiskLevel::Unmapped)
            });
        let mut next = state.clone();
        next.security_lookahead = Some(SecurityLookahead {
            through: observed.observed,
            risk,
            pending_commits: if incomplete && risk.is_none() {
                observed.pending_commits
            } else {
                vec![]
            },
            pending: if incomplete && risk.is_none() {
                observed.pending
            } else {
                vec![]
            },
            unresolved: if incomplete && risk.is_none() {
                observed.unresolved
            } else {
                Default::default()
            },
            associations: if incomplete && risk.is_none() {
                observed.associations
            } else {
                Default::default()
            },
            lookup_retries: if incomplete && risk.is_none() {
                observed.lookup_retries
            } else {
                Default::default()
            },
            risk_classifications: if incomplete && risk.is_none() {
                observed.risk_classifications
            } else {
                Default::default()
            },
        });
        if next != state {
            state = if dry_run {
                next
            } else {
                commit(store, &state, next, None)?
            };
        }
    }

    if let Some(active) = &state.active {
        let reason = match active.state {
            BatchState::Failed | BatchState::Exhausted => "needs_attention",
            _ => "batch_pending",
        };
        return diagnostic(store, consumer, reason, Some(state));
    }

    let due_reason = match classify_scheduling(&state, trigger, now) {
        SchedulingClassification::Due(reason) => reason,
        other => return diagnostic(store, consumer, other.reason(None), Some(state)),
    };

    if let Some(reason) = host.admission_deferral()? {
        return diagnostic(store, consumer, &reason, Some(state));
    }

    if dry_run {
        return diagnostic(store, consumer, due_reason, Some(state));
    }

    // Freeze an oldest prefix. Unattributed neighbors remain explicit obligations.
    let deliveries = state
        .pending
        .iter()
        .take(trigger.max_items)
        .cloned()
        .collect::<Vec<_>>();

    let through = if state.pending.len() > deliveries.len() {
        deliveries
            .last()
            .ok_or_else(|| AutomationError::Deferred(DeferredReason::EmptyBatch))?
            .after
            .clone()
    } else {
        state.observed.clone()
    };

    let end = state
        .pending_commits
        .iter()
        .position(|sha| sha == &through.commit)
        .ok_or_else(|| AutomationError::Deferred(DeferredReason::DeliveryBoundaryMissing))?
        + 1;

    let commits = state.pending_commits[..end].to_vec();

    if deliveries
        .iter()
        .any(|delivery| !delivery.commits.iter().all(|sha| commits.contains(sha)))
    {
        return Err(AutomationError::Deferred(
            DeferredReason::DeliveryCrossesBoundary,
        ));
    }

    // Excluded landings inside the range travel with the batch as readable
    // context; they are not obligations and the evidence never lists them.
    let exclusions = state
        .excluded
        .iter()
        .filter(|excluded| {
            excluded
                .delivery
                .commits
                .iter()
                .all(|sha| commits.contains(sha))
        })
        .cloned()
        .collect::<Vec<_>>();

    let security = trigger
        .classifies_security_risk()
        .then(|| risk::build_batch_scope(&deliveries, &commits, &state.risk_classifications));

    let mut batch = CoverageBatch {
        schema_version: 1,
        id: String::new(),
        consumer: consumer.into(),
        epoch: epoch.into(),
        repository: state.repository.clone(),
        branch: state.branch.clone(),
        coverage: trigger.coverage,
        from_exclusive: state.covered.clone(),
        through_inclusive: through,
        commits,
        deliveries,
        exclusions,
        created_at: now,
        max_attempts: trigger.retries + 1,
        retry_until: now + chrono::Duration::hours(24),
        security,
    };

    // The identity digest covers the batch before it carries an id; the frozen input
    // digest then covers the identified batch that evidence must be checked against.
    batch.id = input_digest(&batch)?;
    let frozen_input_digest = input_digest(&batch)?;

    if serde_json::to_vec(&batch)
        .map_err(|e| AutomationError::Evidence(e.to_string()))?
        .len()
        > 1_048_576
    {
        return diagnostic(store, consumer, "batch_too_large", Some(state));
    }

    let attempt = BatchAttempt {
        action_key: automation::attempt_action_key(&batch.id, 1),
        batch,
        input_digest: frozen_input_digest,
        attempt: 1,
        action_id: None,
        state: BatchState::Claimed,
        reason: None,
        retry_after: None,
        reissue: None,
    };

    let mut next = state.clone();
    next.active = Some(attempt);
    state = commit(store, &state, next, None)?;

    state = match admit_active(store, host, &request, &state)? {
        Admission::Admitted(admitted) => admitted,
        Admission::Held(held) => return Ok(held),
    };

    diagnostic(store, consumer, due_reason, Some(state))
}

/// The state a scoped-security lookahead observes from: the retained debt's
/// unexamined tail plus whatever an earlier probe kept. The tail is every
/// retained commit no delivery covers (unresolved identities and the leading
/// commits of a delivery whose anchor has not landed). Without it the probe
/// would neither retry those commits nor group a delivery straddling the
/// observed cursor with its full commit span.
fn lookahead_probe(state: &AutomationState) -> AutomationState {
    let covered = state
        .pending
        .iter()
        .chain(&state.waived)
        .chain(state.excluded.iter().map(|item| &item.delivery))
        .flat_map(|delivery| &delivery.commits)
        .collect::<std::collections::HashSet<_>>();
    let tail = state
        .pending_commits
        .iter()
        .filter(|sha| !covered.contains(sha))
        .cloned()
        .collect::<Vec<_>>();

    let mut probe = state.clone();
    probe.observed = state.security_lookahead.as_ref().map_or_else(
        || state.observed.clone(),
        |lookahead| lookahead.through.clone(),
    );
    probe.pending.clear();
    probe.waived.clear();
    probe.excluded.clear();
    probe.risk_classifications.clear();
    probe.security_lookahead = None;
    let retained = tail.iter().collect::<std::collections::HashSet<_>>();
    probe.unresolved.retain(|sha, _| retained.contains(sha));
    probe.associations.retain(|sha, _| retained.contains(sha));
    probe.lookup_retries.retain(|sha, _| retained.contains(sha));
    probe.pending_commits = tail;

    if let Some(lookahead) = &state.security_lookahead {
        for sha in &lookahead.pending_commits {
            if !probe.pending_commits.contains(sha) {
                probe.pending_commits.push(sha.clone());
            }
        }
        probe.pending.clone_from(&lookahead.pending);
        // A tail commit the earlier probe already grouped is not unresolved.
        probe.unresolved.retain(|sha, _| {
            !lookahead
                .pending
                .iter()
                .any(|delivery| delivery.commits.contains(sha))
        });
        probe.unresolved.extend(lookahead.unresolved.clone());
        probe.associations.extend(lookahead.associations.clone());
        probe
            .lookup_retries
            .extend(lookahead.lookup_retries.clone());
        probe
            .risk_classifications
            .clone_from(&lookahead.risk_classifications);
    }

    probe
}

/// Highest security risk level among still-pending deliveries; missing
/// classification entries fail closed as [`SecurityRiskLevel::Unmapped`].
fn highest_pending_security_risk(state: &AutomationState) -> Option<SecurityRiskLevel> {
    state
        .pending
        .iter()
        .map(|delivery| {
            state
                .risk_classifications
                .get(&delivery.key)
                .map_or(SecurityRiskLevel::Unmapped, |entry| entry.risk)
        })
        .max()
}

/// Hand the claimed attempt to Core and record the durable action id it
/// resolved, unless the host holds it under the current configuration.
fn admit_active(
    store: &Store,
    host: &dyn DeliveryHost,
    request: &Evaluation<'_>,
    state: &AutomationState,
) -> Result<Admission, AutomationError> {
    let active = state
        .active
        .as_ref()
        .ok_or_else(|| AutomationError::Deferred(DeferredReason::MissingClaim))?;
    if let Some(hold) = host.admission_hold(active)? {
        return stall::held(store, host, request, state, hold).map(Admission::Held);
    }
    let id = host.admit(active)?;

    let mut next = state.clone();
    if let Some(attempt) = &mut next.active {
        attempt.action_id = Some(id);
        attempt.state = BatchState::Admitted;
    }

    commit(store, state, next, None).map(Admission::Admitted)
}
