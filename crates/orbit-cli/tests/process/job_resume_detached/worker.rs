//! Panic-safe ownership of the detached workers a CLI fixture launches.
//!
//! A submitted or resumed run is handed to a worker that starts its own
//! session, so neither the test process nor its isolated child's process group
//! reaches it. The fixture therefore owns each worker by run id from the moment
//! the submission returns, binds the worker's recorded pid and start token to
//! an identity that survives pid reuse, and settles every worker before its
//! workspace root may be removed (STD-03 §R18).

use orbit_common::process::signal::BoundProcess;
use orbit_types::workflow::JobRunState;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Total budget to terminate and observe the exit of every owned worker.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a worker gets to exit on `SIGTERM` before it is killed.
const TERM_GRACE: Duration = Duration::from_secs(3);

struct Owned {
    run: String,
    process: Option<BoundProcess>,
    gone: bool,
    termed: bool,
    killed: bool,
}

/// What the durable run record says about the run's worker.
enum Record {
    /// No record: the submission is not durable (yet).
    Missing,
    /// The worker has recorded its identity.
    Launched { pid: u32, start: Option<String> },
    /// No worker identity, and the run may still launch one unless terminal.
    Unlaunched { terminal: bool },
}

pub(super) struct DetachedWorkers {
    db: PathBuf,
    owned: Mutex<Vec<Owned>>,
    /// Settling budget; a test shortens it to exercise the retention path.
    pub(super) timeout: Duration,
}

impl DetachedWorkers {
    pub(super) fn new(db: PathBuf) -> Self {
        Self {
            db,
            owned: Mutex::new(Vec::new()),
            timeout: SETTLE_TIMEOUT,
        }
    }

    /// Own the worker of `run` from submission. The identity is bound at once
    /// when the worker already recorded it; otherwise [`Self::settle`] binds it.
    pub(super) fn own(&self, run: &str) {
        let mut owned = self.owned.lock().unwrap_or_else(PoisonError::into_inner);
        if owned.iter().any(|worker| worker.run == run) {
            return;
        }
        let mut worker = Owned {
            run: run.to_owned(),
            process: None,
            gone: false,
            termed: false,
            killed: false,
        };
        // Best effort here; `settle` reports any error that persists.
        let _ = self.advance(&mut worker);
        owned.push(worker);
    }

    /// Terminate every owned worker and wait until each has exited. Runs that
    /// the fixture's own store holds as unfinished are owned too, so workers
    /// launched by `--wait` or a drain are covered. An error means a worker
    /// could not be confirmed stopped: the caller must keep the workspace.
    pub(super) fn settle(&self) -> Result<(), String> {
        for run in self.unfinished_runs() {
            self.own(&run);
        }
        let started = Instant::now();
        let deadline = started + self.timeout;
        let grace = started + TERM_GRACE.min(self.timeout / 2);
        loop {
            let mut pending = Vec::new();
            {
                let mut owned = self.owned.lock().unwrap_or_else(PoisonError::into_inner);
                for worker in owned.iter_mut() {
                    match self.advance(worker) {
                        Ok(true) => {}
                        Ok(false) => {
                            pending.push(format!("{}: worker not yet stopped", worker.run))
                        }
                        Err(error) => pending.push(format!("{}: {error}", worker.run)),
                    }
                    if worker.gone {
                        continue;
                    }
                    if let Some(process) = &worker.process {
                        let kill = Instant::now() >= grace;
                        if kill && !worker.killed {
                            worker.killed = true;
                            let _ = process.signal(libc::SIGKILL);
                        } else if !worker.termed {
                            worker.termed = true;
                            let _ = process.signal(libc::SIGTERM);
                        }
                    }
                }
            }
            if pending.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(pending.join("; "));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Bind the worker's identity if it is recorded, and report whether the
    /// worker is confirmed gone. `Ok(false)` means still running or not yet
    /// launched.
    fn advance(&self, worker: &mut Owned) -> Result<bool, String> {
        if worker.gone {
            return Ok(true);
        }
        if worker.process.is_none() {
            match self.record(&worker.run)? {
                Record::Missing | Record::Unlaunched { terminal: false } => return Ok(false),
                Record::Unlaunched { terminal: true } => {
                    worker.gone = true;
                    return Ok(true);
                }
                Record::Launched { pid, start } => {
                    match BoundProcess::bind(pid, start.as_deref())
                        .map_err(|error| format!("bind worker pid {pid}: {error}"))?
                    {
                        Some(process) => worker.process = Some(process),
                        None => {
                            worker.gone = true;
                            return Ok(true);
                        }
                    }
                }
            }
        }
        let alive = worker
            .process
            .as_ref()
            .map_or(Ok(false), BoundProcess::is_alive)
            .map_err(|error| format!("probe worker: {error}"))?;
        worker.gone = !alive;
        Ok(worker.gone)
    }

    fn connect(&self) -> Result<Connection, String> {
        let db = Connection::open(&self.db).map_err(|error| format!("open run store: {error}"))?;
        db.busy_timeout(Duration::from_secs(2))
            .map_err(|error| format!("run store busy timeout: {error}"))?;
        Ok(db)
    }

    fn record(&self, run: &str) -> Result<Record, String> {
        if !self.db.exists() {
            return Ok(Record::Missing);
        }
        let row = self
            .connect()?
            .query_row(
                "SELECT state, pid, pid_start_time FROM job_runs WHERE run_id=?1",
                params![run],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|error| format!("read run record: {error}"))?;
        let Some((state, pid, start)) = row else {
            return Ok(Record::Missing);
        };
        if let Some(pid) = pid.and_then(|pid| u32::try_from(pid).ok()) {
            return Ok(Record::Launched { pid, start });
        }
        let terminal = state
            .parse::<JobRunState>()
            .map_err(|error| format!("unknown run state {state:?}: {error}"))?
            .is_terminal();
        Ok(Record::Unlaunched { terminal })
    }

    fn unfinished_runs(&self) -> Vec<String> {
        if !self.db.exists() {
            return Vec::new();
        }
        let Ok(db) = self.connect() else {
            return Vec::new();
        };
        let Ok(mut query) = db
            .prepare("SELECT run_id FROM job_runs WHERE state IN ('pending','running','retrying')")
        else {
            return Vec::new();
        };
        query
            .query_map([], |row| row.get::<_, String>(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    }
}
