//! Preserve the persisted pipeline field order across Rust state grouping.
//!
//! A derived flattened serializer would move the forge hold and drain controls
//! across intervening general fields. Keep the historical order and omission
//! rules so rewriting a pre-grouping state.json leaves its bytes unchanged.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::ser::{Serialize, SerializeStruct, Serializer};
use serde_json::{Value, json};
use std::borrow::Cow;

use super::PipelineState;

impl Serialize for PipelineState {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        // Count and emit from one ordered list; the predicates are pure.
        macro_rules! fields {
            ($($name:ident: $value:expr => $skip:expr),* $(,)?) => {{
                let len = 0 $(+ usize::from(!$skip))*;
                let mut state = serializer.serialize_struct("PipelineState", len)?;
                $(
                    if !$skip {
                        state.serialize_field(stringify!($name), $value)?;
                    }
                )*
                state.end()
            }};
        }

        let pipeline = if self.terminal_pipeline_compressed {
            let bytes = serde_json::to_vec(&self.pipeline).map_err(serde::ser::Error::custom)?;
            let compressed =
                zstd::stream::encode_all(bytes.as_slice(), 3).map_err(serde::ser::Error::custom)?;
            let mut wrapper = json!({"_orbit_zstd_pipeline_v1": STANDARD.encode(compressed)});
            if let Some(commit) = self.pipeline.get("commit") {
                wrapper["commit"] = commit.clone();
            }
            Cow::Owned(wrapper)
        } else {
            Cow::Borrowed(&self.pipeline)
        };

        let compressed = self.terminal_pipeline_compressed;
        let pr_open_quota_hold = &self.pull_drain.pr_open_graphql_quota_hold;
        let startup_config_failure = &self.startup_config_failure;
        fields! {
            run_id: &self.run_id => false,
            job_id: &self.job_id => false,
            initial_input: &self.initial_input => false,
            crew_selection: &self.crew_selection => self.crew_selection.is_none(),
            pipeline: &pipeline => false,
            terminal_pipeline_compressed: &compressed => !compressed,
            step_outputs: &self.step_outputs => false,
            compound_outputs: &self.compound_outputs => self.compound_outputs.is_empty(),
            script_output_sets: &self.script_output_sets => self.script_output_sets.is_empty(),
            skipped_steps: &self.skipped_steps => self.skipped_steps.is_empty(),
            pipeline_patches: &self.pipeline_patches => false,
            step_output_pointers: &self.step_output_pointers => self.step_output_pointers.is_empty(),
            step_states: &self.step_states => false,
            next_step_index: &self.next_step_index => false,
            previous_step_state: &self.previous_step_state => false,
            iteration: &self.iteration => false,
            waiting_on_deps: &self.waiting_on_deps => self.waiting_on_deps.is_none(),
            waiting_on_locks: &self.waiting_on_locks => self.waiting_on_locks.is_none(),
            child_dispatches: &self.child_dispatches => self.child_dispatches.is_empty(),
            drain_worker_limit: &self.pull_drain.drain_worker_limit => self.pull_drain.drain_worker_limit.is_none(),
            drain_admissions_stop: &self.pull_drain.drain_admissions_stop => self.pull_drain.drain_admissions_stop.is_none(),
            drain_window_extension: &self.pull_drain.drain_window_extension => self.pull_drain.drain_window_extension.is_none(),
            drain_cancel: &self.pull_drain.drain_cancel => self.pull_drain.drain_cancel.is_none(),
            task_cancellation_policy: &self.task_cancellation_policy => self.task_cancellation_policy.is_none(),
            pull_crew_preflight: &self.pull_drain.pull_crew_preflight => self.pull_drain.pull_crew_preflight.is_none(),
            pull_auth_recovery: &self.pull_drain.pull_auth_recovery => self.pull_drain.pull_auth_recovery.is_empty(),
            pull_single_pass: &self.pull_drain.pull_single_pass => self.pull_drain.pull_single_pass.is_none(),
            pull_window_close: &self.pull_drain.pull_window_close => self.pull_drain.pull_window_close.is_none(),
            pull_breaker: &self.pull_drain.pull_breaker => self.pull_drain.pull_breaker.is_none(),
            pull_admission_fit: &self.pull_drain.pull_admission_fit => self.pull_drain.pull_admission_fit.is_none(),
            crew_pool_exclusions: &self.pull_drain.crew_pool_exclusions => self.pull_drain.crew_pool_exclusions.is_empty(),
            drain_last_pass: &self.pull_drain.drain_last_pass => self.pull_drain.drain_last_pass.is_none(),
            drain_last_forecast: &self.pull_drain.drain_last_forecast => self.pull_drain.drain_last_forecast.is_none(),
            drain_pass_counters: &self.pull_drain.drain_pass_counters => self.pull_drain.drain_pass_counters.is_none(),
            drain_approvals: &self.pull_drain.drain_approvals => self.pull_drain.drain_approvals.is_none(),
            failure_activity_checkpoint: &self.failure_activity_checkpoint => self.failure_activity_checkpoint.is_none(),
            rebase_recovery_checkpoints: &self.rebase_recovery_checkpoints => self.rebase_recovery_checkpoints.is_empty(),
            activity_crew_draws: &self.activity_crew_draws => self.activity_crew_draws.is_empty(),
            completion_deadlines: &self.completion_deadlines => self.completion_deadlines.is_empty(),
            final_recovery: &self.final_recovery => self.final_recovery.is_none(),
            forge_hold: &self.pull_drain.forge_hold => self.pull_drain.forge_hold.is_none(),
            forge_hold_expired_at: &self.pull_drain.forge_hold_expired_at => self.pull_drain.forge_hold_expired_at.is_none(),
            pr_open_graphql_quota_hold: pr_open_quota_hold => pr_open_quota_hold.is_none(),
            trigger: &self.trigger => self.trigger.is_none(),
            env_pass_unset: &self.env_pass_unset => self.env_pass_unset.is_empty(),
            crew_env_unset: &self.crew_env_unset => self.crew_env_unset.is_empty(),
            root_cause: &self.root_cause => self.root_cause.is_none(),
            steering_watermarks: &self.steering_watermarks => self.steering_watermarks.is_empty(),
            steering_rounds: &self.steering_rounds => self.steering_rounds.is_empty(),
            auto_task: &self.auto_task => self.auto_task.is_none(),
            resident_checkpoint_refusal: &self.resident_checkpoint_refusal => self.resident_checkpoint_refusal.is_none(),
            startup_config_failure: startup_config_failure => startup_config_failure.is_none(),
            updated_at: &self.updated_at => false,
        }
    }
}

/// Decode a pipeline only when its enclosing state carries the format marker.
pub(super) fn decode_pipeline(value: Value) -> Result<Value, String> {
    let encoded = value
        .get("_orbit_zstd_pipeline_v1")
        .and_then(Value::as_str)
        .ok_or_else(|| "compressed pipeline has no payload".to_string())?;
    let decoded = decode_terminal_pipeline_payload(encoded)?;
    serde_json::from_slice(&decoded).map_err(|error| error.to_string())
}

/// Decode the compressed terminal-pipeline payload for a selective JSON reader.
///
/// `encoded` is the base64 value of `_orbit_zstd_pipeline_v1` in the persisted
/// pipeline wrapper. The returned bytes contain the original pipeline JSON.
pub fn decode_terminal_pipeline_payload(encoded: &str) -> Result<Vec<u8>, String> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| error.to_string())?;
    zstd::stream::decode_all(bytes.as_slice()).map_err(|error| error.to_string())
}
