//! Canonical key names and mode parsers for consolidated configuration families.

use orbit_common::OrbitError;

/// Worker containment mode: `off`, `warn` or `strict`.
pub(crate) const WORKER_CONTAINMENT_KEY: &str = "machine.worker_containment";

/// `machine.worker_containment`: how detached pipeline workers are bounded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkerContainmentMode {
    /// Launch workers in the caller's cgroup.
    Off,
    /// Launch each worker in its own scope, or in the caller's cgroup with a
    /// warning when no user manager is reachable (the default).
    Warn,
    /// Refuse a launch that cannot get its own scope.
    Strict,
}

impl WorkerContainmentMode {
    /// Every value `worker_containment` admits.
    pub const CHOICES: &'static [&'static str] = &["off", "warn", "strict"];

    /// The configured spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Strict => "strict",
        }
    }

    /// The mode a configured spelling names.
    pub fn parse(raw: &str) -> Result<Self, OrbitError> {
        match raw.trim() {
            "off" => Ok(Self::Off),
            "warn" => Ok(Self::Warn),
            "strict" => Ok(Self::Strict),
            other => Err(OrbitError::InvalidInput(format!(
                "{WORKER_CONTAINMENT_KEY} has invalid value '{other}'; expected one of: {}",
                Self::CHOICES.join(", ")
            ))),
        }
    }
}
