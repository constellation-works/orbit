mod args;
mod browser_kit;
mod execute;
mod report;

use orbit_types::workspace::WorkspaceCheckoutRole;
use std::path::PathBuf;

pub use args::WorkspaceInitArgs;

struct WorkspaceInitResult {
    id: String,
    name: String,
    root: PathBuf,
    orbit_dir: PathBuf,
    task_prefix: Option<String>,
    role: Option<WorkspaceCheckoutRole>,
    owner_machine_id: Option<String>,
}
