//! Plugin admission through exported profiles and tool execution.

mod brokered;
mod confinement;
mod state_isolation;

mod write_files;

mod support;

#[cfg(unix)]
mod rotation;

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
