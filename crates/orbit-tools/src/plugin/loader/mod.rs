//! Read and validate one plugin directory.
//!
//! Fail closed per plugin (§4.9): every problem here is reported as a
//! [`PluginLoadError`] naming the manifest field, and the caller decides
//! whether that refuses `orbit plugin add` or registers the plugin inactive.

mod load;
mod model;
mod page;
mod validation;

use orbit_common::OrbitError;
use orbit_types::plugin::{
    FIRST_PARTY_PUBLISHER, MANIFEST_FILE_NAME, PluginExecutionKind, PluginManifest,
    PluginManifestError, PluginMcpScope, PluginTestFile, namespace_collides_with_tool,
    plugin_tool_name,
};
use orbit_types::tool::ToolParam;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::backend::{PluginBackendSpec, refuse_wildcard_write_folder, render_fs_roots};
use super::schema::{CompiledSchema, params_from_input_schema};

// Re-exported: `orbit-core` holds recorded plugin paths to the same physical
// resolution this module's guards use, and reaches it through this crate.
pub use self::load::*;
pub use self::model::*;
pub use self::page::{
    LoadedPluginPage, MAX_PLUGIN_PAGE_BYTES, MAX_PLUGIN_PAGE_FILES, MAX_PLUGIN_PAGE_NAME_BYTES,
    PluginPageBundle, PluginPageError, PluginPageFile, page_digest_diagnostic,
    plugin_pages_unchanged,
};
pub(crate) use self::validation::fs_write_file_covers;
pub use self::validation::*;
pub use orbit_common::fs::physical::physical_with_missing_tail;
