//! Registry-aware runtime composition and workspace selection.

mod callback_workspace;
mod factory;
mod selection;

pub use callback_workspace::refuse_cli_callback_workspace;
pub use factory::{
    CliToolWorkspaceBinding, ConfigLayerStamp, RegisteredRuntimeFactory, RegisteredRuntimeStamp,
    ResolvedWorkspaceSelection, workspace_runtime_binding,
};
pub use selection::{
    PreOpenRoute, PreOpenWorkerBinding, global_root_for, replay_refusal, selector_looks_like_path,
};
