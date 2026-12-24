use orbit_common::fs::lock_mode::FootprintLockModes;
use orbit_common::storage::sqlite::{
    ObservationCurrency, apply_default_pragmas, open_private, pragma, sqlite_error,
    sqlite_store_error,
};
use orbit_common::text::unicode_lower;
use orbit_common::{OrbitError, StorageLayer};
use orbit_types::telemetry::incident::classify_failure;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, MAIN_DB, OpenFlags, Transaction, TransactionBehavior};
use std::collections::HashSet;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, ThreadId};

use super::ledger as schema;
use super::read_pool::{ReadGuard, ReadPool};
use crate::contract::ForwardCompatibleOpen;
use crate::driver::sqlite::commit_step;

/// SQL name of [`unicode_lower`]. The bundled SQLite `lower()` folds ASCII
/// only, so a query needle lowered in Rust would never match stored
/// non-ASCII text lowered in SQL.
pub(crate) const UNICODE_LOWER_SQL: &str = "orbit_unicode_lower";

/// What a refused observational open calls this database.
pub(super) const OBSERVED_STORE_NAME: &str = "host audit database";

/// Why a thread that holds a store's only connection is refused it again.
const NESTED_ACCESS: &str = "nested store access: this thread already holds the only connection \
     of this store, so waiting for it would never return; bind the first read's result and drop \
     that read before the next `Store::read` or `Store::write`, and inside `Store::write` read \
     through the transaction";

/// SQLite store handle: one writer connection behind a mutex (WAL permits a
/// single writer) plus a read-only connection pool so reads never queue
/// behind writes. See `crate::driver::sqlite::host::read_pool` for the pool shape.
#[derive(Clone)]
pub struct Store {
    /// The single writer connection. Every mutating statement and every
    /// transaction serializes here; lock scope is one method call, never
    /// held across unrelated I/O. Private to this driver so every production
    /// write passes through `Store::write`.
    conn: Arc<Mutex<Connection>>,
    /// The thread holding `conn`, tracked only when reads share it
    /// (`readers` is `None`). Shared across clones along with `conn`.
    holder: Arc<Mutex<Option<ThreadId>>>,
    /// Read pool for file-backed stores. `None` for in-memory stores, whose
    /// reads fall back to the writer connection (a second connection would
    /// see a different empty database).
    readers: Option<Arc<ReadPool>>,
    /// Set when this handle opened a database written by a newer orbit whose
    /// extra migrations are all additive (ORB-12434). The connection is
    /// pinned with `PRAGMA query_only=ON` and every write surface refuses
    /// before it reaches SQLite, so an older binary reads a newer store but
    /// never rewrites it.
    forward_compatible: Option<Arc<ForwardCompatibleOpen>>,
    /// The owner's `workflow.lock_modes`, which every footprint-overlap check
    /// this handle makes (reservations, claims, admission) applies. A handle
    /// opened without them treats every overlap as blocking.
    footprint_lock_modes: FootprintLockModes,
    /// `(workspace_id, files_root)` pairs whose one-time legacy friction import
    /// has already been verified complete on this store handle. Shared across
    /// clones so repeated reads skip the `friction_import_state` check.
    prepared_frictions: Arc<Mutex<HashSet<(String, PathBuf)>>>,
}

impl Store {
    /// Prove the store database is open-able *and writable by this binary*.
    ///
    /// Callers use this before work that must write (the pipeline worker's
    /// pre-claim pre-flight). A database newer than this binary opens read-only
    /// under the forward-compatibility contract (ORB-12434), which is not
    /// readiness for those callers — fail here rather than mid-run.
    /// Supported schemas must also pass a write-lock probe with rollback, so
    /// observational read-only opens cannot pass readiness.
    // A readiness probe opens its own handle; it hands none out.
    #[allow(clippy::disallowed_methods)]
    pub fn ensure_sqlite_store_ready(
        database: &std::path::Path,
    ) -> Result<(), orbit_common::OrbitError> {
        let store = Store::open(database)?;
        if let Some(forward) = store
            .forward_compatible_open()
            .filter(|forward| !forward.writable)
        {
            return Err(orbit_common::OrbitError::Migration(format!(
                "store database '{}' records {} version {} and this orbit binary supports {}, \
             so it opened read-only; work that writes needs a newer orbit",
                database.display(),
                forward.component,
                forward.state_version,
                forward.supported_version
            )));
        }
        store.check_writable()
    }
}

impl Store {
    /// File name of the host-global SQLite database inside Orbit's global root.
    pub const FILE_NAME: &'static str = super::FILE_NAME;

    pub fn open(path: &Path) -> Result<Self, OrbitError> {
        let opened = open_private(path)?;
        let conn = opened.connection;
        let read_only = opened.read_only;
        register_sql_functions(&conn)?;

        let mut forward_compatible = None;
        match schema::apply_schema_at_path(&conn, path) {
            Ok(compatibility) => forward_compatible = compatibility,
            Err(error) => {
                if read_only && error.is_readonly_or_access_failure() {
                    orbit_common::tracing::warn!(
                        target: "orbit.store.sqlite",
                        path = %path.display(),
                        currency = ?opened.currency,
                        error = %error,
                        "skipped schema migration while opening a store for observational reads"
                    );
                } else {
                    return Err(error);
                }
            }
        }
        // A newer database is writable by this binary only when every newer
        // migration keeps older writers safe. Otherwise pin the writer
        // connection read-only in SQLite itself so a write cannot reach the
        // file through any path that holds it.
        if forward_compatible
            .as_ref()
            .is_some_and(|forward: &ForwardCompatibleOpen| !forward.writable)
        {
            pragma::set(&conn, "query_only", &"ON").map_err(|error| {
                sqlite_error(
                    StorageLayer::Store,
                    &error,
                    format!(
                        "cannot pin '{}' read-only for a forward-compatible open: {error}",
                        path.display()
                    ),
                )
            })?;
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            holder: Arc::default(),
            readers: (!read_only).then(|| ReadPool::shared(path)),
            forward_compatible: forward_compatible.map(Arc::new),
            footprint_lock_modes: FootprintLockModes::default(),
            prepared_frictions: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    /// This handle with the owner's `workflow.lock_modes`, applied by every
    /// footprint-overlap check it makes.
    #[must_use]
    pub fn with_footprint_lock_modes(mut self, modes: FootprintLockModes) -> Self {
        self.footprint_lock_modes = modes;
        self
    }

    /// The lock modes this handle's footprint-overlap checks apply.
    pub fn footprint_lock_modes(&self) -> &FootprintLockModes {
        &self.footprint_lock_modes
    }

    /// Set when this handle opened a database newer than the binary
    /// supports, in additive-only read-only mode (ORB-12434).
    pub fn forward_compatible_open(&self) -> Option<&ForwardCompatibleOpen> {
        self.forward_compatible.as_deref()
    }

    /// The pool behind [`Self::read_connection`]; `None` when reads share the
    /// writer connection.
    pub(crate) fn reader_pool(&self) -> Option<&Arc<ReadPool>> {
        self.readers.as_ref()
    }

    /// Run the one-time friction import for `(workspace_id, files_root)` once
    /// across this handle and its clones. `prepare` returns `true` when the
    /// import check completed and can be memoized, or `false` when it should
    /// be retried on a later open. Returns whether the check has completed.
    pub(crate) fn prepare_friction_workspace_once(
        &self,
        workspace_id: &str,
        files_root: &Path,
        prepare: impl FnOnce() -> Result<bool, OrbitError>,
    ) -> Result<bool, OrbitError> {
        let mut prepared = self
            .prepared_frictions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let key = (workspace_id.to_string(), files_root.to_path_buf());
        if prepared.contains(&key) {
            return Ok(true);
        }
        let complete = prepare()?;
        if complete {
            prepared.insert(key);
        }
        Ok(complete)
    }

    /// The scoped refusal for a write attempted against a forward-compatible
    /// read-only handle: name the operation, not the whole workspace.
    fn refuse_forward_compatible_write(&self, operation: &str) -> Option<OrbitError> {
        let forward = self
            .forward_compatible
            .as_ref()
            .filter(|forward| !forward.writable)?;
        Some(OrbitError::Migration(format!(
            "cannot {operation}: this orbit binary supports {} version {} and the store records \
             version {}, so it was opened read-only; reads are served normally — upgrade orbit to \
             write to this store",
            forward.component, forward.supported_version, forward.state_version
        )))
    }

    /// Rebind this handle and all of its writer clones to the current files at
    /// `path`, then discard idle readers that may retain retired WAL identity.
    ///
    /// The runtime uses this at the external-provider return boundary. Those
    /// children can legitimately open the granted database and its sidecars;
    /// after they exit, completion accounting must use the authoritative path
    /// rather than a connection retained from before the child ran.
    pub fn refresh_file_connections(&self, path: &Path) -> Result<(), OrbitError> {
        // The fresh open below is writable and migrates, which an
        // observational handle must never become.
        let readers = self
            .readers
            .as_ref()
            .filter(|pool| !pool.is_observational())
            .ok_or_else(|| {
                OrbitError::Store(
                    "connection refresh requires a writable file-backed store".to_string(),
                )
            })?;

        {
            // Serialize before the fresh handle's write probe. Otherwise a
            // sibling transaction can exhaust SQLite's independent busy
            // timeout even though the shared writer would safely wait for it.
            let mut current = orbit_common::fs::lock_wait::mutex(&self.conn)
                .map_err(|e| OrbitError::Store(format!("mutex poisoned: {e}")))?;
            // The store reopens its own file to replace the writer.
            #[allow(clippy::disallowed_methods)]
            let fresh = Self::open(path)?;
            fresh.check_writable()?;
            let mut replacement = fresh
                .conn
                .lock()
                .map_err(|e| OrbitError::Store(format!("mutex poisoned: {e}")))?;
            std::mem::swap(&mut *current, &mut *replacement);
        }

        readers.clear_idle()?;
        self.prepared_frictions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        Ok(())
    }

    /// Open an existing database for an observational probe, without creating
    /// the database, applying migrations, or changing database pragmas. Use a fresh
    /// connection so a cached runtime handle cannot hide a replaced path. Reads
    /// get their own read-only connections from a pool private to this handle,
    /// so a slow read does not stall the others. A handle on static storage
    /// keeps to its one connection, because a reader opened later could see
    /// commits that one does not.
    pub fn open_read_only(path: &Path) -> Result<Self, OrbitError> {
        let opened = orbit_common::storage::sqlite::open_existing_store_read_only(
            path,
            OBSERVED_STORE_NAME,
        )?;
        register_sql_functions(&opened.connection)?;
        let readers =
            (opened.currency == ObservationCurrency::Live).then(|| ReadPool::observational(path));
        Ok(Self {
            conn: Arc::new(Mutex::new(opened.connection)),
            holder: Arc::default(),
            readers,
            forward_compatible: None,
            footprint_lock_modes: FootprintLockModes::default(),
            prepared_frictions: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    pub fn open_in_memory() -> Result<Self, OrbitError> {
        let conn = Connection::open_in_memory().map_err(sqlite_store_error)?;
        apply_default_pragmas(&conn)?;
        register_sql_functions(&conn)?;
        schema::apply_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            holder: Arc::default(),
            readers: None,
            forward_compatible: None,
            footprint_lock_modes: FootprintLockModes::default(),
            prepared_frictions: Arc::new(Mutex::new(HashSet::new())),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_transaction<T, F>(&self, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce(&mut StoreTx<'_>) -> Result<T, OrbitError>,
    {
        self.with_transaction_behavior(TransactionBehavior::Deferred, op)
    }

    /// Run `op` in one write transaction and commit it. When a reserved tool
    /// call holds an [`AuditStepScope`](commit_step::AuditStepScope)
    /// on this thread and `op` changed a row, the call's step is inserted in
    /// the same transaction first, naming the writer that called in.
    #[track_caller]
    pub(crate) fn with_transaction_behavior<T, F>(
        &self,
        behavior: TransactionBehavior,
        op: F,
    ) -> Result<T, OrbitError>
    where
        F: FnOnce(&mut StoreTx<'_>) -> Result<T, OrbitError>,
    {
        let writer = std::panic::Location::caller();
        if let Some(refusal) = self.refuse_forward_compatible_write("open a write transaction") {
            return Err(refusal);
        }
        let mut conn = self.lock_writer()?;

        let tx = conn
            .transaction_with_behavior(behavior)
            .map_err(sqlite_store_error)?;
        let changes_before = tx.total_changes();

        let mut store_tx = StoreTx {
            tx,
            lock_modes: self.footprint_lock_modes.clone(),
        };
        let result = op(&mut store_tx)?;
        if store_tx.tx.total_changes() != changes_before
            && let Some(execution_id) = commit_step::current()
        {
            commit_step::record_step(&store_tx.tx, &execution_id, writer)?;
        }
        store_tx.tx.commit().map_err(sqlite_store_error)?;

        Ok(result)
    }

    /// Lock the writer connection.
    ///
    /// Where reads share that connection (no reader pool), a thread that
    /// already holds it gets an error: the mutex is not re-entrant, so it
    /// would wait on itself forever. Another thread waits its turn.
    fn lock_writer(&self) -> Result<WriterGuard<'_>, OrbitError> {
        let holder = self.readers.is_none().then_some(&*self.holder);
        let current = thread::current().id();
        if holder.is_some_and(|holder| {
            *holder.lock().unwrap_or_else(PoisonError::into_inner) == Some(current)
        }) {
            return Err(OrbitError::Store(NESTED_ACCESS.to_string()));
        }
        let conn = orbit_common::fs::lock_wait::mutex(&self.conn)
            .map_err(|e| OrbitError::Store(format!("mutex poisoned: {e}")))?;
        if let Some(holder) = holder {
            *holder.lock().unwrap_or_else(PoisonError::into_inner) = Some(current);
        }
        Ok(WriterGuard { conn, holder })
    }

    /// Check out a read-only connection for a SELECT-shaped operation.
    ///
    /// File-backed stores hand out pooled reader connections
    /// (`query_only=ON`), so reads proceed concurrently with the writer and
    /// one thread may hold several.
    ///
    /// A store without a reader pool (in-memory, or a single-connection
    /// read-only open) locks the writer connection for the guard's life.
    /// There a thread must not nest reads: drop the first guard before the
    /// next read, and do not call this inside a [`Store::write`] closure.
    /// Either returns an error; a read from another thread waits.
    pub(crate) fn read_connection(&self) -> Result<ReadGuard<'_>, OrbitError> {
        match &self.readers {
            Some(pool) => {
                let (generation, connection) = pool.checkout()?;
                Ok(ReadGuard::pooled(generation, connection, pool))
            }
            None => Ok(ReadGuard::Writer(self.lock_writer()?)),
        }
    }

    /// Run a SELECT-shaped callback on Store's pooled read connection.
    ///
    /// File-backed stores provide a `query_only=ON` connection; in-memory
    /// stores use the writer connection because separate in-memory SQLite
    /// connections do not share state. Callers must therefore treat the
    /// connection as read-only on every backend and must not re-enter this
    /// Store from the callback.
    ///
    /// Tests receive `&mut` so they can install per-connection configuration
    /// (such as a `trace_v2` profile callback) on the pooled reader that
    /// `Store::read()` checks out; data access itself must stay read-only.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_read_connection<T, F>(&self, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce(&mut Connection) -> Result<T, OrbitError>,
    {
        let mut guard = self.read_connection()?;
        match &mut guard {
            ReadGuard::Pooled { conn, .. } => match conn.as_mut() {
                Some(reader) => op(reader),
                // The Option is only vacated inside Drop, after which no
                // read callback can run.
                None => unreachable!("pooled reader checked out"),
            },
            ReadGuard::Writer(writer) => op(writer),
        }
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) fn with_read_connection<T, F>(&self, op: F) -> Result<T, OrbitError>
    where
        F: FnOnce(&Connection) -> Result<T, OrbitError>,
    {
        let conn = self.read_connection()?;
        op(&conn)
    }

    /// Raw writer connection handle for SQLite test fixtures only.
    #[cfg(any(test, feature = "test-support"))]
    pub fn connection(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }

    /// Current schema version recorded in the migration ledger (0 when no
    /// versioned migration has run). Foundation for `orbit migrate` (P3.4).
    pub fn schema_version(&self) -> Result<u32, OrbitError> {
        let conn = self.read_connection()?;
        schema::current_schema_version(&conn)
    }

    /// All migrations recorded as applied in the `schema_meta` ledger,
    /// ordered by version ascending.
    pub fn applied_migrations(&self) -> Result<Vec<schema::AppliedMigration>, OrbitError> {
        let conn = self.read_connection()?;
        schema::applied_migrations(&conn)
    }

    /// Run `PRAGMA quick_check` (the fast subset of `integrity_check`).
    /// Returns `Ok(())` when SQLite reports `ok`; otherwise an
    /// [`OrbitError::Store`] listing the reported problems.
    pub fn quick_check(&self) -> Result<(), OrbitError> {
        let conn = self.read_connection()?;
        let mut stmt = conn
            .prepare("PRAGMA quick_check")
            .map_err(|e| sqlite_error(StorageLayer::Store, &e, format!("quick_check: {e}")))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| sqlite_error(StorageLayer::Store, &e, format!("quick_check: {e}")))?
            .collect::<Result<Vec<String>, _>>()
            .map_err(|e| sqlite_error(StorageLayer::Store, &e, format!("quick_check: {e}")))?;
        if rows.len() == 1 && rows[0] == "ok" {
            return Ok(());
        }
        Err(OrbitError::Store(format!(
            "quick_check reported problems: {}",
            rows.join("; ")
        )))
    }

    /// Probe the current database path without creating or migrating it.
    /// A fresh read-write connection detects replaced paths and must acquire
    /// the write lock; cached handles and read-only opens cannot prove readiness.
    pub fn check_path_writable(path: &Path) -> Result<(), OrbitError> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(sqlite_store_error)?;
        conn.busy_timeout(std::time::Duration::from_secs(1))
            .map_err(sqlite_store_error)?;
        check_connection_writable(&conn)
    }

    /// True when this handle can never persist a write: the database was
    /// opened observationally (read-only mount, unwritable file, or an
    /// explicit read-only open) or pinned read-only by a forward-compatible
    /// open. Cheap and non-mutating, unlike [`Store::check_writable`], so
    /// callers can skip incidental persistence instead of attempting it.
    pub fn is_read_only(&self) -> bool {
        if self
            .forward_compatible
            .as_ref()
            .is_some_and(|forward| !forward.writable)
        {
            return true;
        }
        orbit_common::fs::lock_wait::mutex(&self.conn)
            .map(|conn| conn.is_readonly(MAIN_DB).unwrap_or(false))
            .unwrap_or(false)
    }

    /// Prove the database accepts writes without mutating it: acquire the
    /// write lock via `BEGIN IMMEDIATE`, then roll back. Fails when the
    /// database file (or its WAL sidecars) is not writable, or when the
    /// write lock cannot be obtained within the busy timeout.
    pub fn check_writable(&self) -> Result<(), OrbitError> {
        let conn = self.lock_writer()?;
        check_connection_writable(&conn)
    }
}

/// The locked writer connection. Dropping it clears the holder mark before
/// the mutex unlocks.
pub(crate) struct WriterGuard<'a> {
    conn: MutexGuard<'a, Connection>,
    /// The mark to clear; `None` when the holding thread is not tracked.
    holder: Option<&'a Mutex<Option<ThreadId>>>,
}

impl<'a> WriterGuard<'a> {
    /// A guard that marks no holder, for a connection outside [`Store`].
    pub(crate) fn untracked(conn: MutexGuard<'a, Connection>) -> Self {
        Self { conn, holder: None }
    }
}

impl Deref for WriterGuard<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.conn
    }
}

impl DerefMut for WriterGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

impl Drop for WriterGuard<'_> {
    fn drop(&mut self) {
        if let Some(holder) = self.holder {
            *holder.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }
}

pub struct StoreTx<'a> {
    pub(crate) tx: Transaction<'a>,
    /// The opening handle's [`Store::footprint_lock_modes`].
    pub(crate) lock_modes: FootprintLockModes,
}

impl StoreTx<'_> {
    /// Borrow the transaction as a raw SQLite connection for crate-internal
    /// persistence and test fixtures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn connection(&self) -> &Connection {
        &self.tx
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) fn connection(&self) -> &Connection {
        &self.tx
    }
}

/// Register Orbit's SQL functions on a freshly opened connection. Every
/// connection a [`Store`] hands out — writer, pooled reader, in-memory, and
/// observational — goes through here so SQL can call them on any read path.
pub(crate) fn register_sql_functions(conn: &Connection) -> Result<(), OrbitError> {
    conn.create_scalar_function(
        UNICODE_LOWER_SQL,
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| {
            // Like SQLite's `lower()`, only text changes; NULL and numbers pass
            // through so `instr` coerces them exactly as before.
            Ok(match ctx.get_raw(0) {
                ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
                    Value::Text(unicode_lower(&String::from_utf8_lossy(bytes)))
                }
                other => Value::try_from(other)?,
            })
        },
    )
    .map_err(|error| {
        sqlite_error(
            StorageLayer::Store,
            &error,
            format!("register {UNICODE_LOWER_SQL}: {error}"),
        )
    })?;

    conn.create_scalar_function(
        "orbit_failure_class",
        3,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| {
            let surface: String = ctx.get(0)?;
            let status: String = ctx.get(1)?;
            let status = status.parse().map_err(|error| {
                rusqlite::Error::UserFunctionError(Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    error,
                )))
            })?;
            let message: Option<String> = ctx.get(2)?;
            Ok(classify_failure(&surface, status, message.as_deref())
                .as_str()
                .to_string())
        },
    )
    .map_err(|error| {
        sqlite_error(
            StorageLayer::Store,
            &error,
            format!("register orbit_failure_class: {error}"),
        )
    })
}

fn check_connection_writable(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
        .map_err(|error| {
            sqlite_error(
                StorageLayer::Store,
                &error,
                format!("write probe failed: {error}"),
            )
        })
}
