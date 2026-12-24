//! Whose stores this process reads, when they are not its own.

use std::path::{Path, PathBuf};

/// The process that owns the stores under this process's roots. Where there
/// is one, this process opens every store write-free, initializes and
/// migrates nothing, installs no log file, and reports to that host what it
/// ran or refused instead of writing an audit row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreHost {
    /// The host of the agent's run this process runs inside, reached through
    /// the run's broker at this socket.
    RunBroker(PathBuf),
    /// The host that spawned the confined plugin backend this process
    /// descends from, reached through the backend's host route.
    PluginHost,
}

impl StoreHost {
    /// The host that owns the stores under `global_root`, or `None` when
    /// this process owns them itself. This is the one place that is decided.
    ///
    /// A confined plugin backend's descendant is told by the callback
    /// credential its host wrote ([`orbit_tools::plugin::confined_callback_holder`]),
    /// never by its environment. A process beside a run's broker is told by
    /// the broker address its environment carries.
    pub fn of(env: &orbit_common::EnvSnapshot, global_root: &Path) -> Option<Self> {
        if orbit_tools::plugin::confined_callback_holder(env, global_root) {
            return Some(Self::PluginHost);
        }
        if cfg!(not(unix)) {
            return None;
        }
        env.orbit_plugin_broker()
            .map(|socket| Self::RunBroker(PathBuf::from(socket)))
    }
}
