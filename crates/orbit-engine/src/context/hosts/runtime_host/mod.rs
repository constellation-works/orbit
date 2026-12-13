//! The unified capability boundary between the engine and its runtime.
//!
//! [`RuntimeHost`] composes the five required capabilities: [`RunLifecycle`],
//! [`ReviewGate`], [`HostEnvironment`], [`Dispatch`] and [`Recovery`].

mod dispatch;
mod environment;
mod lifecycle;
mod recovery;
mod review;

use std::sync::Arc;

use crate::context::RunSettings;

pub use dispatch::Dispatch;
pub use environment::HostEnvironment;
pub use lifecycle::RunLifecycle;
pub use recovery::Recovery;
pub use review::ReviewGate;

/// The single capability boundary between the job executor and its runtime.
///
/// Deterministic actions, task/run persistence, environment resolution, agent
/// dispatch, and audit/checkpoint hooks all cross this boundary exactly once.
/// Its five capability-group supertraits provide the required methods.
///
/// Every method is required, so a new capability fails to compile until the
/// production host answers it. Full dispatch and job execution compose the
/// capability traits through this bound.
pub trait RuntimeHost:
    RunLifecycle + ReviewGate + HostEnvironment + Dispatch + Recovery + Send + Sync
{
}

impl<T: RunLifecycle + ReviewGate + HostEnvironment + Dispatch + Recovery> RuntimeHost for T {}

/// The run's resolved settings, held by the host for the run's life.
///
/// Composition resolves [`RunSettings`] once, when it builds the host for a
/// run, and the engine shares that value instead of asking the host to
/// resolve configuration at every read. Each field is fixed for the run's
/// life; an answer that can change during a run, or whose resolution does
/// work, is a [`HostEnvironment`] method instead. It is a supertrait of
/// [`HostEnvironment`], so every bound that reads the environment can read
/// the settings.
pub trait RuntimeHostRunSettings: Send + Sync {
    /// The settings composition resolved when it built this host, shared
    /// rather than resolved again.
    fn run_settings(&self) -> Arc<RunSettings>;
}
