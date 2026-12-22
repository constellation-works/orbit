//! Persistent pipeline state for a job run.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use super::{
    ActivityCrewDraw, CommentLogMark, DrainAdmissionsStop, DrainCancelRequest,
    DrainWindowExtension, DrainWorkerLimit, FailureActivityCheckpoint, FailureHandoffDecision,
    FinalRecoveryCheckpoint, PullDrainState, SteeringRound, SteeringWatermark,
    TaskCancellationPolicy,
};
use crate::identity::CrewEnvVar;
use crate::workflow::JobRunState;
use crate::workflow::JobRunTrigger;
use crate::workflow::ReviewGateAdmissionOutput;
use crate::workflow::child_dispatch::{ChildCancellation, ChildDispatch, ChildDispatchPhase};

macro_rules! pipeline_state_eq_field {
    (terminal_pipeline_compressed, $left:expr, $right:expr) => {
        true
    };
    ($field:ident, $left:expr, $right:expr) => {
        $left.$field == $right.$field
    };
}

// The wire form is decoded before constructing the public state. The marker
// belongs to the state, not the user-controlled pipeline map.
macro_rules! pipeline_state {
    ($( $(#[$attribute:meta])* pub $field:ident : $ty:ty, )*) => {
        /// Persistent pipeline state for a job run.
        ///
        /// Steps read accumulated state from `pipeline` and write recovery
        /// metadata back so retry and reconcile can resume from the snapshot.
        #[derive(Debug, Clone, Deserialize)]
        #[serde(try_from = "PipelineStateWire")]
        pub struct PipelineState {
            $( $(#[$attribute])* pub $field: $ty, )*
        }

        impl PartialEq for PipelineState {
            fn eq(&self, other: &Self) -> bool {
                true $(&& pipeline_state_eq_field!($field, self, other))*
            }
        }

        #[derive(Deserialize)]
        struct PipelineStateWire {
            $( $(#[$attribute])* $field: $ty, )*
        }

        impl TryFrom<PipelineStateWire> for PipelineState {
            type Error = String;

            fn try_from(mut wire: PipelineStateWire) -> Result<Self, Self::Error> {
                if wire.terminal_pipeline_compressed {
                    wire.pipeline = super::pipeline_serialization::decode_pipeline(wire.pipeline)?;
                }
                Ok(Self { $( $field: wire.$field, )* })
            }
        }
    };
}

/// The PR leaf step that admits the before-landing review of its open pull
/// request [ORB-14849]; its output's `applies` says whether that review runs.
const LANDING_REVIEW_ADMIT_STEP: &str = "landing_review_gate_admit";

/// A crew whose `[crews.<name>] env` entries read sources the launching
/// environment does not hold, or `file:` sources that cannot be read. Names
/// and paths only, never values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrewEnvUnset {
    /// The crew name.
    pub crew: String,
    /// Its entries whose source is unset or empty.
    pub env: Vec<CrewEnvVar>,
    /// For a `file:` source in `env`, why the file supplies no value, keyed by
    /// the variable the entry feeds.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub file_problems: BTreeMap<String, String>,
}

impl CrewEnvUnset {
    /// One clause naming the crew and each unset source with the variable it
    /// feeds, for warnings and run detail. Names only.
    pub fn describe(&self) -> String {
        let sources = self
            .env
            .iter()
            .map(|entry| match self.file_problems.get(&entry.name) {
                Some(problem) => format!("{} (for {}: {problem})", entry.source, entry.name),
                None if entry.is_mapped() => format!("{} (for {})", entry.source, entry.name),
                None => entry.source.to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("crew `{}` env source {sources}", self.crew)
    }
}

/// A successful indexed checkpoint checked against its named pipeline entry.
/// This borrowed read result is not part of the persisted checkpoint format.
pub enum SuccessfulCheckpoint<'a> {
    /// Successful indexed output, with an equal or absent named entry.
    Recorded(&'a Value),
    /// The step has no successful state or no readable indexed output.
    Absent,
    /// Successful indexed output disagrees with the named pipeline entry.
    Inconsistent,
}

/// Stable machine-readable classification of why a resident checkpoint or
/// record failed validation or redaction safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResidentCheckpointRefusalCode {
    /// The record failed schema, size, or field validation (`resident_record_invalid`).
    ResidentRecordInvalid,
    /// The record contained sensitive text requiring redaction
    /// (`resident_record_redaction_refused`).
    ResidentRecordRedactionRefused,
    /// Checkpoint admission refused the record outside schema parsing
    /// (`resident_checkpoint_invalid`).
    ResidentCheckpointInvalid,
}

impl ResidentCheckpointRefusalCode {
    /// Stable snake_case identifier matching the serialized JSON form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ResidentRecordInvalid => "resident_record_invalid",
            Self::ResidentRecordRedactionRefused => "resident_record_redaction_refused",
            Self::ResidentCheckpointInvalid => "resident_checkpoint_invalid",
        }
    }
}

impl std::fmt::Display for ResidentCheckpointRefusalCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Latest rejected checkpoint validation refusal observed for a live resident
/// cycle on this run, so terminal synthesis can surface the cause and field
/// instead of reporting an unknown termination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResidentCheckpointRefusal {
    pub cycle: String,
    pub code: ResidentCheckpointRefusalCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub message: String,
}

pipeline_state! {
    pub run_id: String,
    pub job_id: String,
    /// Merged job defaults + run input. Immutable after creation.
    pub initial_input: Value,
    /// A claimed leaf's crew admission, frozen by its executing host before
    /// dispatch, including experiment digest and any treatment deviation.
    /// Owner runs retain their admission in the job run's input instead.
    #[serde(default)]
    pub crew_selection: Option<Value>,
    /// Accumulated pipeline state — each step's output is merged here.
    /// This replaces the in-memory `current_input` blob.
    pub pipeline: Value,
    /// Compress the pipeline on serialization after terminal compaction.
    #[serde(default)]
    pub terminal_pipeline_compressed: bool,
    /// Raw per-step outputs keyed by global step index.
    /// These are used to rebuild `steps.*` template context during recovery;
    /// a finished run drops those its `pipeline` also holds (see
    /// `step_output_pointers`), so read a step's output through
    /// [`Self::step_output`].
    #[serde(default)]
    pub step_outputs: BTreeMap<u32, Value>,
    /// Pipeline entries a completed compound step (`parallel:`, `fan_out:`,
    /// `loop:`) exposed besides its own output — nested step outputs and
    /// nested fan-in `collect` aliases — keyed by global step index, then by
    /// pipeline key. Resume restores them alongside `step_outputs` so later
    /// steps see the same `steps.*` entries as an uninterrupted run. Absent
    /// in checkpoints recorded before this field existed; those restore only
    /// the step's own output (and a top-level fan-in alias, which equals it).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compound_outputs: BTreeMap<u32, BTreeMap<String, Value>>,
    /// Script output sets a completed top-level step exposed, keyed by
    /// global step index, then by the pipeline key (the script step's id,
    /// nested ones included) whose `steps.<id>.files` it backs. Resume
    /// reseeds them with the outputs, after checking each against its
    /// producer record. Kept after terminal compaction: they are the run's
    /// durable references to the files.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub script_output_sets:
        BTreeMap<u32, BTreeMap<String, crate::workflow::activity_job::ScriptOutputSet>>,
    /// Top-level steps whose `when:` was false, by global step index. Such a
    /// step checkpoints as `success` with a null output, which every reader
    /// of `step_states` relies on; this marker tells resume it never ran, so
    /// later templates see it absent, as the uninterrupted run did, instead
    /// of an executed step's null output. Absent in checkpoints recorded
    /// before the marker existed; those restore the null.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub skipped_steps: BTreeSet<u32>,
    /// Per-step pipeline patches keyed by global step index.
    /// Successful steps merge these patches into `pipeline`.
    #[serde(default)]
    pub pipeline_patches: BTreeMap<u32, Value>,
    /// Where a finished run's step outputs live in `pipeline`, as RFC 6901
    /// JSON pointers keyed by global step index. A run that ends `success` or
    /// `cancelled` can never resume, so [`Self::compact_for_terminal`] drops
    /// the resume-only maps and records here where each dropped output is
    /// still found; [`Self::step_output`] reads either form. An output the
    /// pipeline does not hold stays in `step_outputs`: it is the only copy.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub step_output_pointers: BTreeMap<u32, String>,
    /// Per-step states keyed by global step index.
    #[serde(default)]
    pub step_states: BTreeMap<u32, JobRunState>,
    /// Next global step index the engine should execute.
    #[serde(default)]
    pub next_step_index: u32,
    /// Last non-skipped step state observed by the run.
    #[serde(default)]
    pub previous_step_state: Option<JobRunState>,
    /// Current loop iteration (0-based). Updated at each loop boundary.
    #[serde(default)]
    pub iteration: u32,
    /// Task dependencies currently blocking this run, when the run is parked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on_deps: Option<Vec<String>>,
    /// Task lock resource identifiers currently blocking this run, when parked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on_locks: Option<Vec<String>>,
    /// Child Runs this run dispatched, in submission order.
    ///
    /// For auto children, written in the same durable admission transaction
    /// that creates the child run [ORB-11310]. Other child callers checkpoint
    /// it the moment `orbit.pipeline.invoke` returns. Parent/child lineage is
    /// therefore observable before a blocking wait and survives
    /// terminalization: a cancelled parent must still name the child it left
    /// behind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_dispatches: Vec<ChildDispatch>,
    /// Typed drain and pull checkpoints, flattened into the persisted state.
    #[serde(flatten)]
    pub pull_drain: PullDrainState,
    /// Operator-selected task disposition for this run's cancellation. Missing
    /// on older or non-operator terminalizations, which retain failure blocking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_cancellation_policy: Option<TaskCancellationPolicy>,
    /// Successful terminal failure activity output, when one ran.
    ///
    /// This remains distinct from the successful-step maps: the original step
    /// failure stays authoritative while a resume can still authenticate any
    /// candidate the failure activity preserved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_activity_checkpoint: Option<FailureActivityCheckpoint>,
    /// Rebase completions keyed by failed step ID: the latest recovery attempt
    /// of each step, whose payload names its host-assigned
    /// `recovery_attempt`. These are provenance, not successful step outputs;
    /// retries must still run the step. Absent in older runs, whose rewritten
    /// heads remain unverified.
    ///
    /// This map is untrusted progress data. Managed leaves hold modify grants
    /// on the store it is persisted in, so a matching entry is a candidate
    /// only: authority is the host-only certificate a resume checks through
    /// `RuntimeHost::verify_rebase_recovery`. Never treat an entry here as
    /// evidence on its own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rebase_recovery_checkpoints: BTreeMap<String, Value>,
    /// Crews drawn from configured pools for activities, keyed by the
    /// activity's `crew_config_key`. Written once per key; resume carries it
    /// with the rest of the state so a resumed run keeps the same crew.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub activity_crew_draws: BTreeMap<String, ActivityCrewDraw>,
    /// Absolute completion observation deadlines, keyed by PR. Retries and
    /// checkpoint resumes retain the original budget instead of renewing it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub completion_deadlines: BTreeMap<String, u64>,
    /// This run's final recovery [ORB-13907]; present once it was admitted.
    /// Resume clones it, so a resumed run never invokes final recovery again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_recovery: Option<FinalRecoveryCheckpoint>,
    /// How this run was submitted [ORB-12255]. Absent on runs recorded before
    /// trigger provenance existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<JobRunTrigger>,
    /// `execution.env.pass` names the submitting process held no value for
    /// when this run was submitted [ORB-14777]: agents it starts do not
    /// receive them. Names only, never values. Absent when none were unset
    /// and on runs recorded before this existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_pass_unset: Vec<String>,
    /// Crews whose `[crews.<name>] env` sources the submitting process held
    /// no value for: drains excluded them and their activities are refused.
    /// Names only, never values. Absent when none were unset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crew_env_unset: Vec<CrewEnvUnset>,
    /// The leaf failure this run's own failure echoes, when it failed only
    /// because a child it waited on failed [ORB-15202]. Absent for a run that
    /// failed on its own, and on runs recorded before this existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_cause: Option<crate::workflow::RunRootCause>,
    /// Mid-run steering's snapshot watermarks, keyed by task id: the newest
    /// comment of each task that this run's task-context prompts included.
    /// Only the host writes them, when it builds such a prompt with
    /// `workflow.mid_run_steering.enabled`; absent otherwise and on runs
    /// recorded before steering existed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub steering_watermarks: BTreeMap<String, SteeringWatermark>,
    /// Mid-run steering's promotion-gate rounds, keyed by task id, oldest
    /// first. Only the host writes them, when the gate before `commit`
    /// admits a round; they are this run's budget against
    /// `workflow.mid_run_steering.max_rounds`, so a resumed run starts
    /// without them. Absent otherwise and on runs recorded before the gate
    /// existed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub steering_rounds: BTreeMap<String, Vec<SteeringRound>>,
    /// The versioned checkpoint of a job with `auto-task:` steps: frozen
    /// definitions, step activations, bindings, receipts, partial parallel
    /// branches and the parked continuation. Absent for every other job.
    /// Terminal compaction keeps it: bindings and late evidence outlive the
    /// run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_task: Option<super::AutoTaskRunCheckpoint>,
    /// Latest rejected checkpoint validation refusal observed for a live
    /// resident cycle on this run; cleared once a valid checkpoint is accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident_checkpoint_refusal: Option<ResidentCheckpointRefusal>,
    pub updated_at: DateTime<Utc>,
}

impl PipelineState {
    /// Create a new pipeline state from initial inputs.
    pub fn new(run_id: String, job_id: String, initial_input: Value) -> Self {
        let pipeline = initial_input.clone();
        Self {
            run_id,
            job_id,
            initial_input,
            crew_selection: None,
            pipeline,
            terminal_pipeline_compressed: false,
            step_outputs: BTreeMap::new(),
            compound_outputs: BTreeMap::new(),
            script_output_sets: BTreeMap::new(),
            skipped_steps: BTreeSet::new(),
            pipeline_patches: BTreeMap::new(),
            step_output_pointers: BTreeMap::new(),
            step_states: BTreeMap::new(),
            next_step_index: 0,
            previous_step_state: None,
            iteration: 0,
            waiting_on_deps: None,
            waiting_on_locks: None,
            child_dispatches: Vec::new(),
            pull_drain: PullDrainState::default(),
            task_cancellation_policy: None,
            failure_activity_checkpoint: None,
            rebase_recovery_checkpoints: BTreeMap::new(),
            activity_crew_draws: BTreeMap::new(),
            completion_deadlines: BTreeMap::new(),
            final_recovery: None,
            trigger: None,
            env_pass_unset: Vec::new(),
            crew_env_unset: Vec::new(),
            root_cause: None,
            steering_watermarks: BTreeMap::new(),
            steering_rounds: BTreeMap::new(),
            auto_task: None,
            resident_checkpoint_refusal: None,
            updated_at: Utc::now(),
        }
    }

    /// Whether this binary may rewrite the state: an auto-task checkpoint
    /// a newer binary wrote carries obligations this one cannot represent.
    pub fn checkpoint_write_supported(&self) -> Result<(), String> {
        match &self.auto_task {
            Some(checkpoint) if !checkpoint.is_supported() => Err(format!(
                "run {} holds auto-task checkpoint version {}, newer than the supported {}; \
                 this Orbit refuses to rewrite it",
                self.run_id,
                checkpoint.version,
                super::AUTO_TASK_CHECKPOINT_VERSION
            )),
            _ => Ok(()),
        }
    }

    /// The parked continuation, when this run is deliberately parked rather
    /// than held by a live worker.
    pub fn parked_wait(&self) -> Option<&super::ParkedWait> {
        self.auto_task
            .as_ref()
            .and_then(|checkpoint| checkpoint.parked.as_ref())
    }

    /// Whether this run pushed or opened a pull request through its own
    /// pipeline steps (`push` or `pr_open`), rather than only through a
    /// failure handoff.
    #[must_use]
    pub fn published_through_pipeline(&self) -> bool {
        ["push", "pr_open"].iter().any(|key| {
            self.pipeline
                .get(*key)
                .is_some_and(|value| !value.is_null())
        })
    }

    /// Whether this run's failure handoff published pull request
    /// `pr_number` for `task_id` as a `[BLOCKED]` PR, instead of a `pr_open`
    /// checkpoint: activity `pr_failure_handoff` with a blocked-PR decision
    /// naming this task and its recorded pull request. The number may be
    /// recorded as a string or a JSON number.
    #[must_use]
    pub fn failure_handoff_published_pr(&self, task_id: &str, pr_number: &str) -> bool {
        let Some(checkpoint) = self.failure_activity_checkpoint.as_ref() else {
            return false;
        };
        let output = &checkpoint.output;
        if checkpoint.activity_name != "pr_failure_handoff"
            || !FailureHandoffDecision::from_output(output)
                .is_some_and(FailureHandoffDecision::is_blocked_pull_request)
            || output.get("task_id").and_then(Value::as_str) != Some(task_id)
        {
            return false;
        }
        let published = output.get("pr_number").and_then(|number| {
            number
                .as_str()
                .map(str::to_string)
                .or_else(|| number.as_u64().map(|number| number.to_string()))
        });
        published.as_deref() == Some(pr_number)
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
    /// [`SteeringWatermark::record_delivery`].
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

    /// The compare-and-set handle for [`PullDrainState::drain_worker_limit`]. Zero means
    /// no operator adjustment has been accepted yet.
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

    /// The deadline in force for a drain that stamped `stamped`: the later of
    /// the stamp and any operator extension. An extension never shortens.
    pub fn effective_drain_deadline(&self, stamped: DateTime<Utc>) -> DateTime<Utc> {
        self.pull_drain
            .drain_window_extension
            .as_ref()
            .map_or(stamped, |extension| extension.deadline.max(stamped))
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

    /// Whether this drain has been told to stop offering new work.
    pub fn admissions_stopped(&self) -> bool {
        self.pull_drain.drain_admissions_stop.is_some()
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

    /// Whether a graceful cancel is waiting for this drain's leaves.
    pub fn drain_cancelling(&self) -> bool {
        self.pull_drain.drain_cancel.is_some()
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

    /// Preserve the successful terminal failure activity without converting
    /// the failed workflow step into a completed checkpoint.
    pub fn record_failure_activity(
        &mut self,
        activity_name: String,
        failed_step_id: String,
        output: Value,
    ) {
        self.failure_activity_checkpoint = Some(FailureActivityCheckpoint {
            activity_name,
            failed_step_id,
            output,
        });
        self.updated_at = Utc::now();
    }

    /// Record step recovery metadata and advance the resume cursor.
    pub fn record_step(
        &mut self,
        step_index: u32,
        step_state: JobRunState,
        raw_output: Option<Value>,
        pipeline_patch: Option<Value>,
    ) {
        if let Some(output) = raw_output {
            self.step_outputs.insert(step_index, output);
        }
        if step_state == JobRunState::Success
            && let Some(patch) = pipeline_patch
        {
            merge_pipeline_patch(&mut self.pipeline, &patch);
            self.pipeline_patches.insert(step_index, patch);
        }
        self.step_states.insert(step_index, step_state);
        if step_state != JobRunState::Skipped {
            self.previous_step_state = Some(step_state);
        }
        self.next_step_index = step_index.saturating_add(1);
        self.updated_at = Utc::now();
    }

    /// The output step `step_index` recorded: its resume checkpoint while the
    /// run can still resume, its entry in `pipeline` once compacted.
    pub fn step_output(&self, step_index: u32) -> Option<&Value> {
        self.step_outputs.get(&step_index).or_else(|| {
            self.step_output_pointers
                .get(&step_index)
                .and_then(|pointer| self.pipeline.pointer(pointer))
        })
    }

    /// Read successful indexed output whose named pipeline entry agrees when
    /// present. Callers bind the index/id to a resolved action and decide
    /// whether a missing named entry is admissible. This does not authenticate
    /// inherited checkpoint pointers or parent-run ownership.
    pub fn successful_checkpoint(
        &self,
        step_index: u32,
        step_id: &str,
    ) -> SuccessfulCheckpoint<'_> {
        if self.step_states.get(&step_index) != Some(&JobRunState::Success) {
            return SuccessfulCheckpoint::Absent;
        }
        let Some(output) = self.step_output(step_index) else {
            return SuccessfulCheckpoint::Absent;
        };
        match self.pipeline.get(step_id) {
            Some(entry) if entry != output => SuccessfulCheckpoint::Inconsistent,
            _ => SuccessfulCheckpoint::Recorded(output),
        }
    }

    /// The output the step named `step_id` checkpointed into `pipeline`.
    ///
    /// Unlike [`Self::step_output`] this needs no step index, so a reader that
    /// only knows the step's id (the audit trail names steps by id and numbers
    /// them in first-started order, not by YAML position) cannot land on
    /// another step's checkpoint. An incomplete step may carry diagnostic
    /// output; that entry never marks the step completed for resume.
    pub fn pipeline_step_output(&self, step_id: &str) -> Option<&Value> {
        self.pipeline.get(step_id)
    }

    /// Whether this PR leaf has reached its before-landing review [ORB-15194]:
    /// the admission step after `pr_open` recorded that the review applies.
    /// It stays true through the review, its revalidation and the handoff
    /// that follow, so a reader pairs it with a live run state.
    pub fn in_landing_review(&self) -> bool {
        self.pipeline_step_output(LANDING_REVIEW_ADMIT_STEP)
            .and_then(|output| ReviewGateAdmissionOutput::from_value(output).ok())
            .is_some_and(|admission| admission.applies())
    }

    /// Every recorded step output in step order, compacted or not.
    pub fn step_output_entries(&self) -> impl DoubleEndedIterator<Item = (u32, &Value)> {
        let indices: std::collections::BTreeSet<u32> = self
            .step_outputs
            .keys()
            .chain(self.step_output_pointers.keys())
            .copied()
            .collect();
        indices
            .into_iter()
            .filter_map(|index| self.step_output(index).map(|output| (index, output)))
    }

    /// Drop what only resume reads once `run_state` rules resume out.
    ///
    /// `success` and `cancelled` are the terminals no resume accepts; every
    /// other state keeps the full checkpoint. Each step output the `pipeline`
    /// already holds is replaced by a pointer to that entry; checkpoints
    /// write every output there, so normally none remain. Returns whether
    /// anything was dropped. Idempotent.
    pub fn compact_for_terminal(&mut self, run_state: JobRunState) -> bool {
        if !matches!(run_state, JobRunState::Success | JobRunState::Cancelled) {
            return false;
        }
        let mut compacted = !self.terminal_pipeline_compressed;
        self.terminal_pipeline_compressed = true;
        compacted |= !self.pipeline_patches.is_empty()
            || !self.compound_outputs.is_empty()
            || !self.skipped_steps.is_empty();
        let pipeline = &self.pipeline;
        let pointers = &mut self.step_output_pointers;
        self.step_outputs.retain(|index, output| {
            let Some(pointer) = pipeline_pointer_to(pipeline, output) else {
                return true;
            };
            pointers.insert(*index, pointer);
            compacted = true;
            false
        });
        self.pipeline_patches.clear();
        self.compound_outputs.clear();
        self.skipped_steps.clear();
        compacted
    }

    /// Put back the step outputs [`Self::compact_for_terminal`] replaced by
    /// pointers, so a resumed copy of a finished run reads each one from
    /// `step_outputs` as a checkpoint again. Resume readers, the executor's
    /// `steps.*` seeding among them, read only `step_outputs`. An output
    /// still held there wins over its pointer.
    ///
    /// Compaction also dropped `compound_outputs` and `skipped_steps`, and
    /// they cannot be restored. A step skipped by its `when:` keeps its null
    /// output, as checkpoints from before the skip marker did. Refuses a
    /// pointer `pipeline` no longer resolves, naming the step index; nothing
    /// is changed then.
    pub fn restore_compacted_outputs(&mut self) -> Result<(), String> {
        let mut restored = Vec::with_capacity(self.step_output_pointers.len());
        for (index, pointer) in &self.step_output_pointers {
            if self.step_outputs.contains_key(index) {
                continue;
            }
            let output = self.pipeline.pointer(pointer).ok_or_else(|| {
                format!(
                    "step {index}'s compacted output pointer `{pointer}` names no pipeline entry"
                )
            })?;
            restored.push((*index, output.clone()));
        }
        self.step_outputs.extend(restored);
        self.step_output_pointers.clear();
        self.terminal_pipeline_compressed = false;
        Ok(())
    }

    /// Drop the checkpoints a final recovery `resume` at step `from` makes
    /// stale. A step in `preserved` keeps its state, output and skip mark as
    /// provenance; the nested and script outputs of every step from `from`
    /// on go, preserved or not. `pipeline` and its patches stay, because the
    /// live run's rerun replaces each entry as it checkpoints.
    pub fn rewind_for_final_recovery(&mut self, from: u32, preserved: &[u32]) {
        let keep = |index: &u32| *index < from || preserved.contains(index);
        self.step_states.retain(|index, _| keep(index));
        self.step_outputs.retain(|index, _| keep(index));
        self.skipped_steps.retain(|index| keep(index));
        self.compound_outputs.retain(|index, _| *index < from);
        self.script_output_sets.retain(|index, _| *index < from);
    }

    /// Drop everything the job's steps recorded from step `from` on, so a new
    /// run resumed from this state reruns them from nothing. `step_ids` are
    /// all of the job's step ids in order; they name the `pipeline` entries.
    pub fn rewind_for_completion_repair(&mut self, from: u32, step_ids: &[&str]) {
        for (index, step_id) in (0u32..)
            .zip(step_ids)
            .skip_while(|(index, _)| *index < from)
        {
            self.step_states.remove(&index);
            self.step_outputs.remove(&index);
            self.skipped_steps.remove(&index);
            self.step_output_pointers.remove(&index);
            self.compound_outputs.remove(&index);
            self.script_output_sets.remove(&index);
            self.pipeline_patches.remove(&index);
            if let Some(pipeline) = self.pipeline.as_object_mut() {
                pipeline.remove(*step_id);
            }
        }
    }

    /// Replace the nested pipeline entries recorded for `step_index`; an
    /// empty map clears them so a re-checkpointed step never keeps entries
    /// from an earlier attempt.
    pub fn record_compound_outputs(&mut self, step_index: u32, outputs: BTreeMap<String, Value>) {
        if outputs.is_empty() {
            self.compound_outputs.remove(&step_index);
        } else {
            self.compound_outputs.insert(step_index, outputs);
        }
        self.updated_at = Utc::now();
    }

    /// Mark whether the top-level step at `step_index` was skipped by its
    /// `when:` (see [`Self::skipped_steps`]); a step re-checkpointed after it
    /// ran clears an earlier pass's mark.
    pub fn record_step_skipped(&mut self, step_index: u32, skipped: bool) {
        if skipped {
            self.skipped_steps.insert(step_index);
        } else {
            self.skipped_steps.remove(&step_index);
        }
        self.updated_at = Utc::now();
    }

    /// Replace the script output sets recorded for `step_index`; an empty
    /// map clears them, as [`Self::record_compound_outputs`] does.
    pub fn record_script_output_sets(
        &mut self,
        step_index: u32,
        sets: BTreeMap<String, crate::workflow::activity_job::ScriptOutputSet>,
    ) {
        if sets.is_empty() {
            self.script_output_sets.remove(&step_index);
        } else {
            self.script_output_sets.insert(step_index, sets);
        }
        self.updated_at = Utc::now();
    }

    /// Record one completed step's output under its step id in the
    /// accumulated pipeline, replacing a non-object pipeline value.
    pub fn record_pipeline_output(&mut self, step_id: &str, output: Value) {
        if !self.pipeline.is_object() {
            self.pipeline = Value::Object(Default::default());
        }
        if let Some(pipeline) = self.pipeline.as_object_mut() {
            pipeline.insert(step_id.to_string(), output);
        }
        self.updated_at = Utc::now();
    }

    /// Replace the accumulated pipeline snapshot directly.
    pub fn sync_pipeline(&mut self, pipeline: Value) {
        self.pipeline = pipeline;
        self.updated_at = Utc::now();
    }

    pub fn set_waiting_reasons(
        &mut self,
        waiting_on_deps: Option<Vec<String>>,
        waiting_on_locks: Option<Vec<String>>,
    ) {
        self.waiting_on_deps = waiting_on_deps;
        self.waiting_on_locks = waiting_on_locks;
        self.updated_at = Utc::now();
    }

    pub fn clear_waiting_reasons(&mut self) {
        self.waiting_on_deps = None;
        self.waiting_on_locks = None;
        self.updated_at = Utc::now();
    }

    /// Record a child dispatch, keyed by the child's run id.
    ///
    /// Upsert rather than push: a resumed or retried parent re-executing the
    /// same dispatch step must not accumulate duplicate rows for one child.
    /// A re-record keeps the original `submitted_at` so the observable
    /// submission instant does not drift.
    ///
    /// A dispatch that already terminalized is left untouched: a late refresh
    /// from a parent that was cancelled mid-dispatch must not reopen the link
    /// or erase its recorded status, error, or cancellation.
    pub fn record_child_dispatch(&mut self, dispatch: ChildDispatch) {
        match self
            .child_dispatches
            .iter_mut()
            .find(|existing| existing.child_run_id == dispatch.child_run_id)
        {
            Some(existing) if !existing.phase.is_open() => return,
            Some(existing) => {
                let submitted_at = existing.submitted_at;
                *existing = dispatch;
                existing.submitted_at = submitted_at;
            }
            None => self.child_dispatches.push(dispatch),
        }
        self.updated_at = Utc::now();
    }

    /// Advance a recorded child dispatch. Returns false when no dispatch with
    /// that child run id is recorded, so a caller can tell a lost checkpoint
    /// from a successful update instead of silently succeeding.
    ///
    /// A terminal dispatch never reopens: a late `Submitted` or `Waiting`
    /// write is ignored. A late terminal observation only fills in a status or
    /// error that is still missing, so the parent's view of how the child
    /// ended survives without overwriting evidence already recorded.
    pub fn advance_child_dispatch(
        &mut self,
        child_run_id: &str,
        phase: ChildDispatchPhase,
        child_status: Option<String>,
        error: Option<String>,
    ) -> bool {
        let Some(dispatch) = self
            .child_dispatches
            .iter_mut()
            .find(|dispatch| dispatch.child_run_id == child_run_id)
        else {
            return false;
        };
        if dispatch.phase.is_open() {
            dispatch.phase = phase;
            if child_status.is_some() {
                dispatch.child_status = child_status;
            }
            if error.is_some() {
                dispatch.error = error;
            }
        } else if phase.is_open() {
            return true;
        } else {
            if dispatch.child_status.is_none() {
                dispatch.child_status = child_status;
            }
            if dispatch.error.is_none() {
                dispatch.error = error;
            }
        }
        dispatch.updated_at = Utc::now();
        self.updated_at = Utc::now();
        true
    }

    /// Every child dispatch the parent still considers open.
    pub fn open_child_dispatches(&self) -> impl Iterator<Item = &ChildDispatch> {
        self.child_dispatches
            .iter()
            .filter(|dispatch| dispatch.phase.is_open())
    }

    /// Close an open dispatch because the parent itself terminalized, and
    /// record which cancellation policy was applied to the child.
    ///
    /// The linkage itself is never dropped: an operator who cancels a parent
    /// mid-wait still needs the child run id, which is the only handle on the
    /// work that outlived (or was stopped with) the parent.
    pub fn terminalize_child_dispatch(
        &mut self,
        child_run_id: &str,
        cancellation: ChildCancellation,
    ) -> bool {
        let Some(dispatch) = self
            .child_dispatches
            .iter_mut()
            .find(|dispatch| dispatch.child_run_id == child_run_id)
        else {
            return false;
        };
        dispatch.phase = ChildDispatchPhase::Terminal;
        dispatch.cancellation = Some(cancellation);
        dispatch.updated_at = Utc::now();
        self.updated_at = Utc::now();
        true
    }
}

/// The JSON pointer to the first `pipeline` entry equal to `output`: the
/// whole document, else a top-level key. Checkpoints write each step output
/// under its step id, so a top-level search finds every output still held.
fn pipeline_pointer_to(pipeline: &Value, output: &Value) -> Option<String> {
    if pipeline == output {
        return Some(String::new());
    }
    pipeline
        .as_object()?
        .iter()
        .find(|(_, value)| *value == output)
        .map(|(key, _)| format!("/{}", key.replace('~', "~0").replace('/', "~1")))
}

fn merge_pipeline_patch(pipeline: &mut Value, patch: &Value) {
    if let (Some(pipeline_map), Some(patch_map)) = (pipeline.as_object_mut(), patch.as_object()) {
        for (key, value) in patch_map {
            pipeline_map.insert(key.clone(), value.clone());
        }
    }
}
