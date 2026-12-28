//! Immutable invocation records from one scan, indexed by their job run.

use orbit_store::contract::InvocationAccountingFact;
use std::collections::HashMap;

/// Keep scan order for aggregate readers and narrow unit attribution to
/// its own run without repeatedly walking every workspace invocation.
#[derive(Debug, Default)]
pub(in crate::app::agent) struct AgentInvocationFacts {
    records: Vec<InvocationAccountingFact>,
    by_run: HashMap<String, Vec<usize>>,
}

impl AgentInvocationFacts {
    /// All records in the order returned by the store.
    pub(in crate::app::agent) fn iter_invocations(
        &self,
    ) -> std::slice::Iter<'_, InvocationAccountingFact> {
        self.records.iter()
    }

    /// This run's records, retaining their original relative order. The
    /// records and index are built together and cannot be mutated apart.
    pub(in crate::app::agent) fn invocations_for_run(
        &self,
        run_id: &str,
    ) -> impl Iterator<Item = &InvocationAccountingFact> + Clone {
        self.by_run
            .get(run_id)
            .into_iter()
            .flatten()
            .map(|&index| &self.records[index])
    }
}

impl From<Vec<InvocationAccountingFact>> for AgentInvocationFacts {
    fn from(records: Vec<InvocationAccountingFact>) -> Self {
        let mut by_run: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, record) in records.iter().enumerate() {
            by_run.entry(fact_run_key(record)).or_default().push(index);
        }
        Self { records, by_run }
    }
}

/// Internal key for a follower run, disjoint from owner-local run IDs.
pub(in crate::app::agent) fn follower_run_key(machine: &str, run: &str) -> String {
    format!("follower:{}:{}{}", machine.len(), machine, run)
}

pub(in crate::app::agent) fn fact_run_key(fact: &InvocationAccountingFact) -> String {
    match &fact.follower_machine_id {
        Some(machine) => follower_run_key(machine, &fact.job_run_id),
        None => fact.job_run_id.clone(),
    }
}
