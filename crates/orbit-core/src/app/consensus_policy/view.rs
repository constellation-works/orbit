//! The effective table and one call's classification, as surfaces render
//! them.

use orbit_common::OrbitError;
use orbit_common::governance::consensus_policy::{ConsensusList, consensus_operation};
use orbit_config::ConsensusSettings;
use serde::Serialize;

use super::CallInputs;

/// One line of the effective table.
#[derive(Debug, Clone, Serialize)]
pub struct ConsensusLine {
    /// The selector.
    pub selector: String,
    /// The list its calls land in.
    pub list: ConsensusList,
    /// `default` or `override`.
    pub source: &'static str,
}

/// The effective `[consensus]` table.
#[derive(Debug, Clone, Serialize)]
pub struct ConsensusView {
    /// `majority` or `all`.
    pub quorum: &'static str,
    /// Seats preferred as leader, in order.
    pub leader: Vec<String>,
    /// Whether peers only record a verdict.
    pub shadow: bool,
    /// Every operation selector and its list.
    pub tools: Vec<ConsensusLine>,
    /// Every configured decision tag and its list.
    pub decisions: Vec<ConsensusLine>,
    /// The load warnings: floor calls listed under a weaker list.
    pub warnings: Vec<String>,
}

/// The list one call lands in, and what decided it.
#[derive(Debug, Clone, Serialize)]
pub struct ConsensusExplanation {
    /// The operation id.
    pub operation: String,
    /// The named input the call was classified with.
    pub inputs: CallInputs,
    /// The list; absent for a read, which is never classified.
    pub list: Option<ConsensusList>,
    /// The selector, the floor or the rule that decided it.
    pub decided_by: String,
}

pub(super) fn show(settings: &ConsensusSettings) -> ConsensusView {
    let tools = settings
        .table()
        .rules()
        .iter()
        .map(|rule| ConsensusLine {
            selector: rule.selector.to_string(),
            list: rule.list,
            source: rule.source.as_str(),
        })
        .collect();
    let decisions = settings
        .decisions()
        .iter()
        .map(|(tag, list)| ConsensusLine {
            selector: tag.clone(),
            list: *list,
            source: "override",
        })
        .collect();
    ConsensusView {
        quorum: settings.quorum().as_str(),
        leader: settings.leader().to_vec(),
        shadow: settings.shadow(),
        tools,
        decisions,
        warnings: settings.warnings().to_vec(),
    }
}

/// Parse `name=value` words against the operation's inputs. An operation
/// outside the catalogue takes any name: it matches no selector anyway.
pub(super) fn parse_inputs(operation: &str, words: &[String]) -> Result<CallInputs, OrbitError> {
    let catalogue = consensus_operation(operation);
    let mut inputs = CallInputs::new();
    for word in words {
        let Some((name, value)) = word.split_once('=') else {
            return Err(OrbitError::InvalidInput(format!(
                "`{word}` is not `name=value`"
            )));
        };
        let name = match catalogue {
            Some(op) => op.canonical_input(name).ok_or_else(|| {
                let known = op.inputs.keys().copied().collect::<Vec<_>>().join(", ");
                OrbitError::InvalidInput(format!(
                    "`{name}` is not an input of `{operation}`; its inputs are: {known}"
                ))
            })?,
            None => name,
        };
        inputs.insert(name.to_string(), value.to_string());
    }
    Ok(inputs)
}

pub(super) fn explain(
    settings: &ConsensusSettings,
    operation: &str,
    inputs: &CallInputs,
) -> ConsensusExplanation {
    let classification = settings.table().classify(operation, inputs);
    ConsensusExplanation {
        operation: operation.to_string(),
        inputs: inputs.clone(),
        list: classification.list,
        decided_by: classification.decided_by.to_string(),
    }
}
