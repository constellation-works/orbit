use orbit_common::OrbitError;
use orbit_engine::DispatchError;
use orbit_types::task::{Task, TaskComplexity};
use orbit_types::workflow::automation::members::{
    MemberAttempt, PreparationPolicy, StateTriggerKind,
};
use orbit_types::workflow::{JobRunTriggerKind, ShipMode};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::exclusion::ExcludedEvidence;
use super::{exclusion, repilot};
use crate::app::task::PilotTaskReservation;
use crate::app::task::pilot::feasibility::FEASIBILITY_RULES;
use crate::app::task::pilot::input::{bounded_usize, requested_workspace_root, string_array};
use crate::app::task::pilot::persist::source_superseded;
use crate::app::task::pilot::recheck::{RECHECK, RECHECKS, RecheckRequest};
use crate::app::task::pilot::source::{SourceSnapshot, resolve_source_snapshot};
use crate::app::task::pilot::validation_tool::ImplementationLane;
use crate::app::task::pilot::{
    AGENT_CORPUS_MAPPING, AGENT_CORPUS_MAPPINGS, COMMENT_HYGIENE_BATCH, COMMENT_HYGIENE_BATCHES,
    CONTEXT_CREATION_SELECTORS, OPERATOR_TOOL_CANDIDATES, REQUIRED_EXISTING_SELECTORS,
    requested_base_branch,
};
use crate::app::task::{TaskAutomationPort, TaskDispatchPort, TaskRunReadPort};
use crate::runtime::Run;

const DEFAULT_MAX_PARTITION_SIZE: usize = 5;

const HARD_MAX_PARTITION_SIZE: usize = 5;

const DEFAULT_MAX_TASKS: usize = 50;

const HARD_MAX_TASKS: usize = 500;

/// Cap on individually itemized `excluded` entries in routine discovery output.
/// Automatic-mode exclusions still carry full counts by reason; this bounds
/// only the per-task sample so evidence size stops scaling with terminal
/// workspace history [ORB-11244].
pub(super) const MAX_EXCLUDED_SAMPLE: usize = 20;

/// A task the workspace's PR pipeline could not deliver: no Git remote of the
/// checkout names a network host. Preparing it would only stage work that
/// fails at `pr_open`.
pub(super) const PR_FORGE_REMOTE_MISSING: &str = "pr_forge_remote_missing";

/// A task assigned to a human crew: operator work the pilot never assesses,
/// warns on or holds.
pub(super) const HUMAN_CREW_EXCLUSION: &str = "human_crew";

/// Per-task snapshot fields each partition gathers by task ID, in output
/// order: (snapshot key, partition key, skip empty arrays).
const PARTITION_FIELDS: [(&str, &str, bool); 6] = [
    (OPERATOR_TOOL_CANDIDATES, OPERATOR_TOOL_CANDIDATES, false),
    (COMMENT_HYGIENE_BATCH, COMMENT_HYGIENE_BATCHES, false),
    (AGENT_CORPUS_MAPPING, AGENT_CORPUS_MAPPINGS, false),
    (CONTEXT_CREATION_SELECTORS, CONTEXT_CREATION_SELECTORS, true),
    (
        REQUIRED_EXISTING_SELECTORS,
        REQUIRED_EXISTING_SELECTORS,
        true,
    ),
    (RECHECK, RECHECKS, false),
];

type PrForge<'a> = <crate::app::port::TaskJob<'a> as TaskDispatchPort>::PrForge;

/// The stored crew, the effort its complexity resolves to and that complexity.
type CrewKey = (Option<String>, Option<String>, Option<TaskComplexity>);

/// The call's runtime, action name and input.
pub(super) struct Request<'a> {
    pub(super) runtime: &'a Run,
    pub(super) action: &'a str,
    pub(super) input: &'a Value,
}

/// What every phase reads: the request, its claim and source, and the
/// workspace state read before any selection.
pub(super) struct Prep<'a> {
    pub(super) runtime: &'a Run,
    pub(super) action: &'a str,
    pub(super) input: &'a Value,
    pub(super) workspace_root: PathBuf,
    pub(super) claim: Option<MemberAttempt>,
    pub(super) source: Option<SourceSnapshot>,
    pub(super) policy: PreparationPolicy,
    /// Claimed tasks the branch changed under; apply carries these outcomes.
    pub(super) stale_claimed: BTreeMap<String, String>,
    pub(super) max_partition_size: usize,
    pub(super) max_tasks: usize,
    pub(super) explicit_task_ids: Vec<String>,
    pub(super) recheck_request: RecheckRequest,
    pub(super) force_no_diff: bool,
    pub(super) task_pilot_routine: bool,
    pub(super) run_id: Option<&'a str>,
    pub(super) active_preparations: BTreeMap<String, BTreeSet<String>>,
    pub(super) ship_mode: ShipMode,
    pub(super) forge: PrForge<'a>,
}

impl<'a> Prep<'a> {
    /// Input and claim checks, and the workspace reads every phase shares.
    pub(super) fn open(request: Request<'a>) -> Result<Self, DispatchError> {
        let Request {
            runtime,
            action,
            input,
        } = request;
        let fail = |error: OrbitError| DispatchError::action_failed(action, error.to_string());
        let workspace_root = requested_workspace_root(runtime.base(), action, input)?;
        let claim = crate::app::port::TaskAutomation(runtime)
            .state_claim(input)
            .map_err(fail)?;
        let source = resolve_source_snapshot(runtime.base(), action, input, &workspace_root)?;
        if let Some(claim) = &claim
            && (source.as_ref().map(|s| &s.source_revision) != Some(&claim.member.source.commit)
                || input.get("task_ids") != Some(&json!(claim.task_ids())))
        {
            return Err(DispatchError::action_failed(
                action,
                "state-trigger source or task membership changed",
            ));
        }
        let max_partition_size = bounded_usize(
            action,
            input,
            "max_partition_size",
            DEFAULT_MAX_PARTITION_SIZE,
            HARD_MAX_PARTITION_SIZE,
        )?;
        let max_tasks = bounded_usize(
            action,
            input,
            "max_tasks",
            DEFAULT_MAX_TASKS,
            HARD_MAX_TASKS,
        )?;
        let explicit_task_ids = string_array(input, "task_ids", action)?;
        if explicit_task_ids.len() > HARD_MAX_TASKS {
            return Err(DispatchError::action_failed(
                action,
                format!(
                    "explicit task-pilot selection exceeds the limit of {HARD_MAX_TASKS} tasks"
                ),
            ));
        }
        let recheck_request = repilot::recheck_request(action, input)?;
        let force_no_diff = repilot::force_no_diff(action, input)?;
        let run_id = repilot::pilot_run_id(input);
        let run_trigger = match run_id {
            Some(run_id) => crate::app::port::TaskJob(runtime)
                .stored_run_state(run_id)
                .map_err(fail)?
                .and_then(|state| state.trigger),
            None => None,
        };
        // Only the seeded `task_pilot` routine (state-triggered
        // `preparation_eligible` or scheduled routine run) skips
        // `no-diff-expected` / `no-diff-needed` automatically. Manual CLI,
        // dashboard, MCP, decision and child runs keep assessing them when
        // asked; `no-pilot` still skips every unforced run.
        let is_task_pilot = |routine: &str| {
            crate::app::port::TaskAutomation(runtime).is_task_pilot_routine(routine)
        };
        let task_pilot_routine = match &claim {
            Some(claim) => {
                claim.kind == StateTriggerKind::PreparationEligible
                    && claim
                        .consumer
                        .rsplit_once("/routine/")
                        .is_some_and(|(_, name)| is_task_pilot(name))
            }
            None => run_trigger.as_ref().is_some_and(|trigger| {
                trigger.kind == JobRunTriggerKind::Routine
                    && trigger
                        .routine
                        .as_deref()
                        .or_else(|| {
                            trigger.consumer.as_deref().and_then(|consumer| {
                                consumer.rsplit_once("/routine/").map(|(_, name)| name)
                            })
                        })
                        .is_some_and(is_task_pilot)
            }),
        };
        let mut active_preparations = crate::app::port::TaskAutomation(runtime)
            .pilot_preparation_holders()
            .map_err(fail)?;
        // A retried prepare is not held by its own run.
        if let Some(run_id) = run_id {
            active_preparations.retain(|_, holders| {
                holders.remove(run_id);
                !holders.is_empty()
            });
        }
        let policy = crate::app::port::TaskAutomation(runtime)
            .claim_preparation_policy(claim.as_ref())
            .map_err(fail)?;
        // A claimed task the branch already changed under is not piloted
        // against the frozen source: it settles superseded, and its member is
        // claimed afresh at the head [ORB-14476]. Apply carries these outcomes.
        let stale_claimed = match &claim {
            Some(claim) => crate::app::port::TaskAutomation(runtime)
                .stale_claimed_tasks(
                    claim,
                    &policy,
                    &Value::Null,
                    &claim.task_ids(),
                    &BTreeMap::new(),
                )
                .map_err(fail)?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            runtime,
            action,
            input,
            workspace_root,
            claim,
            source,
            policy,
            stale_claimed,
            max_partition_size,
            max_tasks,
            explicit_task_ids,
            recheck_request,
            force_no_diff,
            task_pilot_routine,
            run_id,
            active_preparations,
            // Shared with delivery admission: the workspace's own ship mode
            // decides whether a task would take the PR route.
            ship_mode: runtime.base().automatic_delivery_ship_mode(),
            forge: PrForge::default(),
        })
    }

    pub(super) fn explicit_mode(&self) -> bool {
        !self.explicit_task_ids.is_empty()
    }

    pub(super) fn exclude_no_diff(&self) -> bool {
        self.task_pilot_routine && !self.force_no_diff
    }

    pub(super) fn exclude_no_pilot(&self) -> bool {
        !self.force_no_diff
    }

    pub(super) fn fail(&self, error: impl ToString) -> DispatchError {
        DispatchError::action_failed(self.action, error.to_string())
    }

    pub(super) fn forge_refused(&self, tags: &[String]) -> bool {
        crate::app::port::TaskJob(self.runtime).pr_route_lacks_forge(
            &self.forge,
            tags,
            self.ship_mode,
        )
    }

    /// Selection read the holders before any work. This re-check and this
    /// run's reservation are one critical section of the commit boundary, so
    /// of two runs preparing one task at once exactly one keeps it.
    pub(super) fn reserve(
        &self,
        mut retained: Vec<Retained>,
        selection: &mut Selection,
        superseded: &mut Vec<Value>,
    ) -> Result<Reserved, DispatchError> {
        let ids = retained
            .iter()
            .map(|task| task.task_id.clone())
            .collect::<Vec<_>>();
        let reservation = crate::app::port::TaskAutomation(self.runtime)
            .reserve_pilot_tasks(self.run_id, &ids)
            .map_err(|error| self.fail(format!("reserve pilot tasks: {error}")))?;
        let excluded = &mut selection.excluded;
        let (held, deferred) = match reservation {
            PilotTaskReservation::Reserved(held) => (held, None),
            PilotTaskReservation::Deferred { reason } => {
                for task in retained.drain(..) {
                    excluded.record(
                        &task.task_id,
                        "pilot_reservation_lock_busy",
                        &BTreeMap::new(),
                    );
                    // Supersede this preparation attempt, not the task
                    // material. Apply carries these outcomes so
                    // state-triggered members are observed afresh instead of
                    // recorded as failed assessments.
                    superseded.push(json!({
                        "task_id": task.task_id,
                        "outcome": "superseded",
                        "reason": "pilot_reservation_lock_busy",
                        "status": task.snapshot["status"],
                        "detail": reason,
                    }));
                }
                (
                    BTreeMap::new(),
                    Some(json!({"code": "lock_busy", "reason": reason})),
                )
            }
        };
        let held_reason = if self.explicit_mode() {
            "already_preparing"
        } else {
            "active_pilot_prepared"
        };
        let mut reserved = Reserved {
            task_ids: Vec::with_capacity(retained.len()),
            snapshots: Vec::with_capacity(retained.len()),
            crews: Vec::with_capacity(retained.len()),
            deferred,
        };
        for task in retained {
            if held.contains_key(&task.task_id) {
                excluded.record(&task.task_id, held_reason, &held);
                continue;
            }
            reserved.task_ids.push(task.task_id);
            reserved.snapshots.push(task.snapshot);
            reserved.crews.push(task.crew);
        }
        Ok(reserved)
    }

    pub(super) fn output(
        &self,
        selection: &Selection,
        lane: &ImplementationLane,
        superseded_during_preparation: Vec<Value>,
        reserved: Reserved,
        partitions: Vec<Value>,
    ) -> Value {
        let excluded = &selection.excluded;
        let source = self.source.as_ref();
        let superseded_by_source = self
            .stale_claimed
            .iter()
            .map(|(task_id, detail)| source_superseded(task_id, detail))
            .collect::<Vec<_>>();
        json!({
            "state_automation": self.claim,
            "superseded_by_source": superseded_by_source,
            "superseded_during_preparation": superseded_during_preparation,
            "source_age": source.map(|source| source.age(&self.workspace_root)),
            "mode": selection.mode,
            "workspace_path": self.workspace_root,
            // The only machine a `required_machine` finding may name.
            "owner_machine": self.runtime.stored().automation_execution_location(),
            // Callable tools of the activity that will implement the task, plus
            // both artifact-attachment paths. Null when that activity cannot be read.
            "implementation_lane": lane.prompt_input(),
            FEASIBILITY_RULES: lane.pilot_rules(),
            // Results of this run must carry the observed-revision proof.
            crate::app::task::pilot::source::INSPECTION_PROOF_KEY: true,
            "source": source.map(SourceSnapshot::to_json).unwrap_or_else(|| {
                json!({
                    "base_branch": requested_base_branch(self.runtime.base(), self.input),
                    "source_ref": Value::Null,
                    "source_revision": Value::Null,
                    "fast_forwarded": false,
                })
            }),
            "task_count": reserved.task_ids.len(),
            "task_ids": reserved.task_ids,
            "tasks": reserved.snapshots,
            "partition_size": self.max_partition_size,
            "partition_count": partitions.len(),
            "partitions": partitions,
            "reservation_deferred": reserved.deferred,
            "excluded": excluded.sample,
            "excluded_total": excluded.total,
            "excluded_by_reason": excluded.by_reason,
            "excluded_sample_truncated": excluded.total > excluded.sample.len(),
            "excluded_omitted_count": excluded.total.saturating_sub(excluded.sample.len()),
            // The one refusal behind every `pr_forge_remote_missing` exclusion,
            // naming the remotes and both ways out.
            "pr_forge_refusal": excluded
                .by_reason
                .contains_key(PR_FORGE_REMOTE_MISSING)
                .then(|| {
                    self.forge
                        .require(self.runtime.base())
                        .err()
                        .map(|error| error.to_string())
                })
                .flatten(),
        })
    }
}

/// The tasks one selection phase chose, with what hydration needs from it.
pub(super) struct Selection {
    pub(super) mode: &'static str,
    pub(super) task_ids: Vec<String>,
    pub(super) snapshots: Vec<Value>,
    pub(super) excluded: ExcludedEvidence,
    /// Automatic discovery only: tasks reselected because their meaning
    /// changed after their applied assessment (see `stale_repilot_candidate`).
    pub(super) stale_repilot_ids: BTreeSet<String>,
    /// Explicit selection only: each named task's history length, read
    /// before the selection read.
    pub(super) history_lens: BTreeMap<String, usize>,
}

pub(super) struct Retained {
    pub(super) task_id: String,
    pub(super) snapshot: Value,
    pub(super) crew: CrewKey,
}

pub(super) struct Hydrated {
    pub(super) lane: ImplementationLane,
    pub(super) retained: Vec<Retained>,
    pub(super) superseded: Vec<Value>,
}

pub(super) struct Reserved {
    pub(super) task_ids: Vec<String>,
    pub(super) snapshots: Vec<Value>,
    pub(super) crews: Vec<CrewKey>,
    pub(super) deferred: Option<Value>,
}

pub(crate) fn prepare(runtime: &Run, action: &str, input: &Value) -> Result<Value, DispatchError> {
    let prep = Prep::open(Request {
        runtime,
        action,
        input,
    })?;
    let mut selection = if prep.explicit_mode() {
        prep.select_explicit()?
    } else {
        prep.discover_automatic()?
    };
    if selection.task_ids.len() > prep.max_tasks {
        return Err(prep.fail(format!(
            "{} task-pilot selection contains {} tasks, exceeding max_tasks {}",
            selection.mode,
            selection.task_ids.len(),
            prep.max_tasks
        )));
    }
    let Hydrated {
        lane,
        retained,
        mut superseded,
    } = prep.hydrate(&mut selection)?;
    let reserved = prep.reserve(retained, &mut selection, &mut superseded)?;
    let partitions = partition(
        prep.max_partition_size,
        &reserved.task_ids,
        &reserved.snapshots,
        reserved.crews.clone(),
    );
    Ok(prep.output(&selection, &lane, superseded, reserved, partitions))
}

pub(super) fn task_snapshot(task: &Task) -> Value {
    exclusion::task_snapshot(
        &task.id,
        &task.title,
        task.status,
        task.complexity,
        &task.tags,
        &task.context_files,
    )
}

/// One crew per partition, then the size cap. A preparation pass may carry
/// siblings whose stored crews differ [ORB-16839]; each pilot worker still
/// sees a single crew. Same-crew selection order is unchanged, so a
/// homogeneous batch partitions exactly as a size-only split did. When the
/// task-pilot pool has `<crew>@auto` members, tasks also split by the
/// effort their filed complexity resolves to, so each partition runs at a
/// single effort; the partition carries the signal it resolves from.
fn partition(
    max_partition_size: usize,
    task_ids: &[String],
    snapshots: &[Value],
    crews: Vec<CrewKey>,
) -> Vec<Value> {
    let mut crews_seen: Vec<(Option<String>, Option<String>)> = Vec::new();
    let mut groups: Vec<(Vec<String>, Option<Value>)> = Vec::new();
    for (task_id, (crew, effort_key, complexity)) in task_ids.iter().zip(crews) {
        let key = (crew, effort_key);
        if let Some(index) = crews_seen.iter().position(|existing| existing == &key) {
            groups[index].0.push(task_id.clone());
        } else {
            let signal = crate::app::task::pilot::auto_effort::partition_signal(
                key.1.as_deref(),
                complexity,
            );
            crews_seen.push(key);
            groups.push((vec![task_id.clone()], signal));
        }
    }
    groups
        .iter()
        .flat_map(|(ids, signal)| {
            ids.chunks(max_partition_size)
                .map(move |chunk| (chunk, signal.as_ref()))
        })
        .enumerate()
        .map(|(partition_index, (ids, signal))| {
            let mut partition = json!({
                "partition_index": partition_index,
                "task_ids": ids,
            });
            if let Some(signal) = signal {
                partition[crate::app::task::pilot::auto_effort::AUTO_EFFORT_SIGNAL] =
                    signal.clone();
            }
            for (snapshot_key, partition_key, skip_empty_array) in PARTITION_FIELDS {
                if let Some(entries) =
                    partition_task_entries(ids, snapshots, snapshot_key, skip_empty_array)
                {
                    partition[partition_key] = Value::Object(entries);
                }
            }
            partition
        })
        .collect()
}

/// Collect per-task snapshot field `key` into a partition map, skipping tasks
/// that omit it (and empty arrays when `skip_empty_array` is true).
fn partition_task_entries(
    ids: &[String],
    snapshots: &[Value],
    key: &str,
    skip_empty_array: bool,
) -> Option<Map<String, Value>> {
    let entries = ids
        .iter()
        .filter_map(|id| {
            snapshots
                .iter()
                .find(|snapshot| snapshot["task_id"].as_str() == Some(id.as_str()))
                .and_then(|snapshot| snapshot.get(key))
                .filter(|value| {
                    !skip_empty_array || value.as_array().is_some_and(|items| !items.is_empty())
                })
                .map(|value| (id.clone(), value.clone()))
        })
        .collect::<Map<_, _>>();
    (!entries.is_empty()).then_some(entries)
}
