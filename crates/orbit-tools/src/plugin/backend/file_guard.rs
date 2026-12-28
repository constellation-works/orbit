use super::*;

/// The host's check that a plugin's folder still holds the files its grant
/// was given for. The runtime owns the record it compares with.
pub trait PluginFileGuard: Send + Sync {
    /// The digest the folder was granted with, or `None` for a grant that
    /// recorded none. `Err` refuses the call and names both digests.
    fn verify(&self, spec: &PluginBackendSpec) -> Result<Option<String>, OrbitError>;
}

/// The guard of an installed plugin; empty for a source tree that has no
/// grant (`orbit plugin test`, `orbit plugin validate`).
#[derive(Clone, Default)]
pub struct PluginFileGuardRef(pub Option<Arc<dyn PluginFileGuard>>);

impl fmt::Debug for PluginFileGuardRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PluginFileGuardRef")
            .field("guarded", &self.0.is_some())
            .finish()
    }
}

/// Operational state, outside a backend's declarative identity: two specs
/// differ only in whether they are guarded.
impl PartialEq for PluginFileGuardRef {
    fn eq(&self, other: &Self) -> bool {
        self.0.is_some() == other.0.is_some()
    }
}

impl PluginBackendSpec {
    /// Compare the plugin's folder with its grant, now.
    pub(crate) fn verify_files(&self) -> Result<Option<String>, OrbitError> {
        match &self.file_guard.0 {
            Some(guard) => guard.verify(self),
            None => Ok(None),
        }
    }
}
