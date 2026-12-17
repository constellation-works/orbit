//! Registry-aware runtime factory: root and selector resolution (`resolve`),
//! runtime opening (`open`), and the shared stamp and selection types (`model`).

mod model;
mod open;
mod resolve;

pub use model::{
    CliToolWorkspaceBinding, ConfigLayerStamp, RegisteredRuntimeStamp, ResolvedWorkspaceSelection,
};
pub use resolve::workspace_runtime_binding;

/// Registry-aware runtime factory. Registered checkouts carry an explicit
/// Core workspace binding.
pub struct RegisteredRuntimeFactory;
