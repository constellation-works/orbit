//! Capabilities for inspecting a checkout and publishing a validated branch.

use orbit_common::OrbitError;
use serde_json::Value;
use std::path::Path;

/// Local repository facts. Status preserves NULs and non-UTF-8 path bytes.
pub trait Reader: Send + Sync {
    fn revision(&self, workspace: &Path, reference: &str) -> Result<String, OrbitError>;
    fn status(&self, workspace: &Path) -> Result<Vec<u8>, OrbitError>;
}

/// A lease can require that the remote ref is absent.
pub enum Lease<'a> {
    None,
    Expect(Option<&'a str>),
}

/// Only the publication action constructs a push after its admission checks.
pub struct Push<'a> {
    pub(crate) workspace: &'a Path,
    pub(crate) branch: &'a str,
    pub(crate) expected_local_sha: Option<&'a str>,
    pub(crate) lease: Lease<'a>,
    pub(crate) forge_retry: Option<&'a Value>,
    pub(crate) run_id: Option<&'a str>,
}

impl<'a> Push<'a> {
    /// The caller's run when supplied. The adapter verifies its own binding.
    pub fn run_id(&self) -> Option<&'a str> {
        self.run_id
    }
}

/// Preserve the provider's retry evidence exactly in the step record.
pub struct PushResult {
    pub attempts: Value,
    pub waited_ms: Value,
}

/// The only remote change required by branch publication.
pub trait Writer: Send + Sync {
    fn push(&self, request: Push<'_>) -> Result<PushResult, OrbitError>;
}
