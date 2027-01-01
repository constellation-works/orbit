//! Read-only diagnostics share persisted scheduler state; inspection never ticks.

use chrono::{DateTime, Utc};
use orbit_automation::{AutomationError, delivery};
use orbit_common::OrbitError;
use orbit_types::workflow::automation::{
    AutomationDiagnostic, AutomationState, BatchState, CoverageClass, DeliveryOwnership,
    DeliveryTrigger, OwnerAuthority, SecurityRiskLevel,
};
use orbit_types::workflow::{
    AutoTaskDefinition, AutoTaskSchedule, DedupePolicy, RoutineDefinition,
};

use super::after_landing::AFTER_LANDING_CONSUMER;
use super::{SourceCache, ownership};
use crate::app::automation;
use crate::app::automation::AutomationAutoTaskPort;
use crate::app::automation::members::evaluate_with_cache;
use crate::app::automation::source::Source;
use crate::app::port::AutomationAutoTask;
use crate::app::task;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// An enabled delivery definition this host owns whose configured branch does
/// not resolve in the repository. No tick can baseline it, so `orbit doctor`
/// reports it as a definition error rather than letting every sweep defer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvableBranch {
    pub definition: String,
    pub branch: String,
    /// The deferral reason evaluation surfaces: the git command and its
    /// failure text.
    pub error: String,
}

/// An enabled delivery definition whose resolved owner is not this host.
///
/// Admission is impossible here whatever `enabled` says, so a surface that
/// renders it as scheduled is lying about work that will never happen
/// [ORB-12867]. The classification is [`DeliveryOwnership::refusal`] verbatim,
/// the same rule the evaluator fails closed on, so reporting cannot drift from
/// admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnadmittableDefinition {
    pub definition: String,
    /// `owned_elsewhere` or `ownership_unresolved`, straight from
    /// [`DeliveryOwnership::refusal`].
    pub refusal: &'static str,
    pub ownership: DeliveryOwnership,
    /// This host's registered machine identity, when it has one.
    pub this_host: Option<String>,
}

impl UnadmittableDefinition {
    /// Whether Doctor should treat this refusal as normal owner-run review.
    /// The resolved owner must match both the replica role's owner and the
    /// workspace's registered owner.
    pub(crate) fn is_expected_remote_review(&self, runtime: &Base) -> bool {
        self.definition == AFTER_LANDING_CONSUMER
            && runtime.role().replica_owner().is_some_and(|owner| {
                runtime.workspace_owner_machine_id() == Some(owner)
                    && self.ownership.owner_machine.as_deref() == Some(owner)
            })
    }

    /// The mismatch in one clause: the refusal classification, the machine
    /// that owns the definition and the machine this is.
    ///
    /// Only the wording branches on `authority`; the classification token
    /// itself is still [`DeliveryOwnership::refusal`], so this cannot disagree
    /// with what the evaluator refuses.
    pub fn mismatch(&self) -> String {
        let owner = self.ownership.owner_machine.as_deref();
        let source = match (self.ownership.authority, owner) {
            (OwnerAuthority::Definition, Some(owner)) => {
                format!("the definition's `owner_machine` names machine `{owner}`")
            }
            (OwnerAuthority::Workspace, Some(owner)) => {
                format!("this workspace's registered owner is machine `{owner}`")
            }
            (OwnerAuthority::Conflicting, _) => "no owner machine resolves: this workspace's \
                 registered owner and this replica checkout's declared owner name different \
                 machines"
                .to_string(),
            // `Missing`, and the unreachable case of a resolved authority that
            // named no machine: either way nothing owns it.
            _ => "no owner machine resolves: the definition sets no `owner_machine` and this \
                 workspace has no registered owner machine"
                .to_string(),
        };
        let here = match self.this_host.as_deref() {
            Some(machine) => format!("this host is `{machine}`"),
            None => "this host has no registered machine identity".to_string(),
        };

        format!("{}: {source}, and {here}", self.refusal)
    }

    /// The whole operator-facing sentence: the mismatch, what it costs, and
    /// the way out. This is what `orbit auto-task list` prints as the skip
    /// reason for the row.
    pub fn reason(&self) -> String {
        let fix = if self.ownership.owner_machine.is_some() {
            "set `schedule.deliveries_landed.owner_machine` to this host, or disable it here \
             with `orbit auto-task disable <name>`"
        } else {
            "register this workspace's owner machine, or set \
             `schedule.deliveries_landed.owner_machine` explicitly"
        };

        format!(
            "{}, so no tick here can admit work for it while its coverage debt grows; inspect \
             the debt with `orbit auto-task show {} --preview`, then {fix}",
            self.mismatch(),
            self.definition
        )
    }
}

/// A delivery auto-task whose claimed or admitted action stopped without evidence its
/// settlement would accept — usually a task closed with missing or malformed
/// coverage. The next evaluation settles it; one still reported means none is
/// running here, and the consumer admits nothing until it does or an operator
/// recovers or resets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WedgedConsumer {
    pub definition: String,
    /// The stopped action: the task the consumer is still waiting on.
    pub action_id: String,
    /// The task's terminal status, or `deleted` when the recorded task is gone.
    pub terminal_status: String,
    /// The last validation reason recorded against its evidence, if any.
    pub reason: Option<String>,
}

/// One delivery consumer as inspection sees it, already resolved against the
/// same ownership and epoch the evaluator uses.
struct Inspection<'a> {
    kind: &'a str,
    name: &'a str,
    epoch: &'a str,
    trigger: &'a DeliveryTrigger,
    ownership: DeliveryOwnership,
    enabled: bool,
    admission_deferral: Option<String>,
    /// The evaluator adopts a compatible edit of this kind on its own.
    adopts_settings: bool,
    definition: Option<&'a AutoTaskDefinition>,
}

/// Every enabled delivery auto-task owned here whose branch git cannot
/// resolve, in definition order. A definition with persisted state is checked
/// too: a branch deleted after baseline stops it just as surely. One whose
/// seeding plugin is off here never ticks, so it is not reported.
pub fn unresolvable_delivery_branches(
    runtime: &Host,
) -> Result<Vec<UnresolvableBranch>, OrbitError> {
    let source = Source::new(&runtime.base().paths().repo_root, runtime.base().env());
    let mut unresolvable = Vec::new();
    for definition in AutomationAutoTask(runtime).listed_auto_task_definitions()? {
        let AutoTaskSchedule::Deliveries {
            deliveries_landed: declared,
            ..
        } = &definition.schedule
        else {
            continue;
        };
        if !super::auto_task_enabled(runtime.base(), &definition)
            || !ownership::resolve(runtime.stored(), declared.owner_machine.as_deref()).owned_here
        {
            continue;
        }
        if let Some(error) = branch_unavailable(&source, &declared.branch) {
            unresolvable.push(UnresolvableBranch {
                definition: definition.name.clone(),
                branch: declared.branch.clone(),
                error,
            });
        }
    }

    Ok(unresolvable)
}

/// Ownership refusal for one delivery auto-task, or `None` when this host owns
/// it, it is disabled, or it is not a delivery definition at all.
///
/// A disabled definition is deliberately quiet: `disabled` already means the
/// operator turned it off, and saying it is also unadmittable adds nothing.
pub(crate) fn delivery_ownership_refusal(
    runtime: &Stored,
    definition: &AutoTaskDefinition,
) -> Option<UnadmittableDefinition> {
    let AutoTaskSchedule::Deliveries {
        deliveries_landed: declared,
        ..
    } = &definition.schedule
    else {
        return None;
    };
    if !super::auto_task_enabled(runtime.base(), definition) {
        return None;
    }

    let ownership = ownership::resolve(runtime, declared.owner_machine.as_deref());
    let refusal = ownership.refusal()?;

    Some(UnadmittableDefinition {
        definition: definition.name.clone(),
        refusal,
        ownership,
        this_host: runtime.automation_machine_identity().map(ToOwned::to_owned),
    })
}

/// Every enabled delivery auto-task this host can never admit work for, in
/// definition order. Doctor uses these refusals for ownership diagnostics.
/// One whose seeding plugin is off here is already parked for that reason
/// and is not reported twice.
pub fn unadmittable_delivery_definitions(
    runtime: &Host,
) -> Result<Vec<UnadmittableDefinition>, OrbitError> {
    Ok(AutomationAutoTask(runtime)
        .listed_auto_task_definitions()?
        .iter()
        .filter_map(|definition| delivery_ownership_refusal(runtime.stored(), definition))
        .collect())
}

/// Every delivery auto-task here holding a stopped claimed or admitted action, in
/// definition order, by the same rule reset and recovery accept.
pub fn wedged_delivery_consumers(
    runtime: &Run,
    now: DateTime<Utc>,
) -> Result<Vec<WedgedConsumer>, OrbitError> {
    if runtime.stored().automation_machine_identity().is_none() {
        return Ok(vec![]);
    }
    let store = runtime.stored().sqlite_store()?;
    let mut wedged = Vec::new();
    for definition in AutomationAutoTask(runtime.host()).listed_auto_task_definitions()? {
        if !matches!(definition.schedule, AutoTaskSchedule::Deliveries { .. }) {
            continue;
        }
        let consumer = super::consumer_key(runtime.stored(), "auto-task", &definition.name)?;
        let state = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))?;
        if !super::auto_task_action_liveness(runtime, &definition, state.as_ref(), now)
            .failed_without_evidence
        {
            continue;
        }
        if let Some(active) = state.and_then(|state| state.active) {
            let Some(action_id) = automation::task::action_id(runtime.stored(), &active)? else {
                continue;
            };
            let terminal_status = match task::get_task(runtime.stored(), &action_id) {
                Ok(task) => task.status.to_string(),
                Err(OrbitError::NotFound {
                    kind: orbit_common::NotFoundKind::Task,
                    ..
                }) => "deleted".into(),
                Err(error) => return Err(error),
            };
            wedged.push(WedgedConsumer {
                definition: definition.name.clone(),
                action_id,
                terminal_status,
                reason: active.reason,
            });
        }
    }

    Ok(wedged)
}

/// The reason evaluation would defer with when `branch` does not resolve,
/// or `None` when it does. Only a local ref lookup: no fetch, no history,
/// no provider. The delivery tick fetches `origin/<branch>` when a remote
/// exists; this read stays on `refs/heads`, and health compares the cursor
/// with the remote-tracking ref without fetching.
pub(super) fn branch_unavailable(source: &Source<'_>, branch: &str) -> Option<String> {
    source.verify_branch(branch).err().map(|error| match error {
        AutomationError::Deferred(reason) => reason.to_string(),
        other => other.to_string(),
    })
}

pub(crate) fn inspect_auto_task(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    now: DateTime<Utc>,
) -> Result<AutomationDiagnostic, OrbitError> {
    inspect_auto_task_inner(runtime, definition, now, || {
        AutomationAutoTask(runtime.host())
            .open_auto_task_instance_id(definition)
            .map(|id| id.is_some())
    })
}

/// Inspect a delivery auto-task using the shared open-instance rule's already
/// computed result. Batch dashboard inspection reuses its request's metadata
/// listing rather than querying task state again for every definition.
pub(crate) fn inspect_auto_task_with_open_instance(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    now: DateTime<Utc>,
    has_open_instance: bool,
) -> Result<AutomationDiagnostic, OrbitError> {
    inspect_auto_task_inner(runtime, definition, now, || Ok(has_open_instance))
}

fn inspect_auto_task_inner(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    now: DateTime<Utc>,
    has_open_instance: impl FnOnce() -> Result<bool, OrbitError>,
) -> Result<AutomationDiagnostic, OrbitError> {
    let (ownership, trigger, epoch) =
        ownership::resolve_delivery_auto_task(runtime.stored(), definition)?;
    // Match `auto_task_admission_deferral`: stale bundled contracts hold
    // admission regardless of `dedupe` and ahead of `skip_if_open`.
    let admission_deferral = if let Err(error) =
        AutomationAutoTask(runtime.host()).auto_task_stale_contract_hold(definition)
    {
        Some(error.to_string())
    } else if definition.dedupe == DedupePolicy::SkipIfOpen && has_open_instance()? {
        Some("open_instance".into())
    } else {
        None
    };

    inspect(
        runtime,
        Inspection {
            kind: "auto-task",
            name: &definition.name,
            epoch: &epoch,
            trigger: &trigger,
            ownership,
            enabled: super::auto_task_enabled(runtime.base(), definition),
            admission_deferral,
            adopts_settings: true,
            definition: Some(definition),
        },
        now,
        None,
    )
}

#[cfg(feature = "test-support")]
pub fn inspect_routine(
    runtime: &Run,
    definition: &RoutineDefinition,
    now: DateTime<Utc>,
) -> Result<AutomationDiagnostic, OrbitError> {
    inspect_routine_with_cache(runtime, definition, now, &SourceCache::default())
}

pub(crate) fn inspect_routine_with_cache(
    runtime: &Run,
    definition: &RoutineDefinition,
    now: DateTime<Utc>,
    cache: &SourceCache,
) -> Result<AutomationDiagnostic, OrbitError> {
    // Status decides nothing, so its task reads do not queue behind every
    // admission and commit waiting on the task store.
    orbit_store::TaskCommitBoundary::observe_for_status(|| {
        inspect_routine_status(runtime, definition, now, cache)
    })
}

fn inspect_routine_status(
    runtime: &Run,
    definition: &RoutineDefinition,
    now: DateTime<Utc>,
    cache: &SourceCache,
) -> Result<AutomationDiagnostic, OrbitError> {
    if definition.trigger.state.is_some() {
        return evaluate_with_cache(runtime, definition, true, now, Some(cache));
    }

    let (ownership, effective_trigger, epoch) =
        ownership::resolve_delivery_routine(runtime.stored(), definition)?;

    inspect(
        runtime,
        Inspection {
            kind: "routine",
            name: &definition.name,
            epoch: &epoch,
            trigger: &effective_trigger,
            ownership,
            enabled: definition.enabled,
            admission_deferral: None,
            adopts_settings: false,
            definition: None,
        },
        now,
        Some(cache),
    )
}

fn inspect(
    runtime: &Run,
    request: Inspection<'_>,
    now: DateTime<Utc>,
    cache: Option<&SourceCache>,
) -> Result<AutomationDiagnostic, OrbitError> {
    let Inspection {
        kind,
        name,
        epoch,
        trigger,
        ownership,
        enabled,
        admission_deferral,
        adopts_settings,
        definition,
    } = request;

    let consumer = super::consumer_key(runtime.stored(), kind, name)?;
    let store = runtime.stored().sqlite_store()?;
    let state = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))?;

    let definition_changed = state
        .as_ref()
        .is_some_and(|state| state.epoch != epoch || state.branch != trigger.branch);

    // An owned, enabled auto-task adopts a compatible edit at its next tick,
    // so only an edit the evaluator would refuse holds the consumer, and the
    // diagnostic names the refusals `recover` would report.
    let adoptable = adopts_settings && enabled && ownership.owned_here;
    let refusals = match &state {
        Some(state) if definition_changed && adoptable => {
            let action_terminal = definition.is_some_and(|definition| {
                super::auto_task_action_liveness(runtime, definition, Some(state), now).terminal
            });
            adoption_refusals(
                runtime.base(),
                &store,
                state,
                epoch,
                trigger,
                action_terminal,
            )?
        }
        _ => Vec::new(),
    };
    let definition_held = definition_changed && (!adoptable || !refusals.is_empty());

    // Mirrors the evaluator's precedence without advancing any state. An
    // edited definition comes first: it has to be restored before any owner
    // question matters.
    let reason = if definition_held {
        delivery::DEFINITION_CHANGED.into()
    } else if !enabled {
        "disabled".into()
    } else if let Some(refusal) = ownership.refusal() {
        refusal.into()
    } else {
        match &state {
            // A baseline needs the configured branch to resolve. Reporting the
            // same failure the tick defers with here is what tells an operator
            // why `awaiting_baseline` never ends. This read stays on the local
            // ref: the tick fetches `origin/<branch>` when a remote exists,
            // and health compares the cursor with that remote-tracking ref
            // without fetching. Inspection fetches no history or provider
            // evidence.
            None => branch_unavailable(
                &match cache {
                    Some(cache) => Source::read_only_with_cache(
                        &runtime.base().paths().repo_root,
                        cache,
                        runtime.base().env(),
                    ),
                    None => Source::new(&runtime.base().paths().repo_root, runtime.base().env()),
                },
                &trigger.branch,
            )
            .unwrap_or_else(|| "awaiting_baseline".into()),
            // A stall suspends evaluation ahead of any scheduling question,
            // and the evaluator reports it so.
            Some(state) => match &state.stall {
                Some(stall) => delivery::stall::stalled_reason(&stall.reason),
                None => {
                    scheduling_reason(state, trigger, admission_deferral.as_deref(), now).into()
                }
            },
        }
    };

    Ok(AutomationDiagnostic {
        reason,
        state,
        ownership: Some(ownership),
        batch: Vec::new(),
        refusals,
        waivers: store
            .read()
            .and_then(|snapshot| snapshot.automation().waivers(&consumer, 20))?,
        receipts: store
            .read()
            .and_then(|snapshot| snapshot.automation().receipts(&consumer, 20))?
            .into_iter()
            .map(Into::into)
            .collect(),
    })
}

/// The evaluator's adoption refusals for `state`, against the repository the
/// configured branch resolves to now. A branch that does not resolve is
/// reported on its own; judged against the recorded repository, the edit
/// reads as the tick that resolves the branch again would find it.
fn adoption_refusals(
    runtime: &Base,
    store: &orbit_store::Store,
    state: &AutomationState,
    epoch: &str,
    trigger: &DeliveryTrigger,
    action_terminal: bool,
) -> Result<Vec<String>, OrbitError> {
    let repository = if state.branch == trigger.branch {
        // Adoption is judged from the checkout, and `auto-task show` must not
        // fetch. A branch that does not resolve keeps the recorded repository.
        Source::new(&runtime.paths().repo_root, runtime.env())
            .local_head(&trigger.branch)
            .map(|(repository, _)| repository)
            .unwrap_or_else(|_| state.repository.clone())
    } else {
        state.repository.clone()
    };

    delivery::adopt::refusals(store, state, epoch, trigger, &repository, action_terminal)
        .map_err(orbit_automation::automation_error_to_orbit)
}

/// Why a baselined consumer owned here is or is not due, read from persisted
/// state alone.
fn scheduling_reason<'a>(
    state: &AutomationState,
    trigger: &DeliveryTrigger,
    admission_deferral: Option<&'a str>,
    now: DateTime<Utc>,
) -> &'a str {
    let active_is_settled = state
        .active
        .as_ref()
        .is_some_and(|active| matches!(active.state, BatchState::Exhausted | BatchState::Failed));
    let claim_awaiting_admission = state
        .active
        .as_ref()
        .filter(|active| active.action_id.is_none() && active.state == BatchState::Claimed);
    let security_trigger_risk = if trigger.classifies_security_risk() {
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
            .max(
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
    let threshold_reached = trigger.coverage != CoverageClass::ScopedSecurityReviewV1
        && state.pending.len() >= trigger.threshold;
    let oldest_waited_out = trigger.coverage != CoverageClass::ScopedSecurityReviewV1
        && state.pending.first().is_some_and(|oldest| {
            now.signed_duration_since(oldest.landed_at).num_minutes()
                >= i64::from(trigger.max_wait_minutes)
        });

    if active_is_settled {
        "needs_attention"
    } else if claim_awaiting_admission
        .is_some_and(|active| active.attempt > 1 && now > active.deadline())
    {
        "retry_deadline_expired"
    } else if claim_awaiting_admission
        .is_some_and(|active| active.retry_after.is_some_and(|at| now < at))
    {
        "retry_backoff"
    } else if state.active.is_some() {
        "batch_pending"
    } else if (due_security || threshold_reached || oldest_waited_out)
        && let Some(reason) = admission_deferral
    {
        reason
    } else if security_trigger_risk == Some(SecurityRiskLevel::TrustBoundary) {
        "security_boundary_triggered"
    } else if security_trigger_risk == Some(SecurityRiskLevel::Unmapped) {
        "unmapped_security_change"
    } else if threshold_reached {
        "threshold_reached"
    } else if oldest_waited_out {
        "max_wait_reached"
    } else if !state.unresolved.is_empty() {
        "evidence_unavailable"
    } else if trigger.coverage == CoverageClass::ScopedSecurityReviewV1 && !state.pending.is_empty()
    {
        "low_risk_only"
    } else {
        "not_due"
    }
}
