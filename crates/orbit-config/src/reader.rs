//! Configuration reads bound to the environment supplied by composition.

use orbit_common::{EnvSnapshot, OrbitError};
use std::path::{Path, PathBuf};

use crate::layering::{EffectiveConfig, load_effective_config};
use crate::{ConfigRoots, ConfigScope, ConfigStore, ResolvedConfig, WorkspaceInitMode};

/// A config reader whose environment defaults are isolated from later process
/// changes. Layer files and configured variable names are read when requested.
#[derive(Clone)]
pub struct ConfigReader {
    env: EnvSnapshot,
}

impl ConfigReader {
    /// Bind subsequent reads to the startup snapshot.
    pub fn from_startup(env: &EnvSnapshot) -> Self {
        Self { env: env.clone() }
    }

    /// Resolve the selected config layers.
    pub fn resolve_layers(&self, roots: &ConfigRoots) -> Result<ResolvedConfig, OrbitError> {
        ResolvedConfig::load(&self.env, roots)
    }

    /// Resolve the selected layers with value provenance.
    pub fn effective_config(&self, roots: &ConfigRoots) -> Result<EffectiveConfig, OrbitError> {
        load_effective_config(&self.env, roots)
    }

    /// Open one file for a scoped inspection or edit.
    pub fn open_config(
        &self,
        scope: ConfigScope,
        path: PathBuf,
    ) -> Result<ConfigStore, OrbitError> {
        ConfigStore::open(&self.env, scope, path)
    }

    /// Open a workspace file with the selected initialization mode.
    pub fn open_workspace_config(
        &self,
        path: PathBuf,
        global_config: &Path,
        init: WorkspaceInitMode,
    ) -> Result<ConfigStore, OrbitError> {
        ConfigStore::open_for_workspace_set(&self.env, path, global_config, init)
    }

    /// Cache identity for resolutions that may read dynamically named
    /// environment defaults.
    pub fn config_environment_hash(&self) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for (name, value) in self.env.vars() {
            for byte in format!("{name:?}={value:?};").bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        hash
    }
}
