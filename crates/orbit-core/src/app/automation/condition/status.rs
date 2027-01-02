//! Read projections of condition state for explain, `routine list`,
//! `auto-task list` and the dashboard: ownership, arm states and holds, the
//! stall, recent fires with their upstream chain, and `self` (§9, §11).

use chrono::{DateTime, Duration, Utc};
use orbit_automation::condition::{CheckedCondition, ConditionCarrier, self_facts};
use orbit_common::OrbitError;
use orbit_types::workflow::automation::{
    ConditionArm, ConditionFire, ConditionPass, ConditionSkip, ConditionStall, ConditionState,
    ConditionSubject,
};
use orbit_types::workflow::{AutoTaskDefinition, AutoTaskSchedule, RoutineDefinition};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;

use super::{ConditionDefinition, condition_refusal, facts, load_condition_state};
use crate::app::automation::AutomationAutoTaskPort;
use crate::app::automation::for_each_workspace_consumer_state;
use crate::app::port::AutomationAutoTask;
use crate::runtime::Host;
use crate::runtime::Stored;

/// Most fires and subjects one status lists.
const LISTED: usize = 20;

/// One fire as surfaces show it.
#[derive(Debug, Clone, Serialize)]
pub struct ConditionFireView {
    pub fire_id: String,
    pub subject: String,
    pub revision: String,
    pub depth: u32,
    pub state: &'static str,
    pub observed_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acknowledged_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_fire_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Upstream fires, nearest first, back to one with no origin.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<ConditionChainLink>,
}

impl ConditionFireView {
    fn of(fire: &ConditionFire) -> Self {
        Self {
            fire_id: fire.fire_id.clone(),
            subject: fire.subject.clone(),
            revision: fire.revision.clone(),
            depth: fire.depth,
            state: fire.state.as_str(),
            observed_at: fire.observed_at,
            action_id: fire.action_id.clone(),
            acknowledged_at: fire.acknowledged_at,
            parent_fire_id: fire.parent_fire_id.clone(),
            detail: fire.detail.clone(),
            chain: Vec::new(),
        }
    }
}

/// One upstream fire.
#[derive(Debug, Clone, Serialize)]
pub struct ConditionChainLink {
    pub fire_id: String,
    /// `routine:<name>` or `auto-task:<name>`; absent when the record is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    /// The fire record is past retention or was forgotten.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
}

/// One tracked subject.
#[derive(Debug, Clone, Serialize)]
pub struct ConditionSubjectView {
    pub key: String,
    pub arm: &'static str,
    pub arm_sequence: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub true_since: Option<DateTime<Utc>>,
    /// Minutes of `for_minutes` still to hold before a fire.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_remaining_minutes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub baselined: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<DateTime<Utc>>,
}

impl ConditionSubjectView {
    pub(crate) fn from_subject(
        key: &str,
        subject: &ConditionSubject,
        hold: Duration,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            key: key.to_string(),
            arm: subject.arm.as_str(),
            arm_sequence: subject.arm_sequence,
            true_since: subject.true_since,
            hold_remaining_minutes: (hold > Duration::zero() && subject.deferred.is_none())
                .then_some(subject.true_since)
                .flatten()
                .map(|since| {
                    let remaining_secs = (hold - now.signed_duration_since(since)).num_seconds();
                    if remaining_secs <= 0 {
                        0
                    } else {
                        (remaining_secs + 59) / 60
                    }
                }),
            deferred: subject.deferred.clone(),
            baselined: subject.baselined,
            last_fired_at: subject.last_fired_at,
        }
    }
}

/// `self` as the next pass reads it.
#[derive(Debug, Clone, Serialize)]
pub struct ConditionSelfView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fired: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_minted: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_minted_task: Option<String>,
    /// Whether the definition declares a completion contract, so it has an
    /// accepted-result history that `last_succeeded_at` reads.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub completion_contract: bool,
    /// When the contract last accepted a result; absent when none yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_succeeded_at: Option<DateTime<Utc>>,
    /// Why the accepted-result history could not be read, when it could not.
    /// Unreadable is not "never succeeded".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_succeeded_unavailable: Option<String>,
    pub fires_24h: i64,
}

/// One `auto_tasks['<name>']` history the condition reads, as the next pass
/// reads it.
#[derive(Debug, Clone, Serialize)]
pub struct ConditionAcceptedHistoryView {
    /// When the named auto-task's completion contract last accepted a result;
    /// absent when its readable history holds none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_succeeded_at: Option<DateTime<Utc>>,
    /// Why the history is unavailable (no such definition, no completion
    /// contract, or unreadable). Unavailable is not "never succeeded".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

/// A condition definition's durable state, projected.
#[derive(Debug, Clone, Serialize)]
pub struct ConditionStatus {
    pub consumer: String,
    /// `owned_here`, or why this checkout never fires it.
    pub ownership: &'static str,
    /// Whether any pass recorded state yet.
    pub tracked: bool,
    /// Whether the latest pass saw the definition enabled.
    pub enabled_seen: bool,
    /// Whether the stored edge memory belongs to the current definition; a
    /// changed definition baselines on its next pass.
    pub epoch_current: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stall: Option<ConditionStall>,
    pub armed: usize,
    pub fired: usize,
    pub holding: usize,
    pub waiting: usize,
    pub pending_intents: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_pass: Option<ConditionPass>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fire: Option<ConditionFireView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_skip: Option<ConditionSkip>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub skip_counts: BTreeMap<String, u64>,
    #[serde(rename = "self")]
    pub self_view: ConditionSelfView,
    /// The named auto-task histories the condition reads, by name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub auto_tasks: BTreeMap<String, ConditionAcceptedHistoryView>,
    /// Newest first, with each fire's upstream chain.
    pub recent_fires: Vec<ConditionFireView>,
    /// Holding, waiting and fired subjects first.
    pub subjects: Vec<ConditionSubjectView>,
}

/// The compact projection list surfaces carry: ownership, counts, the
/// stall, the last pass, and the last fire and skip with its reason.
#[derive(Debug, Clone, Serialize)]
pub struct ConditionListing {
    pub ownership: &'static str,
    pub tracked: bool,
    pub armed: usize,
    pub holding: usize,
    pub waiting: usize,
    pub fired: usize,
    pub pending_intents: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stall: Option<ConditionStall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_pass: Option<ConditionPass>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fire: Option<ConditionFireView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_skip: Option<ConditionSkip>,
}

impl From<ConditionStatus> for ConditionListing {
    fn from(status: ConditionStatus) -> Self {
        Self {
            ownership: status.ownership,
            tracked: status.tracked,
            armed: status.armed,
            holding: status.holding,
            waiting: status.waiting,
            fired: status.fired,
            pending_intents: status.pending_intents,
            stall: status.stall,
            last_pass: status.last_pass,
            last_fire: status.last_fire,
            last_skip: status.last_skip,
        }
    }
}

/// Every fire this workspace's condition consumers record, by ID.
type FireIndex = HashMap<String, (String, ConditionFire)>;

/// A routine or auto-task by name that carries a condition.
pub(crate) struct FoundCondition {
    pub(crate) carrier: ConditionCarrier,
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) enabled: bool,
    pub(crate) definition: FoundDefinition,
}

impl FoundCondition {
    pub(crate) fn condition_definition(&self) -> Result<ConditionDefinition<'_>, OrbitError> {
        match &self.definition {
            FoundDefinition::Routine(definition) => ConditionDefinition::of_routine(definition),
            FoundDefinition::AutoTask(definition) => ConditionDefinition::of_auto_task(definition),
        }
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "{} '{}' has no condition",
                self.carrier.kind(),
                self.name
            ))
        })
    }
}

pub(crate) enum FoundDefinition {
    Routine(Box<RoutineDefinition>),
    AutoTask(Box<AutoTaskDefinition>),
}

/// A routine or auto-task by that name, with or without a condition.
struct LoadedCarrier {
    carrier: ConditionCarrier,
    name: String,
    path: String,
    enabled: bool,
    definition: FoundDefinition,
    has_condition: bool,
}

/// The list projection of a routine's condition, `None` for any other
/// trigger.
pub(crate) fn routine_condition_listing(
    rt: &Host,
    definition: &RoutineDefinition,
) -> Result<Option<ConditionListing>, OrbitError> {
    ConditionDefinition::of_routine(definition)
        .map(|condition| condition_status(rt, &condition, Utc::now()).map(Into::into))
        .transpose()
}

/// The list projection of an auto-task's condition, `None` for any
/// other schedule.
pub(crate) fn auto_task_condition_listing(
    rt: &Host,
    definition: &AutoTaskDefinition,
) -> Result<Option<ConditionListing>, OrbitError> {
    ConditionDefinition::of_auto_task(definition)
        .map(|condition| condition_status(rt, &condition, Utc::now()).map(Into::into))
        .transpose()
}

/// Find the named definition among this checkout's routines and
/// auto-tasks and require that it carries a condition. `selector` is a
/// name, or `routine:<name>` / `auto-task:<name>`.
pub(crate) fn condition_definition_for(
    rt: &Host,
    selector: &str,
) -> Result<FoundCondition, OrbitError> {
    let selector = selector.trim();
    let (kinds, name) = match selector.split_once(':') {
        Some(("routine", name)) => (&[ConditionCarrier::Routine][..], name),
        Some(("auto-task", name)) => (&[ConditionCarrier::AutoTask][..], name),
        _ => (
            &[ConditionCarrier::Routine, ConditionCarrier::AutoTask][..],
            selector,
        ),
    };
    if name.is_empty() {
        return Err(OrbitError::InvalidInput(
            "definition must name a routine or auto-task".into(),
        ));
    }
    let mut found = Vec::new();
    for carrier in kinds {
        if let Some(definition) = load_condition_carrier(rt, *carrier, name)? {
            found.push(definition);
        }
    }
    match found.len() {
        0 => Err(OrbitError::InvalidInput(match kinds {
            [ConditionCarrier::Routine] => format!(
                "no routine named '{name}' in this workspace{}",
                orbit_common::not_found_guidance::ROUTINE_LIST
            ),
            [ConditionCarrier::AutoTask] => format!(
                "no auto-task named '{name}' in this workspace{}",
                orbit_common::not_found_guidance::EXPLAIN_AUTO_TASK_LIST
            ),
            _ => format!(
                "no routine or auto-task named '{name}' in this workspace{}",
                orbit_common::not_found_guidance::ROUTINE_OR_AUTO_TASK_LIST
            ),
        })),
        1 => {
            let carrier = found.remove(0);
            if !carrier.has_condition {
                return Err(OrbitError::InvalidInput(format!(
                    "{} '{}' has no condition; this covers {} triggers only",
                    carrier.carrier.kind(),
                    carrier.name,
                    carrier.carrier.clause()
                )));
            }
            Ok(FoundCondition {
                carrier: carrier.carrier,
                name: carrier.name,
                path: carrier.path,
                enabled: carrier.enabled,
                definition: carrier.definition,
            })
        }
        _ => Err(OrbitError::InvalidInput(format!(
            "both a routine and an auto-task are named '{name}'; pass routine:{name} or \
             auto-task:{name}"
        ))),
    }
}

fn load_condition_carrier(
    rt: &Host,
    carrier: ConditionCarrier,
    name: &str,
) -> Result<Option<LoadedCarrier>, OrbitError> {
    match carrier {
        ConditionCarrier::Routine => {
            let Some((path, loaded)) = orbit_automation::routines::loader::find_routine_definition(
                &rt.base().shared_root(),
                name,
            ) else {
                return Ok(None);
            };
            let definition = loaded.map_err(|error| {
                OrbitError::InvalidInput(format!(
                    "routine '{name}' does not load ({}): {error}",
                    path.display()
                ))
            })?;
            let has_condition = definition.trigger.condition.is_some();
            Ok(Some(LoadedCarrier {
                carrier,
                name: definition.name.clone(),
                path: path.display().to_string(),
                enabled: definition.enabled,
                definition: FoundDefinition::Routine(Box::new(definition)),
                has_condition,
            }))
        }
        ConditionCarrier::AutoTask => {
            let Some(path) = AutomationAutoTask(rt).auto_task_discovery_path(name)? else {
                return Ok(None);
            };
            let definition = AutomationAutoTask(rt)
                .validated_auto_task_definition(name)?
                .ok_or_else(|| {
                    OrbitError::InvalidInput(format!("auto-task '{name}' is no longer defined"))
                })?;
            let has_condition = matches!(definition.schedule, AutoTaskSchedule::Condition { .. });
            Ok(Some(LoadedCarrier {
                carrier,
                name: definition.name.clone(),
                path: path.display().to_string(),
                enabled: definition.enabled,
                definition: FoundDefinition::AutoTask(Box::new(definition)),
                has_condition,
            }))
        }
    }
}

/// The status of one condition definition, read-only.
pub(crate) fn condition_status(
    runtime: &Host,
    definition: &ConditionDefinition<'_>,
    now: DateTime<Utc>,
) -> Result<ConditionStatus, OrbitError> {
    let (consumer, state) =
        load_condition_state(runtime.stored(), definition.carrier, definition.name)?;
    let checked =
        orbit_automation::condition::check_condition(definition.condition, definition.carrier).ok();
    condition_status_from_loaded(
        runtime,
        definition,
        consumer,
        state.as_ref(),
        checked.as_ref(),
        now,
    )
}

/// Project one condition definition's status from an already-loaded consumer
/// state and checked condition, avoiding a duplicate store read and re-check.
pub(crate) fn condition_status_from_loaded(
    runtime: &Host,
    definition: &ConditionDefinition<'_>,
    consumer: String,
    state: Option<&ConditionState>,
    checked: Option<&CheckedCondition>,
    now: DateTime<Utc>,
) -> Result<ConditionStatus, OrbitError> {
    let epoch = definition.epoch()?;
    let ownership = condition_refusal(runtime.stored()).unwrap_or("owned_here");
    let Some(state) = state else {
        return Ok(ConditionStatus {
            consumer,
            ownership,
            tracked: false,
            enabled_seen: false,
            epoch_current: false,
            stall: None,
            armed: 0,
            fired: 0,
            holding: 0,
            waiting: 0,
            pending_intents: 0,
            last_pass: None,
            last_fire: None,
            last_skip: None,
            skip_counts: BTreeMap::new(),
            self_view: self_view(runtime, definition, None, now),
            auto_tasks: named_history_view(runtime, checked),
            recent_fires: Vec::new(),
            subjects: Vec::new(),
        });
    };
    let hold = Duration::minutes(i64::try_from(definition.condition.for_minutes).unwrap_or(0));
    let index = fire_index(runtime.stored())?;
    let mut subjects = state
        .subjects
        .iter()
        .map(|(key, subject)| ConditionSubjectView::from_subject(key, subject, hold, now))
        .collect::<Vec<_>>();
    subjects.sort_by_key(|subject| {
        (
            subject.true_since.is_none(),
            subject.deferred.is_none(),
            subject.arm != "fired" || subject.baselined,
            subject.key.clone(),
        )
    });
    let recent_fires = state
        .fires
        .iter()
        .rev()
        .take(LISTED)
        .map(|fire| {
            let mut view = ConditionFireView::of(fire);
            view.chain = chain_from(&index, fire);
            view
        })
        .collect::<Vec<_>>();
    Ok(ConditionStatus {
        consumer,
        ownership,
        tracked: true,
        enabled_seen: state.enabled,
        epoch_current: state.epoch == epoch,
        stall: state.stall.clone(),
        armed: count(state, hold, |arm, holding, waiting| {
            arm == ConditionArm::Armed && !holding && !waiting
        }),
        fired: count(state, hold, |arm, _, _| arm == ConditionArm::Fired),
        holding: count(state, hold, |arm, holding, _| {
            arm == ConditionArm::Armed && holding
        }),
        waiting: count(state, hold, |_, _, waiting| waiting),
        pending_intents: state
            .fires
            .iter()
            .filter(|fire| fire.state.as_str() == "intent")
            .count(),
        last_pass: state.last_pass.at.map(|_| state.last_pass.clone()),
        last_fire: recent_fires.first().cloned(),
        last_skip: state.last_skip.clone(),
        skip_counts: state.skip_counts.clone(),
        self_view: self_view(runtime, definition, Some(state), now),
        auto_tasks: named_history_view(runtime, checked),
        recent_fires,
        subjects: subjects.into_iter().take(LISTED).collect(),
    })
}

/// Count subjects by arm and whether they are serving a `for_minutes` hold.
/// A true subject without a hold is an edge a stall or cap is keeping back,
/// not a hold.
fn count(
    state: &ConditionState,
    hold: Duration,
    keep: impl Fn(ConditionArm, bool, bool) -> bool,
) -> usize {
    state
        .subjects
        .values()
        .filter(|subject| {
            let waiting = subject.deferred.is_some();
            let holding = hold > Duration::zero() && subject.true_since.is_some() && !waiting;
            keep(subject.arm, holding, waiting)
        })
        .count()
}

fn self_view(
    runtime: &Host,
    definition: &ConditionDefinition<'_>,
    state: Option<&ConditionState>,
    now: DateTime<Utc>,
) -> ConditionSelfView {
    let facts = facts::with_accepted_history(
        runtime,
        definition.target.auto_task(),
        self_facts(state, now),
    );
    ConditionSelfView {
        last_fired: facts.last_fired,
        last_minted: facts.last_minted,
        last_minted_task: facts.last_minted_task,
        completion_contract: definition
            .target
            .auto_task()
            .is_some_and(|definition| definition.completion.is_some()),
        last_succeeded_at: facts.last_succeeded_at,
        last_succeeded_unavailable: facts.last_succeeded_unreadable,
        fires_24h: facts.fires_24h,
    }
}

/// The `auto_tasks['<name>']` histories the condition reads, from the same
/// read the pass and explain use. A condition that does not load reads none.
fn named_history_view(
    runtime: &Host,
    checked: Option<&CheckedCondition>,
) -> BTreeMap<String, ConditionAcceptedHistoryView> {
    let Some(checked) = checked else {
        return BTreeMap::new();
    };
    facts::named_accepted_history(runtime, &checked.reads.auto_task_histories)
        .into_iter()
        .map(|(name, history)| {
            (
                name,
                ConditionAcceptedHistoryView {
                    last_succeeded_at: history.last_succeeded_at,
                    unavailable: history.unavailable,
                },
            )
        })
        .collect()
}

fn fire_index(runtime: &Stored) -> Result<FireIndex, OrbitError> {
    let Some(machine) = runtime.automation_machine_identity() else {
        return Ok(HashMap::new());
    };
    let prefix = format!("{machine}/{}/", runtime.base().workspace_id()?);
    let store = runtime.sqlite_store()?;
    let mut index = HashMap::new();
    let _: ControlFlow<std::convert::Infallible> = for_each_workspace_consumer_state(
        &prefix,
        |after, limit| {
            store
                .read()
                .and_then(|snapshot| snapshot.condition().states_page(&prefix, after, limit))
        },
        |state| &state.consumer,
        |state| {
            let trigger = trigger_of(&state.consumer);
            for fire in state.fires {
                index.insert(fire.fire_id.clone(), (trigger.clone(), fire));
            }
            Ok(ControlFlow::Continue(()))
        },
    )?;
    Ok(index)
}

/// `machine/workspace/kind/name` → `kind:name`.
fn trigger_of(consumer: &str) -> String {
    let mut parts = consumer.rsplitn(3, '/');
    let name = parts.next().unwrap_or_default();
    let kind = parts.next().unwrap_or_default();
    format!("{kind}:{name}")
}

fn chain_from(index: &FireIndex, fire: &ConditionFire) -> Vec<ConditionChainLink> {
    let mut chain = Vec::new();
    let mut next = fire.parent_fire_id.clone();
    // Depth is bounded at five; a few more links show a refused loop.
    while let Some(fire_id) = next.take() {
        if chain.len() > 8
            || chain
                .iter()
                .any(|link: &ConditionChainLink| link.fire_id == fire_id)
        {
            break;
        }
        match index.get(&fire_id) {
            Some((trigger, parent)) => {
                next = parent.parent_fire_id.clone();
                chain.push(ConditionChainLink {
                    fire_id,
                    trigger: Some(trigger.clone()),
                    subject: Some(parent.subject.clone()),
                    depth: Some(parent.depth),
                    action_id: parent.action_id.clone(),
                    missing: false,
                });
            }
            None => chain.push(ConditionChainLink {
                fire_id,
                trigger: None,
                subject: None,
                depth: None,
                action_id: None,
                missing: true,
            }),
        }
    }
    chain
}
