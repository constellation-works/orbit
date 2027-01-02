//! Host-owned plugin secrets: the values behind a manifest's `spec.secrets`
//! (design `docs/design/plugins/2_design.md` §3, "Plugin secrets").
//!
//! On Unix, one file per plugin, `<global_root>/state/plugin-secrets/<ns>.json`,
//! has mode `0600` in a `0700` directory. The tree is on the plugin sandbox's
//! unreadable list ([`orbit_tools::plugin::PLUGIN_SECRET_STORE_DIR`]) with
//! nothing granted back, so no plugin child reads it — the host reads a value
//! and hands it over. There is no OS keychain backend: one file store keeps the
//! same semantics on every host, and compare-and-swap needs a single lock
//! around read-modify-write that a keychain API does not offer.
//!
//! Where a file cannot be restricted to its owner, no write may put a value in
//! place: storing one is refused before anything is created, and so is a
//! deletion that would save the plugin's remaining values again. Reading,
//! listing and deleting a plugin's whole file still work.
//!
//! Every write replaces the file with a rename, so a reader never sees half a
//! write, and holds the plugin's lock file for the read-modify-write, so two
//! writers cannot both win a compare-and-swap. Each write stamps a fresh
//! random `version`: opaque, never reused, so a caller holding a version from
//! before a `rm` and `set` cannot mistake the new value for the one it read.

use orbit_common::OrbitError;
use orbit_common::fs::io::{
    FileLockGuard, FileLockOptions, acquire_exclusive_file_lock,
    atomic_write_private_text_no_follow, create_private_dir_chain, open_read_only_no_follow,
    sync_dir,
};
use orbit_common::security::token;
use orbit_types::plugin::{is_valid_namespace, is_valid_secret_name};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::paths::plugin_secret_store_dir;
use super::sandbox_mask::{not_visible, tree_masked};

const SECRET_FILE_SCHEMA_VERSION: u32 = 1;

/// Upper bound on one value. Generous for any token or key file, and small
/// enough that a mistaken pipe of a whole log is refused rather than stored.
pub const MAX_PLUGIN_SECRET_BYTES: usize = 64 * 1024;

/// A secret value. `Debug` never prints it, so a value cannot reach a log line
/// through a formatted struct; the one way out is [`Self::expose`].
#[derive(Clone, PartialEq, Eq)]
pub struct PluginSecretValue(String);

impl PluginSecretValue {
    /// Accept a value: non-empty, at most [`MAX_PLUGIN_SECRET_BYTES`], no NUL.
    /// The refusal never quotes the value.
    pub fn new(value: String) -> Result<Self, OrbitError> {
        if value.is_empty() {
            return Err(OrbitError::InvalidInput(
                "a secret value must not be empty".to_string(),
            ));
        }
        if value.len() > MAX_PLUGIN_SECRET_BYTES {
            return Err(OrbitError::InvalidInput(format!(
                "a secret value may be at most {MAX_PLUGIN_SECRET_BYTES} bytes"
            )));
        }
        if value.contains('\0') {
            return Err(OrbitError::InvalidInput(
                "a secret value must not contain a NUL byte".to_string(),
            ));
        }
        Ok(Self(value))
    }

    /// The value itself, for the one caller that delivers it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PluginSecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PluginSecretValue(<redacted>)")
    }
}

/// One stored secret with the version it was written at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSecret {
    pub value: PluginSecretValue,
    pub version: String,
    pub updated_at: String,
}

/// What may be shown about a stored secret: everything but the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSecretMetadata {
    pub name: String,
    pub version: String,
    pub updated_at: String,
}

/// The outcome of [`PluginSecretStore::compare_and_swap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSecretSwap {
    /// The expectation held and the new value is stored at `version`.
    Applied { version: String },
    /// Another write got there first; nothing was stored. `current` is the
    /// version now stored, or `None` when the secret is unset.
    Stale { current: Option<String> },
}

#[derive(Default, Serialize, Deserialize)]
struct SecretFile {
    schema_version: u32,
    plugin: String,
    #[serde(default)]
    secrets: BTreeMap<String, StoredSecret>,
}

/// Deliberately not `Debug`: this is the one struct that holds a raw value.
#[derive(Clone, Serialize, Deserialize)]
struct StoredSecret {
    value: String,
    version: String,
    updated_at: String,
}

impl StoredSecret {
    fn into_secret(self) -> PluginSecret {
        PluginSecret {
            value: PluginSecretValue(self.value),
            version: self.version,
            updated_at: self.updated_at,
        }
    }
}

/// The host's secret store under one global root.
#[derive(Debug, Clone)]
pub struct PluginSecretStore {
    dir: PathBuf,
    global_root: PathBuf,
    /// Whether this platform restricts the store's files to their owner. A
    /// field so that a test can take the refusal path on any platform.
    pub(super) owner_only_files: bool,
}

impl PluginSecretStore {
    /// The global root must already exist before a mutating operation.
    pub fn new(global_root: &Path) -> Self {
        Self {
            dir: plugin_secret_store_dir(global_root),
            global_root: global_root.to_path_buf(),
            owner_only_files: cfg!(unix),
        }
    }

    /// The stored value of `plugin`'s secret `name`, with its version.
    pub fn get(&self, plugin: &str, name: &str) -> Result<Option<PluginSecret>, OrbitError> {
        let mut file = self.read(plugin)?;
        Ok(file.secrets.remove(name).map(StoredSecret::into_secret))
    }

    /// Every stored secret of `plugin`, by name, without values.
    pub fn list(&self, plugin: &str) -> Result<Vec<PluginSecretMetadata>, OrbitError> {
        Ok(self
            .read(plugin)?
            .secrets
            .into_iter()
            .map(|(name, secret)| PluginSecretMetadata {
                name,
                version: secret.version,
                updated_at: secret.updated_at,
            })
            .collect())
    }

    /// Store `value` whatever is there now; the operator's `set`. Returns the
    /// new version.
    pub fn put(
        &self,
        plugin: &str,
        name: &str,
        value: &PluginSecretValue,
    ) -> Result<String, OrbitError> {
        match self.swap(plugin, name, value, None)? {
            PluginSecretSwap::Applied { version } => Ok(version),
            PluginSecretSwap::Stale { .. } => Err(OrbitError::Execution(
                "an unconditional secret write reported a stale version".to_string(),
            )),
        }
    }

    /// Store `value` only if the secret is still at `expected_version`
    /// (`None`: only if it is unset). The check and the write happen under
    /// the plugin's lock, so of two writers expecting one version exactly one
    /// is applied.
    pub fn compare_and_swap(
        &self,
        plugin: &str,
        name: &str,
        value: &PluginSecretValue,
        expected_version: Option<&str>,
    ) -> Result<PluginSecretSwap, OrbitError> {
        self.swap(plugin, name, value, Some(expected_version))
    }

    /// Delete one secret. `Ok(false)` when it was not set.
    pub fn remove(&self, plugin: &str, name: &str) -> Result<bool, OrbitError> {
        let lock = self.lock(plugin)?;
        let mut file = self.read(plugin)?;
        let removed = file.secrets.remove(name).is_some();
        if removed {
            self.write(plugin, file, &lock)?;
        } else {
            lock.sync_created_dirs()?;
        }
        Ok(removed)
    }

    /// Delete every secret `plugin` has, returning their names.
    pub fn remove_all(&self, plugin: &str) -> Result<Vec<String>, OrbitError> {
        self.retain(plugin, |_| false)
    }

    /// Keep only the secrets `keep` accepts, returning the names removed.
    pub fn retain(
        &self,
        plugin: &str,
        keep: impl Fn(&str) -> bool,
    ) -> Result<Vec<String>, OrbitError> {
        let lock = self.lock(plugin)?;
        let mut file = self.read(plugin)?;
        let removed: Vec<String> = file
            .secrets
            .keys()
            .filter(|name| !keep(name))
            .cloned()
            .collect();
        if removed.is_empty() {
            lock.sync_created_dirs()?;
            return Ok(removed);
        }
        for name in &removed {
            file.secrets.remove(name);
        }
        self.write(plugin, file, &lock)?;
        Ok(removed)
    }

    /// `expected`: `None` writes unconditionally; `Some(v)` requires the
    /// stored version to be `v` (`Some(None)`: requires it unset).
    fn swap(
        &self,
        plugin: &str,
        name: &str,
        value: &PluginSecretValue,
        expected: Option<Option<&str>>,
    ) -> Result<PluginSecretSwap, OrbitError> {
        if !is_valid_secret_name(name) {
            return Err(OrbitError::InvalidInput(format!(
                "'{name}' is not a valid secret name"
            )));
        }
        // Before the lock, which creates the store's directories.
        if !self.owner_only_files {
            return Err(OrbitError::PolicyDenied(
                "plugin secrets cannot be stored on Windows yet because Orbit cannot restrict \
                 the file to its owner there"
                    .to_string(),
            ));
        }
        let lock = self.lock(plugin)?;
        let mut file = self.read(plugin)?;
        let current = file.secrets.get(name).map(|secret| secret.version.clone());
        if let Some(expected) = expected
            && current.as_deref() != expected
        {
            lock.sync_created_dirs()?;
            return Ok(PluginSecretSwap::Stale { current });
        }
        let version = fresh_version()?;
        file.secrets.insert(
            name.to_string(),
            StoredSecret {
                value: value.expose().to_string(),
                version: version.clone(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        );
        self.write(plugin, file, &lock)?;
        Ok(PluginSecretSwap::Applied { version })
    }

    fn file_path(&self, plugin: &str) -> Result<PathBuf, OrbitError> {
        if !is_valid_namespace(plugin) {
            return Err(OrbitError::InvalidInput(format!(
                "'{plugin}' is not a valid plugin namespace"
            )));
        }
        Ok(self.dir.join(format!("{plugin}.json")))
    }

    fn lock(&self, plugin: &str) -> Result<SecretLock, OrbitError> {
        let path = self.file_path(plugin)?.with_extension("lock");
        self.refuse_unusable_dir()?;
        // The root is provisioned independently: creating it here would require
        // opening its parent, which may be traverse-only.
        if !self.global_root.is_dir() {
            return Err(OrbitError::Io(format!(
                "plugin secret global root is not a directory: {}",
                self.global_root.display()
            )));
        }
        create_private_dir_chain(
            &self.global_root,
            Path::new(orbit_tools::plugin::PLUGIN_SECRET_STORE_DIR),
        )
        .map_err(|error| OrbitError::PolicyDenied(error.to_string()))?;
        let sync_dirs = self.dirs_to_sync();
        let guard =
            acquire_exclusive_file_lock(&path, "plugin secrets", FileLockOptions::default())
                .map_err(|error| OrbitError::Io(format!("lock {}: {error}", path.display())))?;
        #[cfg(test)]
        LOCK_OBSERVER.with(|slot| {
            if let Some(observer) = slot.borrow_mut().as_mut() {
                observer();
            }
        });
        Ok(SecretLock {
            _guard: guard,
            sync_dirs,
        })
    }

    /// Every writer publishes the whole chain up to the provisioned root.
    /// Existence alone cannot prove another initializer synced an entry.
    fn dirs_to_sync(&self) -> Vec<PathBuf> {
        let mut chain = vec![self.dir.clone()];
        let mut current = self.dir.as_path();
        while current != self.global_root {
            let Some(parent) = current.parent() else {
                break;
            };
            chain.push(parent.to_path_buf());
            current = parent;
        }
        chain
    }

    /// Only a file that does not exist reads as "nothing set". A masked or
    /// permission-denied store is refused: an empty `context.secrets` would
    /// send a backend into its "not configured" path. An existing store that
    /// drifted away from owner-only permissions is refused the same way.
    fn read(&self, plugin: &str) -> Result<SecretFile, OrbitError> {
        let path = self.file_path(plugin)?;
        self.refuse_unusable_dir()?;
        let mut handle = match open_read_only_no_follow(&path) {
            Ok(handle) => handle,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SecretFile {
                    schema_version: SECRET_FILE_SCHEMA_VERSION,
                    plugin: plugin.to_string(),
                    secrets: BTreeMap::new(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(not_visible("the plugin secret store"));
            }
            Err(error) => {
                return Err(OrbitError::Io(format!("open {}: {error}", path.display())));
            }
        };
        #[cfg(unix)]
        validate_opened_secret_file(&path, &handle)?;
        let mut raw = String::new();
        handle
            .read_to_string(&mut raw)
            .map_err(|error| OrbitError::Io(format!("read {}: {error}", path.display())))?;
        // A parse error from serde can quote the offending input, which here
        // is a value; report where the file is and nothing from inside it.
        let file: SecretFile = serde_json::from_str(&raw).map_err(|_| {
            OrbitError::Execution(format!(
                "{} is not a readable secret file; remove it and set the plugin's secrets again",
                path.display()
            ))
        })?;
        if file.schema_version != SECRET_FILE_SCHEMA_VERSION || file.plugin != plugin {
            return Err(OrbitError::Execution(format!(
                "{} does not hold schema {SECRET_FILE_SCHEMA_VERSION} secrets for plugin \
                 '{plugin}'",
                path.display()
            )));
        }
        Ok(file)
    }

    /// Replace the plugin's file with `file`, or delete it once it is empty.
    /// Called with the plugin's lock held.
    fn write(
        &self,
        plugin: &str,
        mut file: SecretFile,
        lock: &SecretLock,
    ) -> Result<(), OrbitError> {
        let path = self.file_path(plugin)?;
        if file.secrets.is_empty() {
            return match std::fs::remove_file(&path) {
                Ok(()) => sync_store_dir(&self.dir),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(OrbitError::Io(format!(
                    "remove {}: {error}",
                    path.display()
                ))),
            };
        }
        // The one place that publishes values, so no caller can miss this.
        if !self.owner_only_files {
            return Err(OrbitError::PolicyDenied(format!(
                "nothing was changed: saving the other secrets of plugin '{plugin}' again is not \
                 possible on Windows yet because Orbit cannot restrict the file to its owner \
                 there; to delete all of them, delete {} or remove the plugin",
                path.display()
            )));
        }
        file.schema_version = SECRET_FILE_SCHEMA_VERSION;
        file.plugin = plugin.to_string();
        let body = serde_json::to_string(&file)
            .map_err(|error| OrbitError::Execution(format!("serialize plugin secrets: {error}")))?;
        // Stages a file with Unix mode `0600` beside the old one (refusing a
        // symlinked destination leaf) and renames it over: a reader sees the
        // previous file or this one, and the value is never on disk under a
        // broader mode.
        #[cfg(test)]
        WRITE_OBSERVER.with(|slot| {
            if let Some(observer) = slot.borrow_mut().as_mut() {
                observer(&path);
            }
        });
        atomic_write_private_text_no_follow(&path, &body)
            .map_err(|error| OrbitError::Io(format!("write {}: {error}", path.display())))?;
        // The durable atomic write already synced the store directory after
        // rename. Sync only its ancestors here, so a concurrently created or
        // previously unsynced one cannot leave the file unreachable.
        for dir in lock.sync_dirs.iter().skip(1) {
            sync_store_dir(dir)?;
        }
        Ok(())
    }

    /// The store directory is host-owned; a link there would send every value
    /// wherever it points. Inside an agent sandbox the directory is masked,
    /// and nothing may be read or written through it. On Unix an existing
    /// directory that drifted away from owner-only ownership or permissions
    /// is refused before any value is loaded.
    fn refuse_unusable_dir(&self) -> Result<(), OrbitError> {
        // Validate the state component before inspecting the leaf, so an
        // intermediate symlink cannot redirect either a read or lock creation.
        for dir in self.dirs_to_sync().iter().rev().skip(1) {
            match std::fs::symlink_metadata(dir) {
                Ok(metadata) if metadata.is_dir() =>
                {
                    #[cfg(unix)]
                    if *dir == self.dir {
                        validate_secret_store_dir(dir, &metadata)?;
                    } else {
                        validate_secret_state_dir(dir, &metadata)?;
                    }
                }
                Ok(_) => {
                    return Err(OrbitError::PolicyDenied(format!(
                        "refusing the plugin secret store at {}: {} is not a plain directory",
                        self.dir.display(),
                        dir.display()
                    )));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Err(not_visible("the plugin secret store"));
                }
                Err(error) => {
                    return Err(OrbitError::Io(format!(
                        "inspect {}: {error}",
                        dir.display()
                    )));
                }
            }
        }
        if tree_masked(&self.dir) {
            return Err(not_visible("the plugin secret store"));
        }
        Ok(())
    }
}

/// A held plugin lock and the directories a write under it must sync.
struct SecretLock {
    _guard: FileLockGuard,
    sync_dirs: Vec<PathBuf>,
}

impl SecretLock {
    // A no-op can create the store while acquiring its lock.
    fn sync_created_dirs(&self) -> Result<(), OrbitError> {
        for dir in &self.sync_dirs {
            sync_store_dir(dir)?;
        }
        Ok(())
    }
}

#[cfg(test)]
type PathObserver = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    static LOCK_OBSERVER: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        std::cell::RefCell::new(None);
    static SYNC_OBSERVER: std::cell::RefCell<Option<PathObserver>> =
        std::cell::RefCell::new(None);
    static WRITE_OBSERVER: std::cell::RefCell<Option<PathObserver>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
pub(super) struct ScopedObserver<T: 'static> {
    slot: &'static std::thread::LocalKey<std::cell::RefCell<Option<T>>>,
    previous: Option<T>,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(test)]
impl<T> ScopedObserver<T> {
    fn new(
        slot: &'static std::thread::LocalKey<std::cell::RefCell<Option<T>>>,
        observer: T,
    ) -> Self {
        let previous = slot.with(|slot| slot.replace(Some(observer)));
        Self {
            slot,
            previous,
            _thread_bound: std::marker::PhantomData,
        }
    }
}

#[cfg(test)]
impl<T> Drop for ScopedObserver<T> {
    fn drop(&mut self) {
        self.slot.with(|slot| slot.replace(self.previous.take()));
    }
}

#[cfg(test)]
pub(super) fn observe_secret_lock(observer: Box<dyn FnMut()>) -> ScopedObserver<Box<dyn FnMut()>> {
    ScopedObserver::new(&LOCK_OBSERVER, observer)
}

#[cfg(test)]
pub(super) fn observe_secret_syncs(observer: PathObserver) -> ScopedObserver<PathObserver> {
    ScopedObserver::new(&SYNC_OBSERVER, observer)
}

#[cfg(test)]
pub(super) fn observe_secret_write(observer: PathObserver) -> ScopedObserver<PathObserver> {
    ScopedObserver::new(&WRITE_OBSERVER, observer)
}

fn sync_store_dir(path: &Path) -> Result<(), OrbitError> {
    #[cfg(test)]
    SYNC_OBSERVER.with(|slot| {
        if let Some(observer) = slot.borrow_mut().as_mut() {
            observer(path);
        }
    });
    sync_dir(path).map_err(|error| OrbitError::Io(format!("sync {}: {error}", path.display())))
}

#[cfg(unix)]
fn validate_secret_state_dir(dir: &Path, metadata: &std::fs::Metadata) -> Result<(), OrbitError> {
    use std::os::unix::fs::MetadataExt;

    // SAFETY: geteuid only queries the calling process's credentials.
    if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
        return Err(OrbitError::PolicyDenied(format!(
            "refusing the plugin secret store: {} must be owned and writable only by this user",
            dir.display()
        )));
    }
    Ok(())
}

/// On Unix, refuse an existing store directory that another user owns or
/// that other users can reach. Only an existing directory is checked: an
/// absent one reads as empty and is created with mode `0700` on write. The
/// diagnostic names the directory, never a secret value.
#[cfg(unix)]
fn validate_secret_store_dir(dir: &Path, metadata: &std::fs::Metadata) -> Result<(), OrbitError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    // SAFETY: `geteuid` only reads the calling process's credentials.
    let euid = unsafe { libc::geteuid() };
    if metadata.uid() != euid {
        return Err(OrbitError::PolicyDenied(format!(
            "refusing the plugin secret store at {}: it is owned by uid {}, not this host \
             (uid {euid})",
            dir.display(),
            metadata.uid()
        )));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(OrbitError::PolicyDenied(format!(
            "refusing the plugin secret store at {}: it has mode {mode:03o}, which other users \
             can access; on Unix it must be 0700",
            dir.display()
        )));
    }
    Ok(())
}

/// On Unix, refuse an opened secret file that is not a regular file, that
/// another user owns, or that other users can reach. The opened descriptor
/// is checked, so a swap between the pathname check and the open cannot
/// bypass it. The diagnostic names the file, never its contents.
#[cfg(unix)]
fn validate_opened_secret_file(path: &Path, handle: &std::fs::File) -> Result<(), OrbitError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let metadata = handle
        .metadata()
        .map_err(|error| OrbitError::Io(format!("inspect {}: {error}", path.display())))?;
    if !metadata.is_file() {
        return Err(OrbitError::PolicyDenied(format!(
            "refusing the plugin secret store file at {}: it is not a regular file",
            path.display()
        )));
    }
    // SAFETY: `geteuid` only reads the calling process's credentials.
    let euid = unsafe { libc::geteuid() };
    if metadata.uid() != euid {
        return Err(OrbitError::PolicyDenied(format!(
            "refusing the plugin secret store file at {}: it is owned by uid {}, not this host \
             (uid {euid})",
            path.display(),
            metadata.uid()
        )));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(OrbitError::PolicyDenied(format!(
            "refusing the plugin secret store file at {}: it has mode {mode:03o}, which other \
             users can access; on Unix it must be 0600",
            path.display()
        )));
    }
    Ok(())
}

/// 128 random bits as hex: opaque, and never repeated across writes.
fn fresh_version() -> Result<String, OrbitError> {
    token::random_hex(16)
}
