//! Functions that forward to the layer methods a trait on [`Run`](crate::runtime::Run) shadows.

use orbit_common::OrbitError;
use orbit_store::{InvocationQuery, InvocationRecord};
use orbit_types::record::OrbitEvent;
use orbit_types::task::HostOs;
use orbit_types::telemetry::ProviderLimitObservation;
use std::path::PathBuf;

use super::Base;
use crate::runtime::Stored;

// These layer methods share a name with a method of a trait this crate
// implements for `Run` or its engine host adapter (`RuntimeHost`,
// `PipelineRunHost`), so these functions keep such calls on the layer method.
pub fn data_root(rt: &Base) -> PathBuf {
    rt.data_root()
}

pub fn host_os(rt: &Base) -> Option<HostOs> {
    rt.host_os()
}

pub fn invocation_records(
    rt: &Stored,
    filter: InvocationQuery,
) -> Result<Vec<InvocationRecord>, OrbitError> {
    rt.invocation_records(filter)
}

pub fn pr_config(rt: &Base) -> &orbit_engine::PrConfig {
    rt.pr_config()
}

pub fn record_event(rt: &Base, event: OrbitEvent) -> Result<(), OrbitError> {
    rt.record_event(event)
}

pub fn record_provider_limit(
    rt: &Stored,
    observation: &ProviderLimitObservation,
) -> Result<bool, OrbitError> {
    rt.record_provider_limit(observation)
}

pub fn review_baseline_commands(rt: &Base) -> &[String] {
    rt.review_baseline_commands()
}

pub fn list_v2_audit_events(
    rt: &Stored,
    filter: orbit_store::V2AuditEventFilter,
) -> Result<Vec<orbit_store::V2AuditEventRow>, OrbitError> {
    rt.list_v2_audit_events(filter)
}

pub fn list_v2_audit_events_for_body_kind_crew(
    rt: &Stored,
    body_kind: &str,
    crew: &str,
    limit: Option<usize>,
) -> Result<Vec<orbit_store::V2AuditEventRow>, OrbitError> {
    rt.list_v2_audit_events_for_body_kind_crew(body_kind, crew, limit)
}
