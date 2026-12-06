//! Legacy cursor projections; Store owns their file persistence.

pub use orbit_store::cursor_state_path;
pub use orbit_types::workflow::{AutoTaskCursor, AutoTaskCursorState};

/// Bind the workspace cursor store to its state file.
pub fn cursor_store(path: &std::path::Path) -> orbit_store::AutoTaskStore {
    orbit_store::AutoTaskStore::cursor_store(path)
}
