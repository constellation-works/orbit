//! The list a resident cycle's write lands in, logged with the write.

use orbit_common::governance::consensus_policy::call_inputs;
use orbit_config::ConsensusSettings;
use orbit_types::workflow::ResidentActionConsensus;
use serde_json::Value;

/// Classify a resident cycle's admitted write and log the chosen list.
/// Returns the chosen list and decision source as a classification when a
/// list is chosen. `derived` adds inputs core read from the record the call
/// names, such as a decision request's `gate`; caller input never supplies
/// those names (`call_inputs` drops them), so only the record decides them.
/// The resident guard uses the returned classification to hold eligible
/// writes that need approval; this function only logs the classification and
/// does not hold or refuse calls.
pub(crate) fn classify_resident_write(
    settings: &ConsensusSettings,
    tool: &str,
    input: &Value,
    derived: &[(&str, String)],
) -> Option<ResidentActionConsensus> {
    let mut inputs = call_inputs(tool, input);
    inputs.extend(
        derived
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.clone())),
    );
    let classification = settings.table().classify(tool, &inputs);
    let list = classification.list?;
    let decided_by = classification.decided_by.to_string();
    tracing::info!(
        tool,
        list = list.as_str(),
        decided_by = decided_by.as_str(),
        "resident write classified"
    );
    Some(ResidentActionConsensus {
        list,
        decided_by,
        request_id: None,
    })
}
