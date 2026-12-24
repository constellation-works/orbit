//! One sweep pass, split by phase.

mod admission;
mod maintenance;
mod run;

use chrono::Utc;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use crate::app::routine::loader::RoutineWorkspaceProvider;
use crate::runtime::host_signal::{HostSignalProbe, default_host_signal_probe};

pub use run::{record_failed_pass_start, run_sweep, run_sweep_pass, run_sweep_pass_timed};

/// What one sweep pass reads, and the clock and host probe it judges due work
/// against. Production builds it with [`SweepContext::production`]; a test
/// sets the instant or the probe it needs.
pub struct SweepContext<'a> {
    /// Entry snapshot for the scheduler store and clock child defaults.
    pub env: &'a orbit_common::EnvSnapshot,
    /// The global root. The sweep lock and the host's scheduler state live
    /// under it.
    pub global_root: &'a Path,
    /// Discovers this host's workspaces and hands back their runtimes.
    pub workspace_provider: &'a dyn RoutineWorkspaceProvider,
    /// Reports a pending host shutdown, which holds admission.
    pub host_signals: Arc<dyn HostSignalProbe>,
    /// The instant due work is judged at.
    pub now_utc: chrono::DateTime<Utc>,
}

impl<'a> SweepContext<'a> {
    /// The default context: this host's shutdown probe and the wall clock.
    #[must_use]
    pub fn production(
        env: &'a orbit_common::EnvSnapshot,
        global_root: &'a Path,
        workspace_provider: &'a dyn RoutineWorkspaceProvider,
    ) -> Self {
        Self {
            env,
            global_root,
            workspace_provider,
            host_signals: default_host_signal_probe(),
            now_utc: Utc::now(),
        }
    }
}

/// The clock, tick deadline and dry-run mode every phase of one pass reads.
#[derive(Clone, Copy)]
struct TickScope {
    deadline: Instant,
    now_utc: chrono::DateTime<Utc>,
    dry_run: bool,
}
