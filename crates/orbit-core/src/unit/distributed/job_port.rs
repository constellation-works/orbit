//! The distributed drain's adapters for crew-pool and job operations [ORB-17937].

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::TaskCoordination;
use orbit_store::contract::{AdmissionReceipt, DrainLeafOccupancy, LocalPullAdmission};
use orbit_types::workflow::ResourceThrottle;

use crate::OrbitRuntime;
use crate::app::run::JobDrainPort;
use crate::app::run::{
    ClaimedLeafStage, DrainClaimedLeaf, DrainEntryPoint, PullCrewWindow, PullLeafClaim,
    RefusedPullSettlement,
};
use crate::unit::crew_pool::CrewPoolDrainPort;
use crate::unit::crew_pool::HostProviderHold;

pub(crate) struct JobPort<'a>(pub(crate) &'a OrbitRuntime);

impl JobDrainPort for JobPort<'_> {
    fn admit_explicit_drain_entry(
        &self,
        entry_point: DrainEntryPoint,
        task_ids: &[String],
    ) -> Result<(), OrbitError> {
        super::entry::drain_entry_admission(self.0.host(), entry_point, task_ids)?
            .into_result()
            .map(|_| ())
    }

    fn drain_git_protection_preflight(&self) -> Result<(), OrbitError> {
        super::entry::preflight_git_protection(self.0.stored())
    }

    fn admission_throttle(&self) -> Option<ResourceThrottle> {
        super::entry::admission_resource_throttle(self.0.host()).throttle
    }

    fn drain_claimed_leaves(
        &self,
        drain_run_id: &str,
    ) -> Result<Vec<DrainClaimedLeaf>, OrbitError> {
        super::settlement::pull_drain_claimed_leaves(self.0.stored(), drain_run_id)
    }

    fn run_pull_claim(&self, run_id: &str) -> Result<Option<PullLeafClaim>, OrbitError> {
        super::settlement::pull_leaf_claim(self.0.stored(), run_id)
    }

    fn drain_refused_settlements(
        &self,
        run_id: &str,
    ) -> Result<Vec<RefusedPullSettlement>, OrbitError> {
        super::settlement::pull_drain_refused_settlements(self.0.stored(), run_id)
    }

    fn drain_crew_window(&self, run_id: &str) -> Result<Option<PullCrewWindow>, OrbitError> {
        super::settlement::pull_drain_crew_window(self.0, run_id)
    }

    fn drain_pull_occupancy(&self, run_id: &str) -> Result<Option<DrainLeafOccupancy>, OrbitError> {
        super::settlement::pull_drain_occupancy(self.0.stored(), run_id)
    }

    fn drain_carried_admissions(
        &self,
        drain_run_id: &str,
    ) -> Result<Vec<LocalPullAdmission>, OrbitError> {
        super::settlement::pull_drain_admissions(self.0.stored(), drain_run_id)
    }

    fn handoff_completion_authority(&self) -> Option<String> {
        super::contract::owner_completion_authority(self.0.base())
    }

    fn owner_task_coordination(&self) -> Result<TaskCoordination, OrbitError> {
        super::serve::admission_claims(self.0.stored())
    }

    fn held_claimed_leaf_stage(
        &self,
        task_id: &str,
    ) -> Result<Option<(ClaimedLeafStage, String, String)>, OrbitError> {
        super::settlement::claimed_leaf_stage_for_task(self.0.stored(), task_id)
    }

    fn drain_pull_gate_drift(&self, drain_run_id: &str) -> Result<Option<String>, OrbitError> {
        super::follower::pull_gate_drift(self.0.stored(), drain_run_id)
    }
}

impl CrewPoolDrainPort for JobPort<'_> {
    fn host_provider_holds(&self, now: DateTime<Utc>) -> Vec<HostProviderHold> {
        super::host_provider_hold::standing_host_provider_holds(self.0.stored(), now)
    }

    fn claim_admission_receipt(&self, claim_id: &str) -> Result<AdmissionReceipt, OrbitError> {
        super::serve::claim_receipt(self.0.stored(), claim_id)
    }
}
