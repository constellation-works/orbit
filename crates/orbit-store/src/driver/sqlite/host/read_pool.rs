//! Hand-rolled read-only connection pool for the WAL-backed [`Store`] and
//! the task registry.
//!
//! Under WAL, readers never block the single writer and vice versa — but
//! only if they use *separate* connections. Routing reads through the
//! writer's `Mutex<Connection>` (the pre-ORB-10004 shape) serialized every
//! read behind every write. This pool hands each read its own connection:
//! checkout pops an idle connection or opens a fresh one, check-in retains
//! up to [`MAX_IDLE_READERS`] idle connections and drops the rest. No
//! external pooling dependency (r2d2 etc.) is needed for this shape.
//!
//! One pool serves every handle a process opens on the same database file
//! ([`ReadPool::shared`]). The dashboard keeps one runtime per registered
//! workspace, and every runtime opens the same global database and task
//! registry; a pool per handle multiplied the readers, and with them the
//! file descriptors, by the number of workspaces.
//!
//! A pool keeps [`MAX_OPEN_READERS`] readers open. A checkout past that
//! waits up to [`CHECKOUT_WAIT`] for a reader to come back, then opens one
//! past the bound, so a thread that holds a reader while it waits on others
//! still finishes. At [`READER_CEILING`] it never opens one: it waits until
//! [`CEILING_WAIT`] for a reader to come back, then fails the read as busy,
//! so a sustained burst of slow reads holds a fixed number of descriptors
//! however long it lasts. The bounds matter beyond the readers themselves:
//! SQLite's unix VFS cannot close a database descriptor while another
//! connection in the process holds a lock on that file, so it parks the
//! descriptor until every lock is released or a later open reuses it. Under
//! WAL some connection almost always holds one, so every reader a burst
//! opened stayed an open descriptor, and an unbounded burst ran a
//! long-lived server out of descriptors.
//!
//! Reader connections are pinned read-only via `PRAGMA query_only=ON`, so a
//! misrouted write fails loudly instead of racing the writer connection.
//! They carry the same registered SQL functions as the writer, so a query
//! behaves identically whichever connection serves it.
//!
//! In-memory stores have no shareable database file, so [`ReadGuard`] falls
//! back to the writer connection there (same behavior as before the pool).
//!
//! [`Store`]: crate::Store

use orbit_common::storage::sqlite::{apply_default_pragmas, pragma, sqlite_error};
use orbit_common::{OrbitError, StorageLayer};
use rusqlite::Connection;
use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use super::connection::register_sql_functions;

/// Maximum idle reader connections retained by the pool. Readers checked in
/// beyond this are closed.
const MAX_IDLE_READERS: usize = 4;

/// Readers a pool keeps open at once, idle and checked out together, before
/// a checkout waits for one to come back.
const MAX_OPEN_READERS: usize = 16;

/// How long a checkout at [`MAX_OPEN_READERS`] waits for a reader before it
/// opens one past the bound. Bounded so that threads holding readers while
/// they wait on each other cannot deadlock.
const CHECKOUT_WAIT: Duration = Duration::from_secs(2);

/// Readers a pool never exceeds, however long its readers stay busy. Every
/// reader is a descriptor on the database file, and one SQLite parks rather
/// than closes while another connection holds a lock, so this is the most a
/// pool can hold on one file.
const READER_CEILING: usize = 2 * MAX_OPEN_READERS;

/// How long, from its start, a checkout at [`READER_CEILING`] waits for a
/// reader before it fails as busy.
const CEILING_WAIT: Duration = Duration::from_secs(30);

/// Pools open in this process, by database file identity.
static SHARED_POOLS: LazyLock<Mutex<HashMap<PoolKey, Weak<ReadPool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The identity of a database file: its resolved path and, on Unix, the
/// device and inode, so a file replaced at the same path gets a fresh pool
/// rather than readers left on the retired file.
#[derive(Clone, PartialEq, Eq, Hash)]
struct PoolKey {
    path: PathBuf,
    file: Option<(u64, u64)>,
}

impl PoolKey {
    fn of(path: &Path) -> Option<Self> {
        let path = std::fs::canonicalize(path).ok()?;
        let metadata = std::fs::metadata(&path).ok()?;
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::MetadataExt;
            Some((metadata.dev(), metadata.ino()))
        };
        #[cfg(not(unix))]
        let file = {
            let _ = metadata;
            None
        };
        Some(Self { path, file })
    }
}

/// The pool's connection accounting, under one mutex: the idle readers and
/// how many readers are open, idle or checked out.
struct Readers {
    idle: Vec<Connection>,
    open: usize,
}

pub(crate) struct ReadPool {
    path: PathBuf,
    readers: Mutex<Readers>,
    /// Signalled when a reader comes back or closes.
    returned: Condvar,
    generation: AtomicU64,
}

impl ReadPool {
    /// The pool for the database at `path`, shared with every other handle
    /// this process holds on the same file. A file that cannot be resolved
    /// gets a pool of its own.
    pub(crate) fn shared(path: &Path) -> Arc<Self> {
        let Some(key) = PoolKey::of(path) else {
            return Arc::new(Self::new(path.to_path_buf()));
        };
        let mut pools = SHARED_POOLS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pool) = pools.get(&key).and_then(Weak::upgrade) {
            return pool;
        }
        pools.retain(|_, pool| pool.strong_count() > 0);
        let pool = Arc::new(Self::new(path.to_path_buf()));
        pools.insert(key, Arc::downgrade(&pool));
        pool
    }

    fn new(path: PathBuf) -> Self {
        Self {
            path,
            readers: Mutex::new(Readers {
                idle: Vec::new(),
                open: 0,
            }),
            returned: Condvar::new(),
            generation: AtomicU64::new(0),
        }
    }

    /// Pop an idle reader or open a fresh one. At [`MAX_OPEN_READERS`] it
    /// waits up to [`CHECKOUT_WAIT`] for a reader to come back, then opens
    /// one past the bound; at [`READER_CEILING`] it waits until
    /// [`CEILING_WAIT`], then fails as busy rather than open another.
    pub(crate) fn checkout(&self) -> Result<(u64, Connection), OrbitError> {
        let started = Instant::now();
        let past_bound_from = started + CHECKOUT_WAIT;
        let refuse_from = started + CEILING_WAIT;
        let mut readers = self.lock_readers();
        let generation = loop {
            let generation = self.generation.load(Ordering::Acquire);
            if let Some(conn) = readers.idle.pop() {
                drop(readers);
                orbit_common::fs::lock_wait::record(started.elapsed());
                return Ok((generation, conn));
            }
            if readers.open < MAX_OPEN_READERS {
                break generation;
            }
            let now = Instant::now();
            if now >= past_bound_from && readers.open < READER_CEILING {
                orbit_common::tracing::warn!(
                    target: "orbit.store.sqlite",
                    path = %self.path.display(),
                    open = readers.open,
                    ceiling = READER_CEILING,
                    "every pooled reader stayed busy; opening one past the pool bound"
                );
                break generation;
            }
            if now >= refuse_from {
                let open = readers.open;
                drop(readers);
                orbit_common::fs::lock_wait::record(started.elapsed());
                return Err(OrbitError::StorageLockBusy {
                    layer: StorageLayer::Store,
                    message: format!(
                        "every one of the {open} database readers stayed busy for {}s; \
                         retry in a moment",
                        CEILING_WAIT.as_secs()
                    ),
                });
            }
            let until = if now < past_bound_from {
                past_bound_from
            } else {
                refuse_from
            };
            readers = self
                .returned
                .wait_timeout(readers, until - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        readers.open += 1;
        drop(readers);
        orbit_common::fs::lock_wait::record(started.elapsed());
        match self.open_reader() {
            Ok(conn) => Ok((generation, conn)),
            Err(error) => {
                self.lock_readers().open -= 1;
                self.returned.notify_one();
                Err(error)
            }
        }
    }

    /// Drop every idle reader so the next checkout resolves the database path
    /// again. A long-lived process uses this after an external child that was
    /// allowed to open the SQLite files has exited: WAL sidecars may have been
    /// retired and recreated while those cached readers were idle.
    pub(crate) fn clear_idle(&self) -> Result<(), OrbitError> {
        let retired = {
            let mut readers = self.lock_readers();
            self.generation.fetch_add(1, Ordering::Release);
            let retired = std::mem::take(&mut readers.idle);
            readers.open -= retired.len();
            retired
        };
        drop(retired);
        self.returned.notify_all();
        Ok(())
    }

    fn lock_readers(&self) -> MutexGuard<'_, Readers> {
        // The accounting stays consistent under every panic point (each
        // update is one statement), so a poisoned guard is still usable.
        orbit_common::fs::lock_wait::mutex(&self.readers).unwrap_or_else(PoisonError::into_inner)
    }

    /// Return a reader to the idle list, closing it when the list is full,
    /// the pool is over its bound or the reader predates [`Self::clear_idle`].
    fn checkin(&self, generation: u64, conn: Connection) {
        let retired = {
            let mut readers = self.lock_readers();
            if generation == self.generation.load(Ordering::Acquire)
                && readers.idle.len() < MAX_IDLE_READERS
                && readers.open <= MAX_OPEN_READERS
            {
                readers.idle.push(conn);
                None
            } else {
                readers.open -= 1;
                Some(conn)
            }
        };
        drop(retired);
        self.returned.notify_one();
    }

    fn open_reader(&self) -> Result<Connection, OrbitError> {
        let conn = Connection::open(&self.path).map_err(|e| {
            sqlite_error(
                StorageLayer::Store,
                &e,
                format!("open reader connection: {e}"),
            )
        })?;
        apply_default_pragmas(&conn)?;
        pragma::set(&conn, "query_only", &"ON").map_err(|e| {
            sqlite_error(
                StorageLayer::Store,
                &e,
                format!("failed to set query_only: {e}"),
            )
        })?;
        register_sql_functions(&conn)?;
        Ok(conn)
    }
}

/// RAII handle for a read connection: either a pooled reader (returned to
/// the pool on drop) or, for in-memory stores, the writer connection's
/// mutex guard. Derefs to [`rusqlite::Connection`].
pub(crate) enum ReadGuard<'a> {
    Pooled {
        conn: Option<Connection>,
        pool: &'a ReadPool,
        generation: u64,
    },
    Writer(MutexGuard<'a, Connection>),
}

impl<'a> ReadGuard<'a> {
    pub(crate) fn pooled(generation: u64, conn: Connection, pool: &'a ReadPool) -> Self {
        Self::Pooled {
            conn: Some(conn),
            pool,
            generation,
        }
    }
}

impl Deref for ReadGuard<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            ReadGuard::Pooled { conn, .. } => match conn {
                Some(conn) => conn,
                // The Option is only vacated inside Drop, after which no
                // deref can happen.
                None => unreachable!("pooled reader taken before drop"),
            },
            ReadGuard::Writer(guard) => guard,
        }
    }
}

impl Drop for ReadGuard<'_> {
    fn drop(&mut self) {
        if let ReadGuard::Pooled {
            conn,
            pool,
            generation,
        } = self
            && let Some(conn) = conn.take()
        {
            pool.checkin(*generation, conn);
        }
    }
}
