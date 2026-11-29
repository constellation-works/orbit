//! Path-lease operations (`docs/design/path-leases`): request, renew,
//! expand, release, show, list, check and notices over the lease rows the
//! reservation store keeps.
//!
//! A lease is held by a principal (a person or an agent), never by a task.
//! Advisory leases are always granted and block nothing; a hard lease is
//! granted only when no selector of its hard surface overlaps a task context
//! lock, a task reservation or another hard lease. An overlapping hard
//! request waits in the lease queue (`queue`), holding nothing, unless it
//! asked `wait = false`, which refuses it with the holders named.
//!
//! Over SSH the principal class and its policy ceilings are attribution
//! plus a guard, not a security boundary. A lease token is bounded further:
//! its principal's active leases, each lease's selectors, and the size of
//! every answer it gets (see `TOKEN_MAX_ACTIVE_LEASES`).

mod admission;
mod holder;
mod input;
mod lifetime;
mod operation;
mod queue;
mod request;
mod response;

pub use crate::base::config::lease_policy::{
    LEASE_AGING_MINUTES, LEASE_DEFAULT_MODE, LEASE_HARD_ALLOWED_AGENT, LEASE_HARD_ALLOWED_HUMAN,
    LEASE_MAX_PRIORITY_AGENT, LEASE_MAX_PRIORITY_HUMAN, LeasePolicy, PATH_LEASES_ENABLED,
    lease_principal_class,
};
pub use admission::{LeaseTokenGrant, record_lease_intake_audit};
pub use lifetime::sweep_lease_lifetimes;
pub use operation::{check, list, notices, release, renew, renew_with_token, show};
pub use orbit_store::contract::{LeasePrincipalClass, LeasePriority};
pub use queue::{prepare_expand, prepare_expand_with_token};
pub use request::{prepare_request, prepare_request_with_token};

#[cfg(feature = "test-support")]
pub use crate::base::config::lease_policy::install_test_lease_policy;
