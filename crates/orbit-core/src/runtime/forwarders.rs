//! Functions that forward to the kernel methods a trait on [`OrbitRuntime`]
//! shadows.

use orbit_common::OrbitError;
use orbit_store::{InvocationQuery, InvocationRecord};
use orbit_types::record::OrbitEvent;
use orbit_types::task::HostOs;
use orbit_types::telemetry::ProviderLimitObservation;
use orbit_types::tool::WorkerInvocation;
use std::path::PathBuf;

use super::OrbitRuntime;

// These kernel methods share a name with a method of a trait this crate
// implements for `OrbitRuntime` (`RuntimeHost`, `PipelineRunHost`). Method
// calls find a trait method on `OrbitRuntime` before a kernel method behind
// `Deref`, so these functions keep such calls on the kernel method.
pub fn data_root(rt: &OrbitRuntime) -> PathBuf {
    rt.kernel.data_root()
}

pub fn host_os(rt: &OrbitRuntime) -> Option<HostOs> {
    rt.kernel.host_os()
}

pub fn invocation_records(
    rt: &OrbitRuntime,
    filter: InvocationQuery,
) -> Result<Vec<InvocationRecord>, OrbitError> {
    rt.kernel.invocation_records(filter)
}

pub fn pr_config(rt: &OrbitRuntime) -> &orbit_engine::PrConfig {
    rt.kernel.pr_config()
}

pub fn record_event(rt: &OrbitRuntime, event: OrbitEvent) -> Result<(), OrbitError> {
    rt.kernel.record_event(event)
}

pub fn record_provider_limit(
    rt: &OrbitRuntime,
    observation: &ProviderLimitObservation,
) -> Result<bool, OrbitError> {
    rt.kernel.record_provider_limit(observation)
}

pub fn review_baseline_commands(rt: &OrbitRuntime) -> &[String] {
    rt.kernel.review_baseline_commands()
}

/// The claim this process is bound to, for the engine's `RuntimeHost`
/// until the engine-host phase narrows that trait. Code in this crate asks
/// the role, the task access or the run's claim owner.
pub fn worker_invocation(rt: &OrbitRuntime) -> Option<&WorkerInvocation> {
    rt.kernel.run().claim_owner().map(|owner| owner.binding())
}

pub fn list_v2_audit_events(
    rt: &OrbitRuntime,
    filter: orbit_store::V2AuditEventFilter,
) -> Result<Vec<orbit_store::V2AuditEventRow>, OrbitError> {
    rt.kernel.list_v2_audit_events(filter)
}
