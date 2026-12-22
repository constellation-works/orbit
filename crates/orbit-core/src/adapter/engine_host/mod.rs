//! Adaptation between `orbit-engine` callbacks and Core operations.

pub(crate) mod actions;
mod automation;
mod runtime_host;

pub use runtime_host::EngineHost;
