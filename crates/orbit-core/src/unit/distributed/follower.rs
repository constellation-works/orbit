//! Submitting a follower's pull drain: `orbit run auto --pull <selector>`
//! [ORB-13625].
//!
//! Everything a pull drain will trust is established here, before a run
//! exists, from facts this host and the owner report — never from the
//! operator's word alone:
//!
//! - this checkout is a **replica**, and the selector names **its** owner
//!   machine and **its** logical workspace;
//! - the owner answers the read-only probe **as that machine**, and would
//!   admit this executor now (binary, protocol schema, ship mode), and this
//!   host can resolve the before-PR reviewer crew the owner's ship contract
//!   captured, when `review.timing` is `before_pr` there.
//!
//! An empty `workflow.required_validation_commands` is not a refusal: its
//! claimed leaves run no required check, as an owner's own delivery does, and
//! `orbit run auto` notes the empty list.
//!
//! The owner's validation gates and the `[pr]` settings it decides, as its
//! probe reports them, are recorded on the drain [ORB-15622]. Claimed leaves
//! validate and open pull requests by the values each claim captures, not this
//! replica's; a replica whose own copy differs is warned at submission and by
//! `orbit doctor` ([`pull_gate_drift`]): untracked per-host config drifts
//! silently, and a leaf of an older owner falls back to it.
//!
//! The resolved destination is persisted on the run, so every iteration, leaf
//! and retry addresses the same owner and workspace. A destination that later
//! stops answering is reported by the drain, never replaced by a local store.
//!
//! So is an operator's `--allow-crew` restriction [ORB-14174], by canonical
//! registry name after each name is checked against this host's crews: every
//! pass, and a resumed run, declares only those crews to the owner. It narrows
//! the implementation crews a claim may carry; the owner's before-PR reviewer
//! is checked on its own, and no configuration or task crew changes.
//!
//! A drain submitted without a window (`for_seconds` zero) is authorized for
//! exactly one admission pass, which its run state records as consumed before
//! that pass sends a request ([`PullSinglePass`]).
//!
//! [`WorkspacePullRequest`] holds only the settings a pull drain accepts, so
//! the options it refuses are decided beside it for the surfaces that collect
//! them: the CLI's parser declares [`PULL_START_CONFLICT_ARG_IDS`], and the
//! dashboard asks [`PullStartOptionsSupplied::pull_start_refusal`].

use orbit_common::OrbitError;
use orbit_store::contract::PullDestination;
use orbit_types::workflow::{
    DrainAdmissionPass, DrainPassObservation, JobRunTrigger, PullRequestSettings, PullSinglePass,
    ResourceThrottle, ValidationGates,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Instant;

use super::pull_waiting::{OwnerAnswer, PullWaiting};
use super::{ensure_distributed_mutation_available, probe_pull_contract};
use crate::app::review::pull_review_request_refusal;
use crate::app::run::PULL_DRAIN_JOB;
use crate::app::run::PipelineInvokeResult;
use crate::app::run::{
    canonical_allowed_crews, drain_crews_runnable_here, local_pull_request_settings,
    local_validation_gates, record_drain_start_intent, submit_pipeline_run_with_trigger,
    validate_drain_window,
};
use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::engine::crew::ALLOWED_CREWS_INPUT_KEY;

/// The drain run-input key holding the owner's validation gates as its probe
/// reported them at submission, or `null` when an older owner reported none.
const OWNER_GATES_INPUT_KEY: &str = "owner_validation_gates";

/// The drain run-input key holding the owner's `pr.required_fields` as its
/// probe reported them at submission. Absent when an older owner reported none.
const OWNER_PR_REQUIRED_FIELDS_INPUT_KEY: &str = "owner_pr_required_fields";

/// The drain run-input key holding the `[pr]` settings the owner decides, as
/// its probe reported them at submission. Absent when an older owner reported
/// none.
const OWNER_PULL_REQUEST_SETTINGS_INPUT_KEY: &str = "owner_pull_request_settings";

const PASS_FAILURE_THRESHOLD: u32 = 3;

/// The remedy every settings-drift warning carries once: copy the owner's
/// values into this replica's own config.
const CONFIG_COPY_REMEDY: &str = "copy the owner's values into this replica's `.orbit/config.toml`";

/// Every option a pull drain refuses beside `--pull`, in refusal order. A
/// local drain's settings have no meaning on a claim the owner decides.
const PULL_START_CONFLICTS: [PullStartConflict; 10] = [
    PullStartConflict {
        arg_id: "auto_concurrency",
        usage: "--auto-concurrency <MODE>",
        supplied: |options| options.auto_concurrency,
    },
    PullStartConflict {
        arg_id: "complete",
        usage: "--complete",
        supplied: |options| options.complete,
    },
    PullStartConflict {
        arg_id: "approve_proposed",
        usage: "--approve-proposed",
        supplied: |options| options.approve_proposed,
    },
    PullStartConflict {
        arg_id: "auto_fix",
        usage: "--auto-fix",
        supplied: |options| options.auto_fix,
    },
    PullStartConflict {
        arg_id: "strict_worker_containment",
        usage: "--strict-worker-containment",
        supplied: |options| options.strict_worker_containment,
    },
    PullStartConflict {
        arg_id: "low_complexity_crews",
        usage: "--low-complexity-crews [<CREW>...]",
        supplied: |options| options.low_complexity_crews,
    },
    PullStartConflict {
        arg_id: "medium_complexity_crews",
        usage: "--medium-complexity-crews [<CREW>...]",
        supplied: |options| options.medium_complexity_crews,
    },
    PullStartConflict {
        arg_id: "hard_complexity_crews",
        usage: "--hard-complexity-crews [<CREW>...]",
        supplied: |options| options.hard_complexity_crews,
    },
    PullStartConflict {
        arg_id: "xhard_complexity_crews",
        usage: "--xhard-complexity-crews [<CREW>...]",
        supplied: |options| options.xhard_complexity_crews,
    },
    PullStartConflict {
        arg_id: "claim_token",
        usage: "--claim-token <CLAIM_TOKEN>",
        supplied: |options| options.claim_token,
    },
];

/// The argument ids of every option refused beside `--pull`, for a parser to
/// declare, so its syntactic refusal comes before any owner lookup.
pub const PULL_START_CONFLICT_ARG_IDS: [&str; PULL_START_CONFLICTS.len()] = {
    let mut ids = [""; PULL_START_CONFLICTS.len()];
    let mut index = 0;
    while index < ids.len() {
        ids[index] = PULL_START_CONFLICTS[index].arg_id;
        index += 1;
    }
    ids
};

/// The argument id `--host` requires: it names the owner of a `--pull` and
/// means nothing without one.
pub const PULL_START_HOST_REQUIRES_ARG_ID: &str = "pull";

/// `--pull` as the CLI's parser prints it, for a surface repeating its words.
const PULL_ARG_USAGE: &str = "--pull <SELECTOR>";

/// Owner settings reported by the probe at drain submission so drift checks
/// can compare this replica's copy against the owner's.
pub(crate) struct OwnerProbeSettings {
    pub(crate) validation_gates: Option<ValidationGates>,
    pub(crate) pr_required_fields: Option<Vec<String>>,
    pub(crate) pull_request_settings: Option<PullRequestSettings>,
}

/// Operator inputs for one follower drain.
#[derive(Debug, Clone, Default)]
pub struct WorkspacePullRequest<'a> {
    /// Host-qualified owner selector, copied from federated discovery.
    pub selector: &'a str,
    /// The admission window. `None` or zero is one admission pass.
    pub for_seconds: Option<u64>,
    pub max_active_leaf_runs: Option<u32>,
    /// Crews this window may run claimed work as (`--allow-crew`). Empty
    /// means every crew the window can run.
    pub allowed_crews: &'a [String],
    pub actor: Option<&'a str>,
}

/// One start option that cannot sit beside `--pull`: its CLI argument id, its
/// usage as the CLI's parser prints it, and whether a start supplied it.
struct PullStartConflict {
    arg_id: &'static str,
    usage: &'static str,
    supplied: fn(&PullStartOptionsSupplied) -> bool,
}

/// Which options a start supplied. Presence is what counts: a supplied empty
/// crew pool or claim token is supplied, and a flag left at its default is not.
#[derive(Debug, Clone, Copy, Default)]
pub struct PullStartOptionsSupplied {
    pub pull: bool,
    pub host: bool,
    pub auto_concurrency: bool,
    pub complete: bool,
    pub approve_proposed: bool,
    pub auto_fix: bool,
    pub strict_worker_containment: bool,
    pub low_complexity_crews: bool,
    pub medium_complexity_crews: bool,
    pub hard_complexity_crews: bool,
    pub xhard_complexity_crews: bool,
    pub claim_token: bool,
    pub review: bool,
}

impl PullStartOptionsSupplied {
    /// Why these options cannot start, in the words of `orbit run auto`, for a
    /// surface with no argument parser. It decides from the input alone, so a
    /// caller checks it before any owner lookup.
    pub fn pull_start_refusal(&self) -> Option<String> {
        if !self.pull {
            return self.host.then(|| {
                format!("the following required arguments were not provided: {PULL_ARG_USAGE}")
            });
        }
        if let Some(conflict) = PULL_START_CONFLICTS
            .iter()
            .find(|conflict| (conflict.supplied)(self))
        {
            return Some(format!(
                "the argument '{PULL_ARG_USAGE}' cannot be used with '{}'",
                conflict.usage
            ));
        }
        pull_start_review_refusal(self.review).map(ToOwned::to_owned)
    }
}

/// What one pull pass records about itself: any resource throttle, why it
/// requested no new claim, its error and code, the owner's answer, and the
/// pass observation to count.
pub(crate) struct PullPassRecord<'a> {
    pub(crate) resource_throttle: Option<ResourceThrottle>,
    pub(crate) admission_refusal: Option<&'a str>,
    pub(crate) error: Option<&'a str>,
    pub(crate) error_code: Option<&'a str>,
    pub(crate) owner_answer: OwnerAnswer<'a>,
    pub(crate) observation: Option<DrainPassObservation>,
}

/// Persist pass health atomically with the existing admission observation.
/// Degradation latches for the window, so a successful settlement-only pass
/// cannot hide the failure that stopped admissions.
///
/// `owner_answer` is what the owner said to the requests this pass sent
/// [ORB-14475]. An idle receipt's diagnostics replace the recorded
/// backlog. Any other pass — throttled, held, breaker open, owner
/// unreachable, or every request claimed — keeps the diagnostics it already
/// has, with the time the owner gave them, rather than reading as an empty
/// backlog.
///
/// `admission_refusal` is why this pass requested no new claim [ORB-15637],
/// recorded so `orbit run show` and readiness can say so; it is never
/// carried to a later pass.
///
/// `observation`, when given, counts the pass in the drain's pass
/// counters in the same write, with every reason an idle answer gave for
/// a task it kept off this host.
pub(crate) fn record_pull_pass(
    rt: &Stored,
    run_id: &str,
    pass: PullPassRecord<'_>,
) -> Result<DrainAdmissionPass, OrbitError> {
    let PullPassRecord {
        resource_throttle,
        admission_refusal,
        error,
        error_code,
        owner_answer,
        observation,
    } = pass;
    let mut recorded = None;
    let answer = match owner_answer {
        OwnerAnswer::Idle(receipt) => Some(PullWaiting::of(receipt)),
        OwnerAnswer::None | OwnerAnswer::Claimed => None,
    };
    rt.stores()
        .jobs()
        .update_run_state(run_id, &mut |_, state| {
            let previous = state.pull_drain.drain_last_pass.as_ref();
            let now = chrono::Utc::now();
            let was_degraded = previous.is_some_and(|pass| pass.degraded);
            let previous_count = previous.map_or(0, |pass| pass.consecutive_pass_failures);
            let consecutive_pass_failures = if error.is_some() {
                previous_count.saturating_add(1)
            } else if was_degraded {
                previous_count
            } else {
                0
            };
            let carried = previous.filter(|_| answer.is_none());
            let waiting = answer.clone().unwrap_or_else(|| PullWaiting {
                queued: carried.map_or(0, |pass| pass.queued),
                deferred: carried.map_or_else(Vec::new, |pass| pass.deferred.clone()),
                deferred_total: carried.map_or(0, |pass| pass.deferred_total),
                excluded: carried.map_or_else(Vec::new, |pass| pass.excluded.clone()),
                excluded_total: carried.map_or(0, |pass| pass.excluded_total),
                by_reason: carried
                    .map_or_else(BTreeMap::new, |pass| pass.waiting_by_reason.clone()),
            });
            let consecutive_idle_passes = match (&answer, owner_answer) {
                (Some(answer), _) if answer.kept_off() > 0 => previous
                    .map_or(0, |pass| pass.consecutive_idle_passes)
                    .saturating_add(1),
                (Some(_), _) | (None, OwnerAnswer::Claimed) => 0,
                (None, _) => carried.map_or(0, |pass| pass.consecutive_idle_passes),
            };
            let pass = DrainAdmissionPass {
                capacity: None,
                last_pass_error_code: error_code.map(ToOwned::to_owned).or_else(|| {
                    was_degraded
                        .then(|| previous.and_then(|pass| pass.last_pass_error_code.clone()))
                        .flatten()
                }),
                recorded_at: now,
                queued: waiting.queued,
                deferred: waiting.deferred,
                deferred_total: waiting.deferred_total,
                excluded: waiting.excluded,
                excluded_total: waiting.excluded_total,
                waiting_recorded_at: if answer.is_some() {
                    Some(now)
                } else {
                    carried.and_then(|pass| pass.waiting_recorded_at)
                },
                waiting_by_reason: waiting.by_reason,
                consecutive_idle_passes,
                resource_throttle: resource_throttle.clone(),
                task_pilot_warning: None,
                admission_refusal: admission_refusal.map(ToOwned::to_owned),
                last_pass_error: error.map(ToOwned::to_owned).or_else(|| {
                    was_degraded
                        .then(|| previous.and_then(|pass| pass.last_pass_error.clone()))
                        .flatten()
                }),
                consecutive_pass_failures,
                degraded: was_degraded
                    || error_code == Some("protocol_skew")
                    || consecutive_pass_failures >= PASS_FAILURE_THRESHOLD,
                admission_forecast: None,
            };
            if let Some(observation) = &observation {
                let mut observation = observation.clone();
                if let Some(answer) = &answer {
                    observation
                        .waiting_reasons
                        .extend(answer.by_reason.keys().cloned());
                }
                state.pull_drain.count_admission_pass(&observation, now);
            }
            state.pull_drain.drain_last_pass = Some(pass.clone());
            recorded = Some(pass);
            Ok(())
        })?;
    recorded.ok_or_else(|| OrbitError::Store("pull drain pass was not recorded".into()))
}

/// Take the single admission pass of a drain submitted without a window
/// [ORB-14174]: `true` exactly once per run lineage, recorded before the
/// caller requests anything. A stop or graceful cancel already recorded
/// takes it away, in the same transaction that would consume it, so
/// neither can race the pass open. A state that cannot be read or written
/// is an error: the caller must not admit without the record. Retry runs
/// are never fresh authorizations, including legacy zero-window runs
/// whose checkpoint predates `pull_single_pass`.
pub(crate) fn take_pull_single_pass(rt: &Stored, run_id: &str) -> Result<bool, OrbitError> {
    // Resume and replay links are immutable run metadata. Check them
    // before the state transaction so a legacy checkpoint with no marker
    // cannot be mistaken for a newly submitted zero-window drain.
    let retry_run = rt
        .stores()
        .jobs()
        .get_job_run(run_id)?
        .is_some_and(|run| run.retry_source_run_id.is_some());
    let mut taken = false;
    let update = rt
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |_, state| {
            taken = !retry_run
                && state.pull_drain.pull_single_pass.is_none()
                && state.pull_drain.drain_admissions_stop.is_none()
                && state.pull_drain.drain_cancel.is_none();
            if taken {
                state.pull_drain.pull_single_pass = Some(PullSinglePass {
                    consumed_at: chrono::Utc::now(),
                });
            }
            Ok(())
        })?;
    if update != orbit_types::workflow::RunStateUpdate::Updated {
        return Err(OrbitError::Store(format!(
            "pull drain {run_id} has no run state to record its single admission pass in"
        )));
    }
    Ok(taken)
}

/// Verify this replica against its owner and submit its pull drain.
/// Windows over 24 hours are refused before contacting the owner.
pub fn submit_workspace_pull_run(
    rt: &Run,
    request: WorkspacePullRequest<'_>,
    trigger: JobRunTrigger,
) -> Result<PipelineInvokeResult, OrbitError> {
    ensure_distributed_mutation_available("orbit.workflow.auto --pull")?;
    // Operator input that needs no owner is checked before the probe, so a
    // typo costs no network round trip.
    validate_drain_window(request.for_seconds)?;
    if request.max_active_leaf_runs == Some(0) {
        return Err(OrbitError::InvalidInput(
            "--concurrency must be at least 1".into(),
        ));
    }
    // Unknown or blank names fail here, before the probe and before any
    // run exists; canonical names are what every pass reads back.
    let allowed_crews = drain_crews_runnable_here(
        rt,
        canonical_allowed_crews(rt.host(), request.allowed_crews)?,
    )?;
    // A host that would refuse every leaf claims nothing: no run exists yet.
    super::entry::preflight_git_protection(rt.stored())?;
    let (destination, owner_settings) = resolve_pull_destination(rt, request.selector, None)?;
    let mut input = json!({
        "for_seconds": request.for_seconds.unwrap_or(0),
        "destination": serde_json::to_value(&destination)
            .map_err(|error| OrbitError::Store(error.to_string()))?,
        OWNER_GATES_INPUT_KEY: owner_settings.validation_gates,
    });
    if let Some(fields) = owner_settings.pr_required_fields {
        input[OWNER_PR_REQUIRED_FIELDS_INPUT_KEY] = json!(fields);
    }
    if let Some(settings) = owner_settings.pull_request_settings {
        input[OWNER_PULL_REQUEST_SETTINGS_INPUT_KEY] = json!(settings);
    }
    if let Some(ceiling) = request.max_active_leaf_runs {
        input["max_active_leaf_runs"] = json!(ceiling);
    }
    if !allowed_crews.is_empty() {
        input[ALLOWED_CREWS_INPUT_KEY] = json!(allowed_crews);
    }
    let drift = gate_drift(rt.base(), Some(&input));
    let start_trigger = trigger.kind;
    let submitted =
        submit_pipeline_run_with_trigger(rt, PULL_DRAIN_JOB, input, None, request.actor, trigger)?;
    // [ORB-25965] A hand start of a pull drain lifts this replica's pause.
    record_drain_start_intent(rt.stored(), start_trigger);
    if let Some(drift) = drift {
        tracing::warn!("pull drain {}: {drift}", submitted.run_id);
    }
    Ok(submitted)
}

/// Why this checkout cannot start a pull drain at all, before any owner is
/// contacted: an owner checkout drains with plain `orbit run auto`. `None`
/// on a replica. Surfaces that offer `--pull` show it before submission.
pub fn pull_drain_checkout_refusal(rt: &Base) -> Option<OrbitError> {
    (!rt.role().is_replica()).then(pull_on_owner_refusal)
}

/// [ORB-15622] How this replica's `workflow.required_validation_commands`,
/// `review.baseline_commands` and owner-decided `pr.*` values differ from the
/// owner's, as the pull drain `run_id` recorded them from the owner's probe
/// at submission. `None` when they match, or when the drain predates the
/// record. `orbit run auto --pull` and `orbit doctor` report it as a warning.
pub fn pull_gate_drift(rt: &Stored, run_id: &str) -> Result<Option<String>, OrbitError> {
    Ok(rt
        .stores()
        .jobs()
        .get_job_run(run_id)?
        .and_then(|run| gate_drift(rt.base(), run.input.as_ref())))
}

fn gate_drift(rt: &Base, input: Option<&Value>) -> Option<String> {
    let input = input?;
    let mut gate_diffs = Vec::new();
    if let Some(recorded) = input.get(OWNER_GATES_INPUT_KEY) {
        match recorded {
            Value::Null => {
                return Some(format!(
                    "the owner reported no validation gates (an older build), so claimed leaves \
                         it admits validate against this replica's \
                         `workflow.required_validation_commands` and `review.baseline_commands`, \
                         which may differ from the owner's; upgrade the owner, or {CONFIG_COPY_REMEDY}"
                ));
            }
            value => {
                if let Ok(owner) = serde_json::from_value::<ValidationGates>(value.clone()) {
                    gate_diffs = local_validation_gates(rt).drift_from(&owner);
                }
            }
        }
    }
    let mut parts = Vec::new();
    if !gate_diffs.is_empty() {
        parts.push(format!(
            "this replica's validation gates differ from the owner's: {}. Claimed leaves \
                 validate against the owner's gates each claim captures, but this copy is what \
                 a leaf of an older owner falls back to; {CONFIG_COPY_REMEDY}",
            gate_diffs.join("; ")
        ));
    }
    // The validation-gate part already carries the copy remedy, so the
    // pull-request part carries it only when no gate part did.
    parts.extend(pull_request_drift(rt, input, gate_diffs.is_empty()));
    (!parts.is_empty()).then(|| parts.join(". Also, "))
}

/// How this replica's own `[pr]` settings differ from the ones the owner
/// decides. An owner that reports only its required fields captures none of
/// the settings, so its leaves still read this replica's list. `include_remedy`
/// carries the shared copy remedy when no validation-gate part already did.
fn pull_request_drift(rt: &Base, input: &Value, include_remedy: bool) -> Option<String> {
    if let Some(owner) = input
        .get(OWNER_PULL_REQUEST_SETTINGS_INPUT_KEY)
        .and_then(|value| serde_json::from_value::<PullRequestSettings>(value.clone()).ok())
    {
        let diffs = local_pull_request_settings(rt).drift_from(&owner);
        return (!diffs.is_empty()).then(|| {
            let mut warning = format!(
                "this replica's pull request settings differ from the owner's: {}. Claimed \
                     leaves open their pull requests with the owner's values, so these values \
                     apply only to a leaf of an older owner",
                diffs.join("; ")
            );
            if include_remedy {
                warning.push_str(&format!("; {CONFIG_COPY_REMEDY}"));
            }
            warning
        });
    }
    let owner = input
        .get(OWNER_PR_REQUIRED_FIELDS_INPUT_KEY)
        .and_then(|value| serde_json::from_value::<Vec<String>>(value.clone()).ok())?;
    let diff = pr_required_fields_drift(
        &crate::runtime::pr_config(rt).conventions.required_fields,
        &owner,
    )?;
    Some(format!(
        "this replica's settings differ from the owner's: {diff}. Leaves this older owner \
             admits read `pr.required_fields` from this replica's `.orbit/config.toml`, not from \
             the claim; copy the owner's value there, or upgrade the owner"
    ))
}

fn pr_required_fields_drift(local: &[String], owner: &[String]) -> Option<String> {
    let local_trimmed: Vec<_> = local.iter().map(|field| field.trim()).collect();
    let owner_trimmed: Vec<_> = owner.iter().map(|field| field.trim()).collect();
    (local_trimmed != owner_trimmed).then(|| {
        format!(
            "`pr.required_fields` is {} here but {} on the owner",
            format_setting_list(&local_trimmed),
            format_setting_list(&owner_trimmed)
        )
    })
}

fn format_setting_list(values: &[&str]) -> String {
    if values.is_empty() {
        return "[]".to_string();
    }
    format!(
        "[{}]",
        values
            .iter()
            .map(|value| format!("`{value}`"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// The owner this replica pulls from, checked against the replica's own
/// registration and the owner's live answer, with the validation gates and
/// `[pr]` settings that answer reported (`None` from an older owner).
/// Submits nothing; the replica readiness report calls it with a deadline for
/// its `owner-probe` row.
pub(crate) fn resolve_pull_destination(
    rt: &Run,
    selector: &str,
    deadline: Option<Instant>,
) -> Result<(PullDestination, OwnerProbeSettings), OrbitError> {
    let selector = selector.trim();
    let owner_machine = rt
        .base()
        .role()
        .replica_owner()
        .ok_or_else(pull_on_owner_refusal)?;
    let (selector_machine, selector_workspace) = selector.split_once('/').ok_or_else(|| {
        OrbitError::UnknownSelector(format!(
            "'{selector}' is not a host-qualified selector; copy `selector` from federated \
                 orbit.workspace.list"
        ))
    })?;
    if selector_machine != owner_machine {
        return Err(OrbitError::InvalidInput(format!(
            "selector names machine '{selector_machine}', but this replica's owner is \
                 '{owner_machine}'"
        )));
    }
    let logical = rt
        .base()
        .workspace_runtime_binding()
        .map(|binding| binding.logical_workspace_id.as_str())
        .ok_or_else(|| {
            OrbitError::InvalidInput("this checkout is not a registered workspace".into())
        })?;
    if selector_workspace != logical {
        return Err(OrbitError::InvalidInput(format!(
            "selector names workspace '{selector_workspace}', but this replica is registered \
                 as '{logical}'"
        )));
    }
    let execution_machine = rt
        .stored()
        .automation_machine_identity()
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "this host has no registered machine identity; run `orbit init` first".into(),
            )
        })?
        .to_string();
    let transport = rt.drain_owner_transport().ok_or_else(|| {
        OrbitError::InvalidInput(
            "this runtime has no federated owner route; register the owner with \
                 `orbit host add <ssh-target>`"
                .into(),
        )
    })?;
    let report = probe_pull_contract(
        transport.as_ref(),
        selector,
        super::contract::local_review_before_pr(rt.base()),
        deadline,
    )
    .map_err(|error| match error {
        // The selector parsed and names this replica's own owner, so
        // the only thing missing is a route to that machine.
        OrbitError::UnknownSelector(token) => OrbitError::UnknownSelector(format!(
            "{token}: this host has no route to owner machine '{owner_machine}'; \
                     register it with `orbit host add <ssh-target>` and check the \
                     selector against federated orbit.workspace.list"
        )),
        other => other,
    })?;
    let answered_as = report.get("owner_machine_id").and_then(Value::as_str);
    if answered_as != Some(owner_machine) {
        return Err(OrbitError::InvalidInput(format!(
            "the owner answered as {answered_as:?}, not this replica's owner '{owner_machine}'"
        )));
    }
    if report.get("admits").and_then(Value::as_bool) != Some(true) {
        let diagnostics = report
            .get("diagnostics")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        return Err(OrbitError::CapabilityRefused(format!(
            "the owner would refuse this executor ({}): {diagnostics}",
            report
                .get("refusal")
                .and_then(Value::as_str)
                .unwrap_or("refused")
        )));
    }
    // The probe already judged the owner side; the reviewer crew it
    // captured must also run here [ORB-13908].
    if let Some(ship) = report
        .get("ship")
        .cloned()
        .and_then(|ship| serde_json::from_value(ship).ok())
        && let Some(refusal) = super::contract::claimed_review_refusal(rt.host(), &ship)
    {
        return Err(OrbitError::CapabilityRefused(format!(
            "this executor cannot run the owner's before-PR review: {refusal}"
        )));
    }
    let owner_workspace_id = report
        .get("workspace_id")
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| OrbitError::Store("owner probe reported no workspace id".into()))?
        .to_string();
    let validation_gates = report
        .get("validation_gates")
        .cloned()
        .and_then(|gates| serde_json::from_value(gates).ok());
    let pr_required_fields = report
        .get("pr_required_fields")
        .cloned()
        .and_then(|fields| serde_json::from_value(fields).ok());
    let pull_request_settings = report
        .get("pull_request_settings")
        .cloned()
        .and_then(|settings| serde_json::from_value(settings).ok());
    Ok((
        PullDestination {
            owner_machine_id: owner_machine.to_string(),
            owner_workspace_id,
            selector: selector.to_string(),
            execution_machine_id: execution_machine,
        },
        OwnerProbeSettings {
            validation_gates,
            pr_required_fields,
            pull_request_settings,
        },
    ))
}

/// Why a pull drain refuses a review request, when one was made. The CLI asks
/// this after its owner preflight, once its parser has refused the conflicts.
pub fn pull_start_review_refusal(review_requested: bool) -> Option<&'static str> {
    review_requested.then(pull_review_request_refusal)
}

fn pull_on_owner_refusal() -> OrbitError {
    OrbitError::CapabilityRefused(
        "`--pull` runs on a replica checkout; this checkout is its workspace's owner, whose \
         drain is plain `orbit run auto`"
            .into(),
    )
}
