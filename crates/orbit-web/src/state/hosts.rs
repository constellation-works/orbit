//! The serving host's host file as a generation-swapped snapshot [ORB-14451].
//!
//! Settings › Hosts lists from the last valid load of `hosts.toml` under
//! the same rule as the workspace registry snapshot: each request `stat`s the files the load reads, reloads only when
//! one changed, and swaps in a new generation only when the load succeeds. A
//! file that fails to load leaves the last valid snapshot in place and is
//! reported beside it, so a bad hand edit becomes a banner, not an empty view.
//! Mutations never read this snapshot: they call the CLI's operations, which
//! load the file themselves and refuse a concurrent edit.

use axum::http::StatusCode;
use orbit_common::{Env, HostRegistryCode, OrbitError, RemoteToolCode, StorageLayer};
use orbit_registry::hosts::{
    HostRegistry, hosts_path, legacy_destinations_path, load_host_registry, validated_host_root,
};
use orbit_registry::machine_identity::CONFIG_TOML_FILE;
use serde::Serialize;

use super::*;

/// One published load of the host file.
pub(crate) struct HostSnapshot {
    pub(crate) generation: u64,
    pub(crate) registry: HostRegistry,
}

/// Why the newest host file did not load, in the CLI's error vocabulary.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct HostLoadError {
    pub(crate) code: HostApiErrorCode,
    pub(crate) message: String,
}

/// One request's view: the last valid snapshot, and the error of a newer file
/// that failed to load. Both absent only before the first load attempt.
pub(crate) struct PinnedHosts {
    pub(crate) snapshot: Option<Arc<HostSnapshot>>,
    pub(crate) load_error: Option<HostLoadError>,
}

/// `stat` identity of every file the load reads: the host file, the legacy
/// destinations file and the global `config.toml` holding `[machine]`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HostFileFingerprint([Option<(SystemTime, u64)>; 3]);

/// The last valid snapshot and the error of a newer failed file, published
/// together under one lock so a reader never splices a repaired snapshot
/// onto the error that preceded it.
#[derive(Default)]
struct PublishedHosts {
    snapshot: Option<Arc<HostSnapshot>>,
    load_error: Option<HostLoadError>,
}

pub(crate) struct HostFileState {
    global_root: PathBuf,
    published: Mutex<PublishedHosts>,
    /// Sampled before the last successful load; a failed load leaves it
    /// untouched so the next request retries.
    last_fingerprint: Mutex<Option<HostFileFingerprint>>,
    /// Serializes reloads so a swap and its error state change together.
    refresh_lock: Mutex<()>,
    generation_counter: AtomicU64,
    #[cfg(feature = "test-support")]
    gate_dir: Option<PathBuf>,
}

impl HostFileState {
    pub(crate) fn new(global_root: PathBuf, env: &Env) -> Self {
        #[cfg(not(feature = "test-support"))]
        let _ = env;
        Self {
            global_root,
            published: Mutex::new(PublishedHosts::default()),
            last_fingerprint: Mutex::new(None),
            refresh_lock: Mutex::new(()),
            generation_counter: AtomicU64::new(INITIAL_GENERATION),
            #[cfg(feature = "test-support")]
            gate_dir: env.orbit_test_hosts_publish_gate().map(PathBuf::from),
        }
    }

    /// Reload when a file the load reads has changed, then return the last
    /// valid snapshot and any newer load error as one view.
    pub(crate) fn pin(&self) -> PinnedHosts {
        if !self.is_current() {
            let _serialize = self
                .refresh_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !self.is_current() {
                self.reload();
            }
        }
        #[cfg(feature = "test-support")]
        gate_wait(self.gate_dir.as_deref(), "pin-after-reload");
        #[cfg(feature = "test-support")]
        gate_signal(self.gate_dir.as_deref(), "pin-read-attempted");
        let published = lock(&self.published);
        PinnedHosts {
            snapshot: published.snapshot.clone(),
            load_error: published.load_error.clone(),
        }
    }

    fn is_current(&self) -> bool {
        *lock(&self.last_fingerprint) == Some(self.fingerprint())
    }

    /// An unusable root has no fingerprint, so its load error is retried.
    fn fingerprint(&self) -> HostFileFingerprint {
        let Ok(root) = validated_host_root(&self.global_root) else {
            return HostFileFingerprint([None; 3]);
        };
        let stat = |path: PathBuf| {
            let metadata = std::fs::metadata(path).ok()?;
            Some((metadata.modified().ok()?, metadata.len()))
        };
        HostFileFingerprint([
            stat(hosts_path(&root)),
            stat(legacy_destinations_path(&root)),
            stat(root.join(CONFIG_TOML_FILE)),
        ])
    }

    fn reload(&self) {
        // Sampled before the read, so a rewrite during the load forces the
        // next request to reload rather than pairing new metadata with old data.
        let fingerprint = self.fingerprint();
        match validated_host_root(&self.global_root).and_then(|root| load_host_registry(&root)) {
            Ok(registry) => {
                let snapshot = HostSnapshot {
                    generation: self.generation_counter.fetch_add(1, Ordering::Relaxed),
                    registry,
                };
                {
                    let mut published = lock(&self.published);
                    published.snapshot = Some(Arc::new(snapshot));
                    // Held under the publication lock: a gated reader blocks
                    // here instead of seeing the new snapshot beside the
                    // error it replaces.
                    #[cfg(feature = "test-support")]
                    gate_wait(self.gate_dir.as_deref(), "publish-before-clear");
                    published.load_error = None;
                }
                *lock(&self.last_fingerprint) = Some(fingerprint);
            }
            Err(error) => {
                tracing::warn!(
                    root = %self.global_root.display(),
                    %error,
                    "host file failed to load; the dashboard keeps its last valid snapshot"
                );
                lock(&self.published).load_error = Some(HostLoadError {
                    code: HostApiErrorCode::from_orbit_error(&error),
                    message: error.to_string(),
                });
            }
        }
    }
}

/// The error code of every host and forward failure the dashboard reports,
/// in the CLI's vocabulary, so `/api/hosts/*`, `/api/forward/*` and workspace
/// registration answer `orbit host --json`'s typed refusals verbatim. The
/// wire spelling and HTTP status are decided here once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HostApiErrorCode {
    /// A refusal of the operator host registry.
    Registry(HostRegistryCode),
    HostConfiguration,
    InvalidInput,
    ForwardSocketUnavailable,
    UnreachableDestination,
    AmbiguousDestination,
    OutcomeUnknown,
    ProcessTimeout,
    ExecutionFailed,
    WorkspaceError,
    IoError,
    InternalError,
    CapabilityDenied,
    NotFound,
    /// A code a remote answered with that this dashboard does not decide on,
    /// kept as received.
    Remote(String),
}

impl HostApiErrorCode {
    /// Every registry code, so a received spelling parses to its variant.
    const REGISTRY: [HostRegistryCode; 12] = [
        HostRegistryCode::HostFileConflict,
        HostRegistryCode::HostExists,
        HostRegistryCode::HostNameConflict,
        HostRegistryCode::TaskPrefixConflict,
        HostRegistryCode::HostIsLocal,
        HostRegistryCode::HostTooOld,
        HostRegistryCode::HostIdentityMismatch,
        HostRegistryCode::UnknownHost,
        HostRegistryCode::HostInUse,
        HostRegistryCode::UnknownTaskPrefix,
        HostRegistryCode::TaskPrefixRemote,
        HostRegistryCode::OwnerUnreachable,
    ];

    /// The code for every error a host operation returns.
    pub(crate) fn from_orbit_error(error: &OrbitError) -> Self {
        match error {
            OrbitError::HostRegistry { code, .. } => Self::Registry(*code),
            OrbitError::HostConfiguration { .. } => Self::HostConfiguration,
            OrbitError::InvalidInput(_)
            | OrbitError::InvalidInputDiagnostic { .. }
            | OrbitError::UnknownWorkspaceSelector(_)
            | OrbitError::ClaimRefused { .. } => Self::InvalidInput,
            OrbitError::UnreachableDestination(_) => Self::UnreachableDestination,
            OrbitError::AmbiguousDestination(_) => Self::AmbiguousDestination,
            OrbitError::OutcomeUnknown { .. } => Self::OutcomeUnknown,
            OrbitError::RemoteTool { code, .. } => Self::from_remote(code),
            OrbitError::ProcessTimeout { .. } => Self::ProcessTimeout,
            OrbitError::Execution(_)
            | OrbitError::PrivateVcs(_)
            | OrbitError::ForgeUnavailable(_)
            | OrbitError::WorkflowEvidenceUnavailable(_)
            | OrbitError::ExecutionTimeout { .. } => Self::ExecutionFailed,
            OrbitError::WorkspaceError(_) => Self::WorkspaceError,
            OrbitError::Io(_)
            | OrbitError::StorageAccessDenied {
                layer: StorageLayer::Io,
                ..
            }
            | OrbitError::StorageLockBusy {
                layer: StorageLayer::Io,
                ..
            } => Self::IoError,
            _ => Self::InternalError,
        }
    }

    /// Parse a remote's code once: a spelling this dashboard decides on
    /// becomes its variant, any other stays [`Self::Remote`].
    fn from_remote(code: &RemoteToolCode) -> Self {
        match code {
            RemoteToolCode::InvalidInput => Self::InvalidInput,
            RemoteToolCode::HostConfiguration => Self::HostConfiguration,
            RemoteToolCode::NotFound => Self::NotFound,
            RemoteToolCode::CapabilityDenied => Self::CapabilityDenied,
            other => Self::from_wire(other.as_str()),
        }
    }

    fn from_wire(code: &str) -> Self {
        if let Some(registry) = Self::REGISTRY
            .into_iter()
            .find(|known| known.as_str() == code)
        {
            return Self::Registry(registry);
        }
        match code {
            "forward_socket_unavailable" => Self::ForwardSocketUnavailable,
            "unreachable_destination" => Self::UnreachableDestination,
            "ambiguous_destination" => Self::AmbiguousDestination,
            "outcome_unknown" => Self::OutcomeUnknown,
            "process_timeout" => Self::ProcessTimeout,
            "execution_failed" => Self::ExecutionFailed,
            "workspace_error" => Self::WorkspaceError,
            "io_error" => Self::IoError,
            "internal_error" => Self::InternalError,
            other => Self::Remote(other.to_string()),
        }
    }

    /// The snake_case wire spelling.
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Registry(code) => code.as_str(),
            Self::HostConfiguration => "host_configuration",
            Self::InvalidInput => "invalid_input",
            Self::ForwardSocketUnavailable => "forward_socket_unavailable",
            Self::UnreachableDestination => "unreachable_destination",
            Self::AmbiguousDestination => "ambiguous_destination",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::ProcessTimeout => "process_timeout",
            Self::ExecutionFailed => "execution_failed",
            Self::WorkspaceError => "workspace_error",
            Self::IoError => "io_error",
            Self::InternalError => "internal_error",
            Self::CapabilityDenied => "capability_denied",
            Self::NotFound => "not_found",
            Self::Remote(code) => code.as_str(),
        }
    }

    /// The HTTP status this code answers with.
    pub(crate) fn http_status(&self) -> StatusCode {
        match self {
            Self::Registry(code) => match code {
                HostRegistryCode::UnknownHost => StatusCode::NOT_FOUND,
                HostRegistryCode::HostExists
                | HostRegistryCode::HostNameConflict
                | HostRegistryCode::TaskPrefixConflict
                | HostRegistryCode::HostIsLocal
                | HostRegistryCode::HostInUse
                | HostRegistryCode::HostFileConflict
                | HostRegistryCode::HostIdentityMismatch
                | HostRegistryCode::HostTooOld => StatusCode::CONFLICT,
                HostRegistryCode::UnknownTaskPrefix
                | HostRegistryCode::TaskPrefixRemote
                | HostRegistryCode::OwnerUnreachable => StatusCode::INTERNAL_SERVER_ERROR,
            },
            Self::InvalidInput => StatusCode::BAD_REQUEST,
            Self::ForwardSocketUnavailable => StatusCode::FORBIDDEN,
            Self::AmbiguousDestination => StatusCode::CONFLICT,
            Self::UnreachableDestination | Self::OutcomeUnknown | Self::ProcessTimeout => {
                StatusCode::BAD_GATEWAY
            }
            Self::HostConfiguration
            | Self::ExecutionFailed
            | Self::WorkspaceError
            | Self::IoError
            | Self::InternalError
            | Self::CapabilityDenied
            | Self::NotFound
            | Self::Remote(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl Serialize for HostApiErrorCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Test-only gate directory (`ORBIT_TEST_HOSTS_PUBLISH_GATE`): a point is
/// active only when `<point>.armed` exists there. A waiting point records
/// `<point>.reached` and blocks until `<point>.release` appears; a signal
/// point only records `<point>.reached`. Inert unless the file test arms it.
/// Only builds with `test-support` compile it, so production builds ignore the
/// variable.
#[cfg(feature = "test-support")]
#[allow(
    clippy::disallowed_methods,
    reason = "test-gate marker file in a scratch directory; durability is irrelevant"
)]
fn gate_wait(gate_dir: Option<&Path>, point: &str) {
    let Some(dir) = gate_dir else { return };
    if !dir.join(format!("{point}.armed")).exists() {
        return;
    }
    let _ = std::fs::write(dir.join(format!("{point}.reached")), b"reached");
    let release = dir.join(format!("{point}.release"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !release.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[cfg(feature = "test-support")]
#[allow(
    clippy::disallowed_methods,
    reason = "test-gate marker file in a scratch directory; durability is irrelevant"
)]
fn gate_signal(gate_dir: Option<&Path>, point: &str) {
    let Some(dir) = gate_dir else { return };
    if dir.join(format!("{point}.armed")).exists() {
        let _ = std::fs::write(dir.join(format!("{point}.reached")), b"reached");
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
