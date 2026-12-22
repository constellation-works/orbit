//! What completion may read while it observes a pull request.

use std::path::Path;

use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::vcs::pr::{ReadView, read_view};
use crate::executor::automation::vcs::worktree::Checkout;

/// The run's two readers, borrowed once for the whole completion. Neither can
/// write, so a poll cannot push, publish, merge or record anything through
/// them. Repairs, refreshes and merges bind their own capability when chosen.
pub(super) struct Observation<'a> {
    pub(super) checkout: Checkout<'a>,
    pub(super) pull_requests: ReadView<'a>,
}

impl<'a> Observation<'a> {
    /// A host that supplies no reader is read through this process's own Git
    /// and the private forge operations.
    pub(super) fn for_run<H: HostEnvironment + ?Sized>(
        host: &'a H,
        process_env: &'a dyn VcsEnvironment,
        workspace: &'a Path,
    ) -> Self {
        Self {
            checkout: Checkout::for_run(host, process_env, workspace),
            pull_requests: read_view(host),
        }
    }
}
