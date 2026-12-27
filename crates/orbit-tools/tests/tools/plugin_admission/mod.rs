//! Plugin admission through exported profiles and tool execution.

mod brokered;
mod confinement;
#[cfg(unix)]
mod masking;
#[cfg(unix)]
mod rotation;
mod state_isolation;
mod support;
mod write_files;
#[cfg(unix)]
mod write_folder;

use orbit_tools::plugin::PluginBackendSpec;
use orbit_tools::plugin::physical_with_missing_tail;
use orbit_types::plugin::{PluginFsPermissions, PluginGrant, PluginPermissions};
use std::path::Path;

use self::support::{context, spec};

fn fs_state_permissions() -> PluginPermissions {
    PluginPermissions {
        fs: PluginFsPermissions {
            read: vec![],
            write: vec!["{{plugin_state}}".into()],
            ..PluginFsPermissions::default()
        },
        ..PluginPermissions::default()
    }
}
