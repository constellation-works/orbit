//! Step and pipeline output recording, reads, terminal compaction and resume rewinds.

use chrono::Utc;
use serde_json::Value;
use std::collections::BTreeMap;

use super::PipelineState;
use crate::workflow::JobRunState;
use crate::workflow::ReviewGateAdmissionOutput;
use crate::workflow::activity_job::ScriptOutputSet;
use crate::workflow::{FailureActivityCheckpoint, FailureHandoffDecision};

/// The PR leaf step that admits the before-landing review of its open pull
/// request [ORB-14849]; its output's `applies` says whether that review runs.
const LANDING_REVIEW_ADMIT_STEP: &str = "landing_review_gate_admit";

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

impl PipelineState {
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
        sets: BTreeMap<String, ScriptOutputSet>,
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
