//! The distributed owner's side of the review-owned port [ORB-17939].

use orbit_store::contract::AdmissionShipContract;

use crate::OrbitRuntime;
use crate::app::review::ReviewDistributedPort;

pub(crate) struct ReviewPort<'a>(pub(crate) &'a OrbitRuntime);

impl ReviewDistributedPort for ReviewPort<'_> {
    fn owner_delivery_ship(&self) -> AdmissionShipContract {
        super::contract::owner_ship_contract(self.0)
    }

    fn drain_owner_machine(&self) -> Option<String> {
        super::contract::distributed_owner_machine_id(self.0.stored())
    }
}
