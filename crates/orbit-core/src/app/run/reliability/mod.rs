//! Pipeline-reliability reads over durable run state [ORB-10588].
//!
//! Answers two operator questions that were previously only reachable by
//! opening SQLite by hand: how often job runs fail, and how often the recovery
//! path fires.
//!
//! # Inputs
//!
//! Everything here derives from persisted `job_runs` and `invocations` rows.
//! No agent-loop output, no token field, and no cost field is read — see
//! [`orbit_store::contract::JobRunOutcomeFact`] and
//! [`orbit_store::contract::ActivityInvocationCount`] for the projected column sets.
//!
//! # Outcome classification
//!
//! `job_runs.state` is not two-valued, so a "failure rate" has to say which
//! states it counts. [`RunOutcome`] partitions the [`JobRunState`] variants:
//!
//! | outcome | states | in failure-rate denominator |
//! |---|---|---|
//! | [`RunOutcome::Succeeded`] | `success` | yes |
//! | [`RunOutcome::Failed`] | `failed`, `timeout`, `interrupted` | yes |
//! | [`RunOutcome::UpgradePaused`] | `interrupted` under `upgrade_quiesce` | no |
//! | [`RunOutcome::Cancelled`] | `cancelled` | no |
//! | [`RunOutcome::Skipped`] | `skipped` | no |
//! | [`RunOutcome::Held`] | `held` | no |
//! | [`RunOutcome::InFlight`] | `pending`, `running`, `retrying` | no |
//! | [`RunOutcome::Unknown`] | any state this build cannot parse | no |
//!
//! `timeout` and `interrupted` count as failures: both are runs the pipeline
//! intended to finish and did not. `interrupted` specifically means the owning
//! process died without finalizing, which is a reliability event even though
//! the run's checkpoints can seed a resumed follow-up. `cancelled` is a
//! deliberate operator action, so counting it as a failure would make manual
//! intervention look like breakage. `skipped` never ran.
//!
//! An `interrupted` run whose recorded error code is `upgrade_quiesce` is a
//! designed pause, not a lost owner: an Orbit upgrade stopped it at a step
//! boundary and the clock resumes it, so it counts as
//! [`OutcomeCounts::upgrade_paused`]. The state alone cannot say so, so
//! [`RunOutcome::classify`] still reads such a run as failed and the fold in `rule`
//! separates it.
//!
//! A run the host manager stopped — a terminating signal whose recorded
//! sender command is `systemd`, with no recorded memory or task-limit breach —
//! is `held` under `operator_stopped`. That state is [`RunOutcome::Held`],
//! outside the failure rate. A supervisor that finalizes a running worker's
//! non-signal crash marks it `failed` without `worker_terminated`; stale-owner
//! reconciliation that finalizes the dead worker first marks it `interrupted`
//! with that code. Both count as failures. An unknown or unreadable sender or
//! a signal from another command also remains a failure. Reconciliation only
//! applies the host-manager hold when the exit row is recorded before it
//! finalizes or, with no exit row at all, when the worker's own stop evidence
//! (bound to its run, pid and start identity) passes every check; later
//! sender evidence does not rewrite an interruption.
//!
//! Because six of the eight outcomes sit outside the denominator, and a
//! wrapper that failed only because its child failed is rolled out of
//! `failed` into [`OutcomeCounts::cascaded`], `succeeded + failed` does
//! **not** equal the run count in general. Callers render
//! [`OutcomeCounts::settled`] as the `n` and report the excluded and cascaded
//! buckets separately; [`OutcomeCounts::total`] is kept so the gap is visible
//! rather than implied away. `total = settled + excluded + cascaded`.
//!
//! # Wrapper echoes
//!
//! A failed, timed-out, or interrupted run whose pipeline state records a
//! `root_cause.leaf_run_id` failed in `pipeline_success_guard` because that
//! leaf failed. Those runs are one delivery. The failure count is the number
//! of distinct leaves; a run with no recorded root cause is its own leaf.
//! The representative of a leaf is that run when it is in the window, and
//! otherwise the latest echo, so a leaf that settled on another host still
//! counts once. Every other echo is [`OutcomeCounts::cascaded`] and sits
//! outside both the numerator and the denominator. The same fold feeds the
//! by-job rows, the over-time series, and, by summing those already-folded
//! workspace counts, the fleet totals. A delivery paused by an upgrade folds
//! the same way, with its representative in [`OutcomeCounts::upgrade_paused`].
//!
//! # Recovery attribution
//!
//! Which activity performs recovery is a property of a workspace's job
//! definitions, never of Orbit, so the recovery activity set is discovered by
//! walking the job catalog ([`JobV2::activity_roles`]) at query time. An
//! activity that a catalog uses in both roles is reported as ambiguous and
//! excluded from the numerator, since its invocations cannot be attributed
//! structurally.
//!
//! # Layout
//!
//! The reads are flows over `rt: &OrbitRuntime` in this module. The pure
//! classification and aggregation live in `rule`, callable without a runtime.
//!
//! [`JobRunState`]: orbit_types::workflow::JobRunState
//! [`JobV2::activity_roles`]: orbit_types::workflow::JobV2::activity_roles

mod rule;

use orbit_common::OrbitError;
use orbit_store::contract::JobRunOutcomeFact;
use serde::Serialize;

use super::JobDefinitionReads;
use crate::runtime::OrbitRuntime;
use crate::runtime::Stored;
use crate::runtime::upgrade_handover::UPGRADE_QUIESCE_ERROR_CODE;
use rule::{FailureEchoes, RunOutcome, aggregate_job_runs, aggregate_recovery};

pub use rule::{
    ActivityCount, ActivityRole, BucketGranularity, BucketOutcomeRow, JobOutcomeRow,
    JobRunReliability, MIN_CONFIDENT_SAMPLE, OutcomeCounts, Rate, RecoveryReliability,
    ReliabilityWindow,
};

/// Row cap for the per-run fact read backing the failure rate. The read
/// fetches one row past the cap; [`JobRunReliability::truncated`] is set
/// only when matching rows beyond the cap were omitted, so a result of
/// exactly this many rows is complete. The cap is never applied silently.
const MAX_JOB_RUN_FACTS: usize = 200_000;

/// Both reliability readings for one workspace, plus the window they share.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuntimeReliability {
    pub window: ReliabilityWindow,
    pub job_runs: JobRunReliability,
    pub recovery: RecoveryReliability,
}

/// Microsecond laps for the per-workspace phase breakdown logged at debug.
struct PhaseClock(std::time::Instant);

impl PhaseClock {
    fn start() -> Self {
        Self(std::time::Instant::now())
    }

    fn lap(&mut self) -> u128 {
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(self.0).as_micros();
        self.0 = now;
        elapsed
    }
}

/// Computes job-run failure rate and recovery engagement for this
/// workspace over `window`, entirely from persisted store rows.
#[cfg(feature = "test-support")]
pub fn pipeline_reliability(
    rt: &OrbitRuntime,
    window: &ReliabilityWindow,
) -> Result<RuntimeReliability, OrbitError> {
    pipeline_reliability_sharing_reads(rt, window, &JobDefinitionReads::default())
}

/// The reliability read for one workspace of a fleet read.
///
/// The request shares `definition_reads` for its initial definition
/// snapshot, so shared definition files are listed and read once for that
/// snapshot. A matching warm role memo reuses parsed roles. On a cold or
/// invalidated memo miss, this workspace's catalog is loaded and parsed
/// independently. When the initial snapshot is readable and parsing
/// returns no diagnostics, a fresh definition snapshot is read after
/// parsing to verify the inputs did not change before memoizing. Catalogs
/// with diagnostics are not memoized, so their per-workspace parsing
/// repeats on later requests.
pub fn pipeline_reliability_sharing_reads(
    rt: &OrbitRuntime,
    window: &ReliabilityWindow,
    definition_reads: &JobDefinitionReads,
) -> Result<RuntimeReliability, OrbitError> {
    if window.since >= window.until {
        return Err(OrbitError::InvalidInput(
            "reliability window `since` must be earlier than `until`".to_string(),
        ));
    }
    // The partition `job_runs` and `invocations` are recorded under.
    let workspace_id = rt.stores().jobs().workspace_id().to_string();
    let store = rt.sqlite_store()?;
    let mut phase = PhaseClock::start();

    let facts = store.read()?.reliability().list_job_run_outcome_facts(
        &workspace_id,
        window.since,
        window.until,
        MAX_JOB_RUN_FACTS,
    )?;
    let facts_us = phase.lap();
    let echoes = failure_echoes(rt.stored(), &facts.facts)?;
    let echoes_us = phase.lap();
    let job_runs = aggregate_job_runs(&facts.facts, window, facts.truncated, &echoes);

    let counts = store.read()?.reliability().count_invocations_by_activity(
        &workspace_id,
        window.since,
        window.until,
    )?;
    let invocations_us = phase.lap();
    let roles = super::job_activity_roles(rt, definition_reads)?;
    let roles_us = phase.lap();
    // Distinct counts do not sum across activities.
    let recovery_ids = roles.recovery_only().into_iter().collect::<Vec<_>>();
    let coverage = store.read()?.reliability().count_invocation_job_runs(
        &workspace_id,
        window.since,
        window.until,
        &recovery_ids,
    )?;
    let coverage_us = phase.lap();
    let recovery = aggregate_recovery(&counts, &roles, coverage);
    tracing::debug!(
        workspace = %workspace_id,
        facts = facts.facts.len(),
        echoed = echoes.leaves.len(),
        activities = counts.len(),
        facts_us,
        echoes_us,
        invocations_us,
        roles_us,
        coverage_us,
        "pipeline reliability phases"
    );

    Ok(RuntimeReliability {
        window: window.clone(),
        job_runs,
        recovery,
    })
}

/// The leaf each failed run that recorded a root cause echoes.
///
/// One batch read of the failed ids only. Runs that failed on their own,
/// and runs whose stored state is missing or unreadable, are absent: they
/// stay their own leaf.
fn failure_echoes(rt: &Stored, facts: &[JobRunOutcomeFact]) -> Result<FailureEchoes, OrbitError> {
    let failed_ids = facts
        .iter()
        .filter(|fact| RunOutcome::classify(&fact.state) == RunOutcome::Failed)
        .map(|fact| fact.run_id.clone())
        .collect::<Vec<_>>();
    if failed_ids.is_empty() {
        return Ok(FailureEchoes::default());
    }
    let mut echoes = FailureEchoes::default();
    for (run_id, state) in super::read_run_states(rt, &failed_ids)? {
        let Some(cause) = state.and_then(|state| state.root_cause) else {
            continue;
        };
        if cause.leaf_run_id.is_empty() || cause.leaf_run_id == run_id {
            continue;
        }
        if cause.code.as_deref() == Some(UPGRADE_QUIESCE_ERROR_CODE) {
            echoes.upgrade_paused.insert(run_id.clone());
        }
        echoes.leaves.insert(run_id, cause.leaf_run_id);
    }
    Ok(echoes)
}
