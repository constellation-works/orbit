//! Operator and host controls on a run: parked waits, steering snapshots and drain controls.

use chrono::{DateTime, Utc};

use super::PipelineState;
use crate::workflow::{
    CommentLogMark, DrainAdmissionsStop, DrainCancelRequest, DrainWindowExtension, DrainWorkerLimit,
};

impl PipelineState {
    /// The parked continuation, when this run is deliberately parked rather
    /// than held by a live worker.
    pub fn parked_wait(&self) -> Option<&crate::workflow::ParkedWait> {
        self.auto_task
            .as_ref()
            .and_then(|checkpoint| checkpoint.parked.as_ref())
    }

    /// The compare-and-set handle for
    /// [`PullDrainState::drain_worker_limit`](crate::workflow::PullDrainState::drain_worker_limit).
    /// Zero means no operator adjustment has been accepted yet.
    pub fn drain_worker_limit_revision(&self) -> u32 {
        self.pull_drain
            .drain_worker_limit
            .as_ref()
            .map_or(0, |limit| limit.revision)
    }

    /// The ceiling currently in force, given the value the run was submitted
    /// with. An operator adjustment always wins over the submitted input:
    /// it is the more recent statement of the same decision.
    pub fn effective_max_active_leaf_runs(&self, submitted: u32) -> u32 {
        self.pull_drain
            .drain_worker_limit
            .as_ref()
            .map_or(submitted, |limit| limit.max_active_leaf_runs)
    }

    /// The deadline in force for a drain that stamped `stamped`: the later of
    /// the stamp and any operator extension. An extension never shortens.
    pub fn effective_drain_deadline(&self, stamped: DateTime<Utc>) -> DateTime<Utc> {
        self.pull_drain
            .drain_window_extension
            .as_ref()
            .map_or(stamped, |extension| extension.deadline.max(stamped))
    }

    /// Whether this drain has been told to stop offering new work.
    pub fn admissions_stopped(&self) -> bool {
        self.pull_drain.drain_admissions_stop.is_some()
    }

    /// Whether a graceful cancel is waiting for this drain's leaves.
    pub fn drain_cancelling(&self) -> bool {
        self.pull_drain.drain_cancel.is_some()
    }

    /// Record that `step_id` of this run built a task-context prompt for
    /// `task_id` whose newest comment is `newest`. The task's watermark and
    /// the step's snapshot only advance: an older or missing `newest` leaves
    /// each recorded mark in place.
    pub fn record_steering_snapshot(
        &mut self,
        task_id: &str,
        step_id: &str,
        newest: Option<CommentLogMark>,
    ) {
        let now = Utc::now();
        self.steering_watermarks
            .entry(task_id.to_string())
            .or_default()
            .record(step_id, newest, now);
        self.updated_at = now;
    }

    /// Record that `step_id` of this run built a task-context prompt whose
    /// steering block carried `delivered` in full for `task_id`; see
    /// [`SteeringWatermark::record_delivery`](crate::workflow::SteeringWatermark::record_delivery).
    pub fn record_steering_delivery(
        &mut self,
        task_id: &str,
        step_id: &str,
        through: Option<CommentLogMark>,
        delivered: &[CommentLogMark],
    ) {
        let now = Utc::now();
        self.steering_watermarks
            .entry(task_id.to_string())
            .or_default()
            .record_delivery(step_id, through, delivered, now);
        self.updated_at = now;
    }

    /// Record an accepted worker-ceiling change, replacing `submitted` when no
    /// adjustment is recorded yet.
    ///
    /// Returns `false` and mutates nothing when `expected_revision` names a
    /// revision other than the persisted one — the caller read a ceiling that
    /// another operator has since replaced, and applying its arithmetic anyway
    /// would silently discard that update.
    pub fn set_drain_worker_limit(
        &mut self,
        max_active_leaf_runs: u32,
        submitted: u32,
        actor: String,
        reason: Option<String>,
        expected_revision: Option<u32>,
    ) -> bool {
        let revision = self.drain_worker_limit_revision();
        if expected_revision.is_some_and(|expected| expected != revision) {
            return false;
        }
        self.pull_drain.drain_worker_limit = Some(DrainWorkerLimit {
            max_active_leaf_runs,
            previous_max_active_leaf_runs: self.effective_max_active_leaf_runs(submitted),
            revision: revision.saturating_add(1),
            actor,
            reason,
            updated_at: Utc::now(),
        });
        self.updated_at = Utc::now();
        true
    }

    /// Record an extension of a drain that stamped `stamped` to `deadline`.
    ///
    /// Returns `false` and mutates nothing when `deadline` is no later than
    /// the deadline already in force: a shorter window is a no-op, never a
    /// shortening.
    pub fn extend_drain_window(
        &mut self,
        stamped: DateTime<Utc>,
        deadline: DateTime<Utc>,
        actor: String,
        reason: Option<String>,
    ) -> bool {
        let previous_deadline = self.effective_drain_deadline(stamped);
        if deadline <= previous_deadline {
            return false;
        }
        let revision = self
            .pull_drain
            .drain_window_extension
            .as_ref()
            .map_or(0, |extension| extension.revision);
        self.pull_drain.drain_window_extension = Some(DrainWindowExtension {
            deadline,
            previous_deadline,
            revision: revision.saturating_add(1),
            actor,
            reason,
            extended_at: Utc::now(),
        });
        self.updated_at = Utc::now();
        true
    }

    /// Record an admissions stop. Idempotent: a drain that is already stopped
    /// keeps the original actor and timestamp and returns `false`.
    pub fn set_drain_admissions_stop(&mut self, actor: String, reason: Option<String>) -> bool {
        if self.pull_drain.drain_admissions_stop.is_some() {
            return false;
        }
        self.pull_drain.drain_admissions_stop = Some(DrainAdmissionsStop {
            actor,
            reason,
            stopped_at: Utc::now(),
        });
        self.updated_at = Utc::now();
        true
    }

    /// Record a graceful cancel, stopping new admissions with it. Idempotent:
    /// a drain already cancelling keeps the first request and returns `false`.
    pub fn set_drain_cancel(
        &mut self,
        actor: String,
        source: String,
        reason: Option<String>,
    ) -> bool {
        if self.pull_drain.drain_cancel.is_some() {
            return false;
        }
        self.set_drain_admissions_stop(actor.clone(), reason.clone());
        self.pull_drain.drain_cancel = Some(DrainCancelRequest {
            actor,
            source,
            reason,
            requested_at: Utc::now(),
        });
        self.updated_at = Utc::now();
        true
    }
}
