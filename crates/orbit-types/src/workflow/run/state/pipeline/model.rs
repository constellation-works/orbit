//! The persisted `PipelineState` declaration and its wire form.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use super::ResidentCheckpointRefusal;
use crate::identity::CrewEnvVar;
use crate::workflow::JobRunState;
use crate::workflow::JobRunTrigger;
use crate::workflow::activity_job::ScriptOutputSet;
use crate::workflow::child_dispatch::ChildDispatch;
use crate::workflow::run::state::pipeline_serialization;
use crate::workflow::{
    ActivityCrewDraw, FailureActivityCheckpoint, FinalRecoveryCheckpoint, PullDrainState,
    SteeringRound, SteeringWatermark, TaskCancellationPolicy,
};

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
                    wire.pipeline = pipeline_serialization::decode_pipeline(wire.pipeline)?;
                }
                Ok(Self { $( $field: wire.$field, )* })
            }
        }
    };
}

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

/// Deterministic configuration failure recorded when a pipeline worker exited
/// before claiming its run because the effective configuration failed admission.
///
/// Stored on the run's persisted state so drain holds are decided from a typed
/// fact rather than error-message text and lift automatically when the
/// effective configuration changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerStartupConfigFailure {
    /// SHA-256 digest of the effective configuration inputs that failed
    /// admission when the worker exited.
    pub config_fingerprint: String,
    /// Concise configuration admission error observed for that snapshot.
    pub error: String,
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
        BTreeMap<u32, BTreeMap<String, ScriptOutputSet>>,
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
    pub auto_task: Option<crate::workflow::AutoTaskRunCheckpoint>,
    /// Latest rejected checkpoint validation refusal observed for a live
    /// resident cycle on this run; cleared once a valid checkpoint is accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resident_checkpoint_refusal: Option<ResidentCheckpointRefusal>,
    /// Deterministic effective-configuration failure recorded when this run's
    /// worker exited before claiming it. Absent on every other run and on runs
    /// recorded before this fact existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_config_failure: Option<WorkerStartupConfigFailure>,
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
            startup_config_failure: None,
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
                crate::workflow::AUTO_TASK_CHECKPOINT_VERSION
            )),
            _ => Ok(()),
        }
    }
}
