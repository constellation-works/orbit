use super::reliability::pipeline_reliability_sharing_reads;
use super::summary::aggregate;
use super::{Command, JobDefinitionReads, Operation};
use crate::app::run::JobRunListParams;
use crate::app::run::list_job_runs;

pub use super::reliability::{
    ActivityCount, ActivityRole, BucketGranularity, BucketOutcomeRow, JobOutcomeRow,
    JobRunReliability, MIN_CONFIDENT_SAMPLE, OutcomeCounts, Rate, RecoveryReliability,
    ReliabilityWindow, RuntimeReliability,
};
pub use super::summary::{
    DoubleReadSummary, KnowledgeCoverage, KnowledgeStatsSummary, RatioSummary, TokenInputSummary,
};
pub use orbit_runtime::run::cost::{
    ManagedExecutionCost, MetricsWindow, NormalizedTokenSummary, OrchestrationBucketKind,
    OrchestrationBucketSummary, OrchestrationModelSummary, OrchestrationSummary, TaskTokenSpend,
    TaskTokenTotals,
};

impl<'a> Command<'a, ManagedExecutionCost> {
    /// Read execution costs in the given window.
    pub fn cost(window: MetricsWindow) -> Self {
        Self::new(Operation::command("run", "cost"), move |core| {
            core.stored()?.managed_execution_cost(window)
        })
    }
}

impl<'a> Command<'a, Vec<Result<RuntimeReliability, crate::OrbitError>>> {
    /// Read each workspace in the submitted order, sharing job definition reads across the fleet.
    pub fn fleet_reliability(window: &'a ReliabilityWindow, others: &'a [&'a crate::Core]) -> Self {
        Self::new(Operation::command("run", "reliability"), move |first| {
            let definitions = JobDefinitionReads::default();
            Ok(super::port::fleet::read(first, others, |runtime| {
                pipeline_reliability_sharing_reads(runtime.host(), window, &definitions)
            }))
        })
    }
}

impl<'a> Command<'a, KnowledgeStatsSummary> {
    /// List up to `limit` recent job runs and aggregate their historical knowledge metrics.
    pub fn knowledge_metrics(limit: usize) -> Self {
        Self::new(
            Operation::dashboard_read("run", "knowledge-metrics"),
            move |core| {
                let runs = list_job_runs(
                    core.run()?,
                    JobRunListParams {
                        limit: Some(limit),
                        ..Default::default()
                    },
                )?;
                Ok(aggregate(&runs))
            },
        )
    }
}
