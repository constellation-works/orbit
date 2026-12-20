//! Run-bound access to the forge. Only the audited owner route can merge.

mod transport;

use orbit_common::OrbitError;
use orbit_engine::pr;
use serde_json::Value;

use self::transport::Forge;
use crate::adapter::engine_host::EngineHost;
use crate::app::task::audited_private_vcs_merge;

impl EngineHost<'_> {
    pub(in crate::adapter::engine_host) fn can_merge_pull_requests(&self) -> bool {
        let role = self.forge_store().base().role();
        !role.is_replica() && !role.is_worker()
    }

    fn run_forge(&self, operation: &str, input: &Value) -> Result<Value, OrbitError> {
        let forge = Forge::new(self.forge_store().base().env(), operation, input);
        orbit_engine::run_private_vcs_operation(&forge, operation, input)
    }
}

impl pr::Reader for EngineHost<'_> {
    fn observe(&self, query: pr::StatusQuery<'_>) -> Result<pr::StatusAnswer, OrbitError> {
        let (operation, input) = query.into_operation();
        self.run_forge(operation, &input)
            .map(pr::StatusAnswer::from_response)
    }

    fn read(&self, query: pr::Query<'_>) -> Result<Value, OrbitError> {
        let (operation, input) = query.into_operation();
        self.run_forge(operation, &input)
    }
}

impl pr::Publisher for EngineHost<'_> {
    fn authorize(&self, publication: &pr::Publication) -> Result<(), OrbitError> {
        self.authorize_vcs_write(publication.operation(), None)
    }

    fn publish(&self, publication: pr::Publication) -> Result<Value, OrbitError> {
        let (operation, input) = publication.into_operation();
        self.authorize_vcs_write(operation, None)?;
        self.run_forge(operation, &input)
    }
}

impl pr::Merger for EngineHost<'_> {
    fn authorize(&self) -> Result<(), OrbitError> {
        if !self.can_merge_pull_requests() {
            return Err(OrbitError::JobValidation(
                "PR merge requires an owner merger".into(),
            ));
        }
        self.authorize_vcs_write(orbit_engine::PRIVATE_VCS_PR_MERGE, None)
    }

    fn merge(&self, request: pr::MergeRequest) -> Result<Value, OrbitError> {
        pr::Merger::authorize(self)?;
        let store = self.forge_store();
        let forge = Forge::new(
            store.base().env(),
            orbit_engine::PRIVATE_VCS_PR_MERGE,
            request.input(),
        );
        audited_private_vcs_merge(store, &forge, request.input())
    }
}
