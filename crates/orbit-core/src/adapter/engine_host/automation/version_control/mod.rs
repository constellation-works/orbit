//! Adapters for version control operations.

mod command;
mod forge;
mod git;

use crate::adapter::engine_host::EngineHost;
use crate::runtime::Role;

impl EngineHost<'_> {
    /// Local integration and forge merge both require an owner checkout.
    /// New process roles must make an explicit choice here.
    pub(in crate::adapter::engine_host) fn has_owner_checkout(&self) -> bool {
        match self.forge_store().base().role() {
            Role::Operator | Role::DrainOwner => true,
            Role::Worker(_) | Role::Replica { .. } => false,
        }
    }
}
