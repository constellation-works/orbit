//! Bounded continuation of an implementer that declared its authorized work
//! unfinished [ORB-21837].
//!
//! An activity that declares `incomplete_continuation` may get a fresh
//! provider invocation in the same worktree when its invocation ended with
//! the typed `implementation_incomplete` signal (see
//! `orbit_agent::IncompleteContinuationRequest`) and nothing else failed.
//! Each continuation re-runs the ordinary per-invocation dispatch: the same
//! crew, tool grant, sandbox, worktree boundary and task authority. Its wall
//! clock is the unspent part of the activity's budget, never more. Orbit
//! commits nothing here, and the step succeeds only when a continuation
//! itself completes; a refused or exhausted continuation returns the latest
//! declared failure with the original one attached, and the worktree keeps
//! the candidate.
//!
//! `max_rounds` bounds rounds that make no progress. A round that left
//! strictly fewer `remaining_work` items than the request before it, or added
//! or modified a task artifact since the prior round, earns a further round,
//! up to [`PROGRESS_ROUND_CEILING`] rounds in all when `max_rounds` is
//! smaller; a policy of six or more stops at its own `max_rounds` as
//! `rounds_exhausted` even while the chain keeps progressing.

mod clock;

use orbit_common::OrbitError;
use orbit_types::identity::sha256_hex;
use orbit_types::task::TaskArtifact;
use orbit_types::workflow::activity_job::{AgentLoopSpec, IncompleteContinuationPolicy};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::dispatch::{CliDispatchContext, dispatch_cli_invocation};
use super::prepare::{invocation_timeout_seconds, reject_removed_trusted_host_execution};
use super::response_correction;
use crate::activity_job::cli_runner::envelope;
use crate::activity_job::dispatcher::{DispatchError, DispatchOutcome};
use crate::context::{Dispatch, RunLifecycle};

#[cfg(feature = "test-support")]
pub use clock::with_cli_continuation_clock;

/// Orbit-owned step output key carrying the typed request the projection
/// read from the invocation's envelope, or null. Written over any
/// same-named agent result field.
pub(super) const REQUEST_OUTPUT_KEY: &str = "incomplete_continuation_request";

/// Step output key recording what continuation did for this dispatch.
const OUTCOME_OUTPUT_KEY: &str = "incomplete_continuation";

/// Input key a continuation invocation receives.
const CONTINUATION_INPUT_KEY: &str = "implementation_continuation";

/// Most continuation rounds one dispatch may run in total for a chain that
/// keeps progressing: six, or `max_rounds` when it is larger. A larger policy
/// reports the stop at its own bound as `rounds_exhausted`, not `round_ceiling`.
const PROGRESS_ROUND_CEILING: u32 = 6;

/// Why a requested continuation did not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContinuationRefusal {
    RoundsExhausted,
    RoundCeiling,
    WallClockExhausted,
    TaskTerminal,
    TaskUnavailable,
}

impl ContinuationRefusal {
    fn as_str(self) -> &'static str {
        match self {
            Self::RoundsExhausted => "rounds_exhausted",
            Self::RoundCeiling => "round_ceiling",
            Self::WallClockExhausted => "wall_clock_exhausted",
            Self::TaskTerminal => "task_terminal",
            Self::TaskUnavailable => "task_unavailable",
        }
    }
}

/// Where a dispatch stands when it considers one more continuation.
#[derive(Debug, Clone, Copy)]
struct Round {
    /// Continuations already run.
    completed: u32,
    /// The request now asking either left strictly fewer items or added or
    /// modified a task artifact compared with the request before it.
    progressed: bool,
}

/// Compact snapshot of a task's persisted artifacts keyed by path, storing
/// only byte length and SHA-256 digest so progress checks retain no payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ArtifactSnapshot(BTreeMap<String, (usize, String)>);

impl ArtifactSnapshot {
    fn from_artifacts(artifacts: &[TaskArtifact]) -> Self {
        let entries = artifacts
            .iter()
            .map(|artifact| {
                (
                    artifact.path.clone(),
                    (artifact.content.len(), sha256_hex(&artifact.content)),
                )
            })
            .collect();
        Self(entries)
    }

    /// True when at least one artifact path was added or its byte length or
    /// digest changed compared with `previous`.
    fn has_new_or_modified_since(&self, previous: &Self) -> bool {
        self.0
            .iter()
            .any(|(path, meta)| previous.0.get(path) != Some(meta))
    }
}

/// Best-effort snapshot of the task's artifacts for continuation progress.
/// Returns `None` when `input` names no singular task ID or the lookup fails,
/// leaving `task_unavailable` handling to [`admit_continuation`].
fn snapshot_task_artifacts(
    host: &(impl RunLifecycle + ?Sized),
    run_id: &str,
    step_id: &str,
    input: &Value,
) -> Option<ArtifactSnapshot> {
    let task_id = envelope::task_id_from_input(input)?;
    match host.get_task_artifacts(task_id) {
        Ok(artifacts) => Some(ArtifactSnapshot::from_artifacts(&artifacts)),
        Err(error) => {
            let error_class = match error {
                OrbitError::Io(_) => "io",
                OrbitError::NotFound { .. } => "not_found",
                OrbitError::Store(_) | OrbitError::TaskBundleCorrupt { .. } => "store",
                _ => "read_failed",
            };
            tracing::debug!(
                target: "orbit.engine.cli_runner",
                run_id,
                step_id,
                task_id,
                error_class,
                "could not snapshot task artifacts for continuation progress; falling back to remaining_work"
            );
            None
        }
    }
}

/// Run a CLI agent-loop step, continuing a typed unfinished implementation
/// within the activity's own budget when its spec admits that.
pub(crate) fn run_cli_backend_for_step(
    step: CliDispatchContext<'_>,
    wall_clock_bound: Option<u64>,
) -> Result<DispatchOutcome, DispatchError> {
    let CliDispatchContext {
        host,
        spec,
        step_id,
        activity_name,
        run_id,
        audit,
        input,
        ..
    } = step;
    // Resolve workspace policy once. Per-invocation dispatch must keep the
    // reduced spec a continuation/correction supplies instead of refilling it.
    let mut wall_clock_bound = wall_clock_bound.or_else(|| {
        host.run_settings()
            .activity_wall_clock_timeout_seconds(activity_name)
    });
    if let Some(deadline) = host
        .source_repair_admission(run_id)
        .map_err(|error| DispatchError::JobExecution(error.to_string()))?
        .and_then(|admission| admission.resident_repair_deadline())
    {
        let remaining = (deadline - chrono::Utc::now()).num_seconds();
        if remaining < 1 {
            return Err(DispatchError::JobExecution(
                "resident recovery has exhausted its agent slot minutes".into(),
            ));
        }
        wall_clock_bound = Some(
            wall_clock_bound
                .unwrap_or(spec.wall_clock_timeout_seconds)
                .min(remaining as u64),
        );
    }
    let resolved_spec = wall_clock_bound.map(|seconds| {
        let mut resolved = spec.clone();
        resolved.wall_clock_timeout_seconds = seconds;
        resolved
    });
    let spec = resolved_spec.as_ref().unwrap_or(spec);
    let started = if spec.incomplete_continuation.is_some() {
        clock::now()
    } else {
        Instant::now()
    };
    let invoke = |spec: &AgentLoopSpec, input: &Value| {
        dispatch_cli_invocation(CliDispatchContext {
            spec,
            input,
            ..step
        })
    };
    // The superseded invocation's usage is still spent by this step; the
    // executor persists only the trace of the outcome it receives.
    let persist_superseded_trace = |outcome: &DispatchOutcome| {
        if let Some(invocation) = outcome.invocation.as_ref()
            && let Err(error) = host.persist_invocation_trace(run_id, step_id, input, invocation)
        {
            audit.note_telemetry_failure("invocation_trace", Some(step_id), &error);
        }
    };
    let mut outcome = invoke(spec, input)?;
    if spec.incomplete_continuation.is_none() && spec.response_correction.is_none() {
        return Ok(outcome);
    }
    // The budget the first invocation was admitted with. Later invocations
    // spend what it left; build-admission waits never refill it.
    reject_removed_trusted_host_execution(spec, activity_name)?;
    let budget = Duration::from_secs(invocation_timeout_seconds(spec));
    if let Some(policy) = spec.response_correction {
        // Asset load keeps this apart from `incomplete_continuation`: a
        // correction's activity is read-only, so it has no work to continue.
        let correction = response_correction::ResponseCorrectionRun {
            spec,
            input,
            run_id,
            step_id,
            policy,
            started,
            budget,
        };
        return correction.correct_rejected_replies(outcome, invoke, persist_superseded_trace);
    }
    let Some(policy) = spec.incomplete_continuation else {
        return Ok(outcome);
    };
    let remaining_budget =
        || budget.saturating_sub(clock::now().saturating_duration_since(started));

    let mut rounds = 0u32;
    let mut original_message: Option<String> = None;
    let mut refusal = None;
    // How many items the request before the current one left.
    let mut previous_items: Option<usize> = None;
    // Best-effort artifact snapshot taken after the request before the current one.
    let mut previous_artifacts: Option<ArtifactSnapshot> = None;
    while let Some(remaining_work) = continuation_request(&outcome) {
        let current_artifacts = snapshot_task_artifacts(host, run_id, step_id, input);
        let list_shrank = previous_items.is_some_and(|previous| remaining_work.len() < previous);
        let artifacts_changed = previous_artifacts
            .as_ref()
            .zip(current_artifacts.as_ref())
            .is_some_and(|(previous, current)| current.has_new_or_modified_since(previous));
        let progressed = list_shrank || artifacts_changed;
        let remaining = match admit_continuation(
            host,
            run_id,
            step_id,
            input,
            policy,
            Round {
                completed: rounds,
                progressed,
            },
            remaining_budget,
        ) {
            Ok(remaining) => remaining,
            Err(refused) => {
                refusal = Some(refused);
                break;
            }
        };
        previous_items = Some(remaining_work.len());
        previous_artifacts = current_artifacts;
        rounds += 1;
        if original_message.is_none() {
            original_message = Some(
                outcome
                    .message
                    .clone()
                    .unwrap_or_else(|| "implementation declared incomplete".to_string()),
            );
        }
        persist_superseded_trace(&outcome);
        tracing::info!(
            target: "orbit.engine.cli_runner",
            run_id,
            step_id,
            round = rounds,
            max_rounds = policy.max_rounds,
            round_ceiling = round_ceiling(policy),
            remaining_seconds = remaining.as_secs(),
            progressed,
            list_shrank,
            artifacts_changed,
            "continuing an implementation declared incomplete"
        );
        let mut continuation_spec = spec.clone();
        continuation_spec.wall_clock_timeout_seconds = remaining.as_secs();
        let continuation_input = continuation_input(
            input,
            rounds,
            policy.max_rounds,
            remaining,
            &remaining_work,
            original_message.as_deref(),
        );
        outcome = invoke(&continuation_spec, &continuation_input)?;
    }

    let requested = rounds > 0 || refusal.is_some();
    if requested && let Some(output) = outcome.output.as_object_mut() {
        output.insert(
            OUTCOME_OUTPUT_KEY.to_string(),
            json!({
                "rounds": rounds,
                "max_rounds": policy.max_rounds,
                "max_progress_rounds": round_ceiling(policy),
                "refusal": refusal.map(ContinuationRefusal::as_str),
            }),
        );
    }
    if !outcome.success
        && rounds > 0
        && let Some(original) = original_message
    {
        let latest = outcome
            .message
            .take()
            .unwrap_or_else(|| "step completed with success=false".to_string());
        let stop = refusal.map_or_else(String::new, |refusal| {
            format!(" (continuation refused: {})", refusal.as_str())
        });
        outcome.message = Some(format!(
            "{latest}; after {rounds} implementation continuation(s){stop}; original error before continuation: {original}"
        ));
    }
    Ok(outcome)
}

/// The remaining work a failed outcome's typed request names, if any.
fn continuation_request(outcome: &DispatchOutcome) -> Option<Vec<String>> {
    if outcome.success {
        return None;
    }
    outcome
        .output
        .get(REQUEST_OUTPUT_KEY)?
        .get("remaining_work")?
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()
        .filter(|items| !items.is_empty())
}

/// Most rounds a chain that keeps progressing may run: six, or `max_rounds`
/// when it is larger.
fn round_ceiling(policy: IncompleteContinuationPolicy) -> u32 {
    policy.max_rounds.max(PROGRESS_ROUND_CEILING)
}

/// The budget available for a continuation, or the first bound it crosses, in
/// refusal order: `rounds_exhausted` once `completed >= max_rounds` without
/// progress (the first request has no predecessor, so it counts as no
/// progress) or whenever `max_rounds` is at least the ceiling even with
/// progress; then `round_ceiling` once `completed >= ceiling` for a
/// still-progressing chain under a smaller policy; then the wall-clock and
/// task-record bounds.
fn admit_continuation(
    host: &(impl Dispatch + ?Sized),
    run_id: &str,
    step_id: &str,
    input: &Value,
    policy: IncompleteContinuationPolicy,
    round: Round,
    remaining_budget: impl Fn() -> Duration,
) -> Result<Duration, ContinuationRefusal> {
    if round.completed >= policy.max_rounds {
        // Past `max_rounds` only a chain that is making progress goes on.
        if !round.progressed || round_ceiling(policy) <= policy.max_rounds {
            return Err(ContinuationRefusal::RoundsExhausted);
        }
        if round.completed >= round_ceiling(policy) {
            return Err(ContinuationRefusal::RoundCeiling);
        }
    }
    let minimum = Duration::from_secs(policy.min_remaining_seconds.max(1));
    // Reading artifacts and hashing their bytes have already spent time.
    if remaining_budget() < minimum {
        return Err(ContinuationRefusal::WallClockExhausted);
    }
    // The task's live record, not the prompt's snapshot: an operator may
    // have closed or cancelled it while the first invocation ran.
    match host.task_context_for_agent_input(run_id, step_id, input) {
        Ok(Some(task)) if task.get("terminal").and_then(Value::as_bool) == Some(true) => {
            return Err(ContinuationRefusal::TaskTerminal);
        }
        Ok(Some(_)) => {}
        Ok(None) | Err(_) => return Err(ContinuationRefusal::TaskUnavailable),
    }
    // The live task read can also block. Cap the next timeout at what the
    // original invocation budget still has after both reads.
    let remaining = remaining_budget();
    if remaining < minimum {
        return Err(ContinuationRefusal::WallClockExhausted);
    }
    Ok(remaining)
}

fn continuation_input(
    input: &Value,
    round: u32,
    max_rounds: u32,
    remaining: Duration,
    remaining_work: &[String],
    original_message: Option<&str>,
) -> Value {
    let mut input = input.clone();
    if let Some(object) = input.as_object_mut() {
        object.insert(
            CONTINUATION_INPUT_KEY.to_string(),
            json!({
                "round": round,
                "max_rounds": max_rounds,
                "remaining_budget_seconds": remaining.as_secs(),
                "remaining_work": remaining_work,
                "previous_error": original_message,
            }),
        );
    }
    input
}
