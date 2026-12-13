use std::sync::Arc;

use super::{Command, Operation};
use crate::runtime::host_resource::profile::ProfileSet;

impl<'a> Command<'a, Arc<ProfileSet>> {
    /// Read resource profiles.
    pub fn profiles() -> Self {
        Self::new(
            Operation::command("run", "profiles")
                .target(Some("host"), Some("resource_profiles".into())),
            move |core| core.runtime().host().resource_profiles(),
        )
    }
}
