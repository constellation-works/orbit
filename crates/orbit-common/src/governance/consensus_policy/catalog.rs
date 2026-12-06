//! The operations a consensus selector may name, with their inputs and
//! shipped default lists.
//!
//! The catalogue is every governed operation ([`GOVERNED_OPERATIONS`]) plus
//! every builtin tool the operation registry declares. A governed operation
//! carries its default list as data; a registry tool that is not governed
//! ships `no_approval`, except `orbit.auto_task.add` and
//! `orbit.auto_task.update`, which ship `leader_approval`. Resident writes
//! therefore run unchanged until the operator lists them, apart from those
//! two auto-task writes, which are held for leader approval by default.

use orbit_types::workflow::ConsensusList;
use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::governance::authorization::{
    GOVERNED_OPERATIONS, OperationSurface, PLUGIN_TOOL_READ_ONLY,
};
use crate::governance::operation::{Effect, OperationSpec};
use crate::governance::{
    agents, attention, auto_task, automation, codebase, decision, drain, evolution, experiment,
    friction, memory, notice, resident, search, task, workflow, workspace_claim,
};

/// Named inputs of builtin tools that have no registry spec.
const UNSPECIFIED_TOOL_INPUTS: &[(&str, &[&str])] = &[
    (
        "orbit.pipeline.invoke",
        &["job_name", "priority", "workspace", "default_input"],
    ),
    ("orbit.pipeline.cancel", &["run_id", "confirm", "workspace"]),
    (
        "orbit.config.set",
        &["key", "value", "old_value", "workspace"],
    ),
];

/// An input that is not in the call but that core reads from the record the
/// call names, so a selector and the floor can match on it.
const DERIVED_INPUTS: &[(&str, &str)] = &[
    ("orbit.decision.answer", "gate"),
    ("decision answer", "gate"),
];

/// Named inputs of governed dashboard actions a selector may match.
const DASHBOARD_INPUTS: &[(&str, &[&str])] = &[("config.set", &["key"])];

/// One operation a consensus selector may name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsensusOperation {
    /// The operation id: a tool name, `"<command> <subcommand>"` or a
    /// dashboard action.
    pub id: &'static str,
    /// The list it lands in when no configured selector names it.
    pub default_list: ConsensusList,
    /// Whether the operation only reads. Reads are never classified.
    pub reads: bool,
    /// Canonical input names a selector may match, each with its aliases.
    pub inputs: BTreeMap<&'static str, &'static [&'static str]>,
}

impl ConsensusOperation {
    /// The canonical name of `input`, when it is an input or an alias of one.
    pub fn canonical_input(&self, input: &str) -> Option<&'static str> {
        self.inputs
            .iter()
            .find(|(name, aliases)| **name == input || aliases.contains(&input))
            .map(|(name, _)| *name)
    }
}

struct SpecOperation {
    id: &'static str,
    reads: bool,
    inputs: BTreeMap<&'static str, &'static [&'static str]>,
}

/// Every operation a consensus selector may name, in id order.
pub fn consensus_operations() -> &'static [ConsensusOperation] {
    static CATALOGUE: OnceLock<Vec<ConsensusOperation>> = OnceLock::new();
    CATALOGUE.get_or_init(build)
}

/// The catalogue entry for `id`.
pub fn consensus_operation(id: &str) -> Option<&'static ConsensusOperation> {
    consensus_operations()
        .iter()
        .find(|operation| operation.id == id)
}

/// Whether `name` is derived for `operation`: core reads it from the record
/// the call names, so caller input must never supply it.
pub fn is_derived_input(operation: &str, name: &str) -> bool {
    DERIVED_INPUTS.contains(&(operation, name))
}

fn from_specs<V: 'static>(specs: &'static [OperationSpec<V>], into: &mut Vec<SpecOperation>) {
    into.extend(specs.iter().map(|spec| {
        SpecOperation {
            id: spec.tool_name,
            reads: spec.effect == Effect::Read,
            inputs: spec
                .wire_params()
                .map(|param| (param.name, param.aliases))
                .collect(),
        }
    }));
}

fn registry_operations() -> Vec<SpecOperation> {
    let mut specs = Vec::new();
    from_specs(agents::AGENTS_OPERATIONS, &mut specs);
    from_specs(attention::ATTENTION_OPERATIONS, &mut specs);
    from_specs(auto_task::AUTO_TASK_OPERATIONS, &mut specs);
    from_specs(automation::AUTOMATION_OPERATIONS, &mut specs);
    from_specs(codebase::CODEBASE_OPERATIONS, &mut specs);
    from_specs(decision::DECISION_OPERATIONS, &mut specs);
    from_specs(drain::DRAIN_OPERATIONS, &mut specs);
    from_specs(evolution::EVOLUTION_OPERATIONS, &mut specs);
    from_specs(experiment::EXPERIMENT_OPERATIONS, &mut specs);
    from_specs(friction::FRICTION_OPERATIONS, &mut specs);
    from_specs(memory::MEMORY_OPERATIONS, &mut specs);
    from_specs(notice::NOTICE_OPERATIONS, &mut specs);
    from_specs(resident::RESIDENT_OPERATIONS, &mut specs);
    from_specs(search::SEARCH_OPERATIONS, &mut specs);
    from_specs(task::TASK_OPERATIONS, &mut specs);
    from_specs(workflow::WORKFLOW_OPERATIONS, &mut specs);
    from_specs(workspace_claim::WORKSPACE_CLAIM_OPERATIONS, &mut specs);
    specs
}

fn build() -> Vec<ConsensusOperation> {
    let mut specs = registry_operations();
    let mut catalogue: BTreeMap<&'static str, ConsensusOperation> = BTreeMap::new();
    for governed in GOVERNED_OPERATIONS {
        let spec = specs
            .iter()
            .position(|spec| governed.surface == OperationSurface::Tool && spec.id == governed.id)
            .map(|index| specs.swap_remove(index));
        let mut inputs = spec
            .as_ref()
            .map(|spec| spec.inputs.clone())
            .unwrap_or_default();
        let named = match governed.surface {
            OperationSurface::Tool => UNSPECIFIED_TOOL_INPUTS,
            OperationSurface::Dashboard => DASHBOARD_INPUTS,
            OperationSurface::CliCommand => &[],
        };
        for (id, names) in named {
            if *id == governed.id {
                inputs.extend(names.iter().map(|name| (*name, &[] as &[&str])));
            }
        }
        catalogue.insert(
            governed.id,
            ConsensusOperation {
                id: governed.id,
                default_list: governed.consensus,
                reads: governed.id == PLUGIN_TOOL_READ_ONLY.id
                    || spec.is_some_and(|spec| spec.reads),
                inputs,
            },
        );
    }
    for spec in specs {
        catalogue
            .entry(spec.id)
            .or_insert_with(|| ConsensusOperation {
                id: spec.id,
                default_list: if matches!(spec.id, "orbit.auto_task.add" | "orbit.auto_task.update")
                {
                    ConsensusList::LeaderApproval
                } else {
                    ConsensusList::NoApproval
                },
                reads: spec.reads,
                inputs: spec.inputs,
            });
    }
    for (id, input) in DERIVED_INPUTS {
        if let Some(operation) = catalogue.get_mut(id) {
            operation.inputs.insert(input, &[]);
        }
    }
    catalogue.into_values().collect()
}
