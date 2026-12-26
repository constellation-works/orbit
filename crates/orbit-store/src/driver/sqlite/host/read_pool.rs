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
//! however long it lasts. A reader still counts while its connection is
//! closing, so a checkout whose wait expires then cannot open past it. The
//! bounds matter beyond the readers themselves:
//! SQLite's unix VFS cannot close a database descriptor while another
//! connection in the process holds a lock on that file, so it parks the
//! descriptor until every lock is released or a later open reuses it. Under
//! WAL some connection almost always holds one, so every reader a burst
//! opened stayed an open descriptor, and an unbounded burst ran a
//! long-lived server out of descriptors.
//!
//! A thread about to run a section under a lock other work queues behind
//! reserves its reader first ([`ReadPool::reserve`]): the reads it makes there
//! reuse that reader, and when none is free it lets go of the lock before it
//! waits for one ([`ReadPool::wait_for_reader`]).
//!
//! A checkout for a request whose client has left
//! ([`orbit_common::fs::lock_wait::unwanted`]) fails at once instead of
//! waiting, so abandoned reads leave the queue to the ones still wanted.
//!
//! Reader connections are pinned read-only via `PRAGMA query_only=ON`, so a
//! misrouted write fails loudly instead of racing the writer connection.
//! An observational store ([`ReadPool::observational`]) has no writer to run
//! beside, and its readers are read-only opens that change no pragma. It needs
//! a pool as much as a writable store does: on one shared connection, a scan
//! of a large store stalls every other read through that handle, including
//! ones made while holding the task commit locks. An observational store on
//! static storage has no pool: a reader opened later could see commits that
//! its first connection does not.
//! They carry the same registered SQL functions as the writer, so a query
//! behaves identically whichever connection serves it.
//!
//! In-memory stores have no shareable database file, so [`ReadGuard`] falls
//! back to the writer connection there (same behavior as before the pool).
//!
//! [`Store`]: crate::Store

use orbit_common::storage::sqlite::{
    apply_default_pragmas, open_existing_store_read_only, pragma, sqlite_error,
};
use orbit_common::{OrbitError, StorageLayer};
use rusqlite::Connection;
use std::cell::RefCell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use super::connection::{OBSERVED_STORE_NAME, WriterGuard, register_sql_functions};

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

/// How often a waiting checkout looks whether its result is still wanted.
const UNWANTED_CHECK: Duration = Duration::from_millis(50);

thread_local! {
    /// The readers this thread reserved, at most one per pool.
    static RESERVED: RefCell<Vec<Reserved>> = const { RefCell::new(Vec::new()) };
}

/// Pools open in this process, by database file identity.
static SHARED_POOLS: LazyLock<Mutex<HashMap<PoolKey, Weak<ReadPool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// One pool's reader set aside for the thread that reserved it.
struct Reserved {
    pool: *const ReadPool,
    /// Vacant while a read on this thread uses it.
    reader: Option<(u64, Connection)>,
}

impl Reserved {
    fn is_for(&self, pool: &ReadPool) -> bool {
        std::ptr::eq(self.pool, pool)
    }
}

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
/// how many readers are open, idle, checked out or being closed.
struct Readers {
    idle: Vec<Connection>,
    /// Readers whose connection is still live, including those `retiring`:
    /// a reader leaves this count only once its connection has closed, so
    /// the ceiling bounds live descriptors, not just the readers in service.
    open: usize,
    /// Readers already chosen for closing whose connection has not finished
    /// closing. Counted in `open`.
    retiring: usize,
}

/// How a pool opens its readers.
#[derive(Clone, Copy)]
enum ReaderAccess {
    /// Beside a writer: the default pragmas, then `query_only`.
    Writable,
    /// For an observational store: a read-only open that creates no database
    /// and changes no pragma.
    ReadOnly,
}

pub(crate) struct ReadPool {
    path: PathBuf,
    access: ReaderAccess,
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

    /// A pool for one observational handle on live storage. It is never
    /// shared, so a later open resolves the path afresh.
    pub(crate) fn observational(path: &Path) -> Arc<Self> {
        Arc::new(Self {
            access: ReaderAccess::ReadOnly,
            ..Self::new(path.to_path_buf())
        })
    }

    fn new(path: PathBuf) -> Self {
        Self {
            path,
            access: ReaderAccess::Writable,
            readers: Mutex::new(Readers {
                idle: Vec::new(),
                open: 0,
                retiring: 0,
            }),
            returned: Condvar::new(),
            generation: AtomicU64::new(0),
        }
    }

    pub(crate) fn is_observational(&self) -> bool {
        matches!(self.access, ReaderAccess::ReadOnly)
    }

    /// Pop an idle reader or open a fresh one. At [`MAX_OPEN_READERS`] it
    /// waits up to [`CHECKOUT_WAIT`] for a reader to come back, then opens
    /// one past the bound; at [`READER_CEILING`] it waits until
    /// [`CEILING_WAIT`], then fails as busy rather than open another.
    ///
    /// A thread that holds a [`ReaderReservation`] on this pool gets that
    /// reader without waiting. Should it read again while that reader is in
    /// use, it opens another at once or fails as busy at the ceiling: it is
    /// inside a section others queue behind, so it must not wait there.
    pub(crate) fn checkout(&self) -> Result<(u64, Connection), OrbitError> {
        // Asked first, so an abandoned pass of many reads under one
        // reservation ends at its next read and frees the section's locks.
        refuse_unwanted()?;
        if let Some(reader) = self.take_reserved() {
            return Ok(reader);
        }
        if RESERVED.with_borrow(|held| held.iter().any(|held| held.is_for(self))) {
            return self.checkout_within(Duration::ZERO, Duration::ZERO);
        }
        self.checkout_within(CHECKOUT_WAIT, CEILING_WAIT)
    }

    /// Drop every idle reader so the next checkout resolves the database path
    /// again. A long-lived process uses this after an external child that was
    /// allowed to open the SQLite files has exited: WAL sidecars may have been
    /// retired and recreated while those cached readers were idle.
    pub(crate) fn clear_idle(&self) -> Result<(), OrbitError> {
        let retired = self.retire_idle();
        self.close_retired(retired);
        Ok(())
    }

    /// Set a reader aside for this thread's coming reads without waiting:
    /// `None` when every reader is busy, for the caller to release what
    /// others wait on before [`Self::wait_for_reader`]. `past_bound` lets it
    /// open a reader beyond [`MAX_OPEN_READERS`], as a checkout may once its
    /// first wait expired. A thread that already reserved one keeps it.
    pub(crate) fn reserve(
        self: &Arc<Self>,
        past_bound: bool,
    ) -> Result<Option<ReaderReservation>, OrbitError> {
        let mut reservation = ReaderReservation {
            pool: None,
            not_send: PhantomData,
        };
        if RESERVED.with_borrow(|held| held.iter().any(|held| held.is_for(self))) {
            return Ok(Some(reservation));
        }
        refuse_unwanted()?;
        let mut readers = self.lock_readers();
        let generation = self.generation.load(Ordering::Acquire);
        let reader = if let Some(conn) = readers.idle.pop() {
            drop(readers);
            (generation, conn)
        } else if readers.open < open_limit(past_bound) {
            readers.open += 1;
            drop(readers);
            match self.open_counted(generation) {
                Ok(reader) => reader,
                // The read that needs this file reports why it cannot open.
                Err(_) => return Ok(Some(reservation)),
            }
        } else {
            return Ok(None);
        };
        RESERVED.with_borrow_mut(|held| {
            held.push(Reserved {
                pool: Arc::as_ptr(self),
                reader: Some(reader),
            });
        });
        reservation.pool = Some(Arc::clone(self));
        Ok(Some(reservation))
    }

    /// Wait until [`Self::reserve`] can succeed, without taking a reader.
    /// `busy_since` is when the caller was first refused one; the waits and
    /// the busy refusal are those of [`Self::checkout`]. Answers whether the
    /// next reservation may go past the bound.
    pub(crate) fn wait_for_reader(&self, busy_since: Instant) -> Result<bool, OrbitError> {
        let started = Instant::now();
        let past_bound_from = busy_since + CHECKOUT_WAIT;
        let refuse_from = busy_since + CEILING_WAIT;
        let mut readers = self.lock_readers();
        let outcome = loop {
            if let Err(error) = refuse_unwanted() {
                break Err(error);
            }
            let now = Instant::now();
            if now >= refuse_from {
                break Err(readers_busy(readers.open, CEILING_WAIT));
            }
            let past_bound = now >= past_bound_from;
            if !readers.idle.is_empty() || readers.open < open_limit(past_bound) {
                break Ok(past_bound);
            }
            let until = if past_bound {
                refuse_from
            } else {
                past_bound_from
            };
            readers = self.wait_returned(readers, until - now);
        };
        drop(readers);
        // This waiter takes no reader, so a wake-up it consumed belongs to
        // the next one.
        self.returned.notify_one();
        orbit_common::fs::lock_wait::record(started.elapsed());
        outcome
    }

    /// This thread's reserved reader, unless a read already uses it or
    /// [`Self::clear_idle`] retired it since.
    fn take_reserved(&self) -> Option<(u64, Connection)> {
        let (generation, conn) = RESERVED.with_borrow_mut(|held| {
            held.iter_mut()
                .find(|held| held.is_for(self))
                .and_then(|held| held.reader.take())
        })?;
        if generation == self.generation.load(Ordering::Acquire) {
            return Some((generation, conn));
        }
        self.checkin(generation, conn);
        None
    }

    /// Take back a reader a read is done with: into this thread's vacant
    /// reservation, else into the pool.
    fn give_back(&self, generation: u64, conn: Connection) {
        let mut reader = Some((generation, conn));
        RESERVED.with_borrow_mut(|held| {
            if let Some(held) = held.iter_mut().find(|held| held.is_for(self))
                && held.reader.is_none()
            {
                held.reader = reader.take();
            }
        });
        if let Some((generation, conn)) = reader {
            self.checkin(generation, conn);
        }
    }

    /// Sleep until a reader comes back or `longest` passes, waking early to
    /// look whether the result is still wanted when it can stop being so.
    fn wait_returned<'a>(
        &self,
        readers: MutexGuard<'a, Readers>,
        longest: Duration,
    ) -> MutexGuard<'a, Readers> {
        let longest = if orbit_common::fs::lock_wait::can_become_unwanted() {
            longest.min(UNWANTED_CHECK)
        } else {
            longest
        };
        self.returned
            .wait_timeout(readers, longest)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    /// [`Self::checkout`] with its two waits given, so a test can force the
    /// moment a wait expires.
    fn checkout_within(
        &self,
        checkout_wait: Duration,
        ceiling_wait: Duration,
    ) -> Result<(u64, Connection), OrbitError> {
        let started = Instant::now();
        let past_bound_from = started + checkout_wait;
        let refuse_from = started + ceiling_wait;
        let mut readers = self.lock_readers();
        let generation = loop {
            if let Err(error) = refuse_unwanted() {
                drop(readers);
                // The wake-up this waiter may have consumed goes to the next.
                self.returned.notify_one();
                orbit_common::fs::lock_wait::record(started.elapsed());
                return Err(error);
            }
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
                return Err(readers_busy(open, ceiling_wait));
            }
            let until = if now < past_bound_from {
                past_bound_from
            } else {
                refuse_from
            };
            readers = self.wait_returned(readers, until - now);
        };
        readers.open += 1;
        drop(readers);
        orbit_common::fs::lock_wait::record(started.elapsed());
        self.open_counted(generation)
    }

    /// Open the reader the caller already counted in `open`, uncounting it
    /// when the open fails.
    fn open_counted(&self, generation: u64) -> Result<(u64, Connection), OrbitError> {
        match self.open_reader() {
            Ok(conn) => Ok((generation, conn)),
            Err(error) => {
                self.lock_readers().open -= 1;
                self.returned.notify_one();
                Err(error)
            }
        }
    }

    /// Advance the generation and take every idle reader out for closing.
    /// They stay counted as open until [`Self::close_retired`] has closed them.
    fn retire_idle(&self) -> Vec<Connection> {
        let mut readers = self.lock_readers();
        self.generation.fetch_add(1, Ordering::Release);
        let retired = std::mem::take(&mut readers.idle);
        readers.retiring += retired.len();
        retired
    }

    /// Close readers taken by [`Self::retire_idle`] or [`Self::shelve`], then
    /// stop counting them and wake waiting checkouts. The count drops only
    /// after the close, so a checkout never opens a reader while the
    /// connection it replaces still holds a descriptor.
    fn close_retired(&self, retired: Vec<Connection>) {
        let closed = retired.len();
        drop(retired);
        {
            let mut readers = self.lock_readers();
            readers.open -= closed;
            readers.retiring -= closed;
        }
        if closed == 1 {
            self.returned.notify_one();
        } else {
            self.returned.notify_all();
        }
    }

    fn lock_readers(&self) -> MutexGuard<'_, Readers> {
        // The accounting stays consistent under every panic point (each
        // update is one statement), so a poisoned guard is still usable.
        orbit_common::fs::lock_wait::mutex(&self.readers).unwrap_or_else(PoisonError::into_inner)
    }

    /// Return a reader to the idle list, closing it when the list is full,
    /// the pool is over its bound or the reader predates [`Self::clear_idle`].
    fn checkin(&self, generation: u64, conn: Connection) {
        match self.shelve(generation, conn) {
            Some(retired) => self.close_retired(vec![retired]),
            None => self.returned.notify_one(),
        }
    }

    /// Keep `conn` idle, or hand it back to be closed, still counted as open
    /// until [`Self::close_retired`] runs.
    fn shelve(&self, generation: u64, conn: Connection) -> Option<Connection> {
        let mut readers = self.lock_readers();
        let in_service = readers.open.saturating_sub(readers.retiring);
        if generation == self.generation.load(Ordering::Acquire)
            && readers.idle.len() < MAX_IDLE_READERS
            && in_service <= MAX_OPEN_READERS
        {
            readers.idle.push(conn);
            None
        } else {
            readers.retiring += 1;
            Some(conn)
        }
    }

    fn open_reader(&self) -> Result<Connection, OrbitError> {
        let conn = match self.access {
            ReaderAccess::Writable => self.open_query_only()?,
            ReaderAccess::ReadOnly => {
                open_existing_store_read_only(&self.path, OBSERVED_STORE_NAME)?.connection
            }
        };
        register_sql_functions(&conn)?;
        Ok(conn)
    }

    fn open_query_only(&self) -> Result<Connection, OrbitError> {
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
        Ok(conn)
    }
}

/// A reader set aside for the thread that made it with [`ReadPool::reserve`],
/// returned to the pool on drop. Every checkout the thread makes meanwhile,
/// one at a time, uses it.
#[must_use = "the reader is released as soon as the reservation is dropped"]
pub(crate) struct ReaderReservation {
    /// `None` when an outer reservation on this thread already covers it.
    pool: Option<Arc<ReadPool>>,
    /// The reader is kept per thread, so the reservation stays on it.
    not_send: PhantomData<*const ()>,
}

impl Drop for ReaderReservation {
    fn drop(&mut self) {
        let Some(pool) = self.pool.take() else {
            return;
        };
        let reader = RESERVED.with_borrow_mut(|held| {
            held.iter()
                .position(|held| held.is_for(&pool))
                .and_then(|index| held.swap_remove(index).reader)
        });
        if let Some((generation, conn)) = reader {
            pool.checkin(generation, conn);
        }
    }
}

/// RAII handle for a read connection: either a pooled reader (returned to
/// the pool or the thread's reservation on drop) or, for a store without a pool, the locked writer
/// connection. Derefs to [`rusqlite::Connection`].
pub(crate) enum ReadGuard<'a> {
    Pooled {
        conn: Option<Connection>,
        pool: &'a ReadPool,
        generation: u64,
    },
    Writer(WriterGuard<'a>),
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
            pool.give_back(*generation, conn);
        }
    }
}

/// The readers a pool may have open: its bound, or its ceiling for a caller
/// that has already waited.
fn open_limit(past_bound: bool) -> usize {
    if past_bound {
        READER_CEILING
    } else {
        MAX_OPEN_READERS
    }
}

fn readers_busy(open: usize, waited: Duration) -> OrbitError {
    OrbitError::StorageLockBusy {
        layer: StorageLayer::Store,
        message: format!(
            "every one of the {open} database readers stayed busy for {}s; \
             retry in a moment",
            waited.as_secs()
        ),
    }
}

/// Refuse a reader to work whose requester has left.
fn refuse_unwanted() -> Result<(), OrbitError> {
    if orbit_common::fs::lock_wait::unwanted() {
        return Err(OrbitError::StorageLockBusy {
            layer: StorageLayer::Store,
            message: "the request was abandoned before this read; retry it".into(),
        });
    }
    Ok(())
}

/// Seams for the sibling test module `host/tests/read_pool.rs`. Only test
/// builds compile this module. It forwards to the pool's private accounting,
/// which stays private to `read_pool` in production.
#[cfg(test)]
pub(crate) mod probe {
    use super::*;

    // Test-only views of the pool bounds, so the sibling test asserts against
    // the production values without widening them.
    pub(crate) const MAX_IDLE_READERS: usize = super::MAX_IDLE_READERS;

    pub(crate) const MAX_OPEN_READERS: usize = super::MAX_OPEN_READERS;

    pub(crate) const READER_CEILING: usize = super::READER_CEILING;

    pub(crate) fn new_pool(path: PathBuf) -> ReadPool {
        ReadPool::new(path)
    }

    pub(crate) fn open_count(pool: &ReadPool) -> usize {
        pool.lock_readers().open
    }

    pub(crate) fn checkout_within(
        pool: &ReadPool,
        checkout_wait: Duration,
        ceiling_wait: Duration,
    ) -> Result<(u64, Connection), OrbitError> {
        pool.checkout_within(checkout_wait, ceiling_wait)
    }

    pub(crate) fn shelve(pool: &ReadPool, generation: u64, conn: Connection) -> Option<Connection> {
        pool.shelve(generation, conn)
    }

    pub(crate) fn checkin(pool: &ReadPool, generation: u64, conn: Connection) {
        pool.checkin(generation, conn);
    }

    pub(crate) fn retire_idle(pool: &ReadPool) -> Vec<Connection> {
        pool.retire_idle()
    }

    pub(crate) fn close_retired(pool: &ReadPool, retired: Vec<Connection>) {
        pool.close_retired(retired);
    }
}
