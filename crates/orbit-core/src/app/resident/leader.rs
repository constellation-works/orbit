//! The owner-host lease and its shift fence.

#[cfg(feature = "test-support")]
mod test_support {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, mpsc};

    thread_local! {
        static WITHDRAWAL_HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        static PREFLIGHT_HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    static ELECTION_ARRIVAL_SIGNAL: Mutex<Option<(PathBuf, mpsc::Sender<()>)>> = Mutex::new(None);

    /// Run `operation` with `hook` invoked once on this thread right after
    /// operator leader naming completes its open-election withdrawal scan and
    /// before it writes the new lease.
    pub fn with_operator_naming_withdrawal_checkpoint<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                WITHDRAWAL_HOOK.with(|slot| *slot.borrow_mut() = None);
            }
        }
        WITHDRAWAL_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = Clear;
        operation()
    }

    pub(in crate::app::resident) fn notify_operator_naming_withdrawal() {
        let hook = WITHDRAWAL_HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Run `operation` with `hook` invoked once on this thread right after
    /// operator leader naming resolves the seat's live shift without a lock
    /// and before it locks that shift and the open elections' tasks.
    pub fn with_operator_naming_preflight_checkpoint<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                PREFLIGHT_HOOK.with(|slot| *slot.borrow_mut() = None);
            }
        }
        PREFLIGHT_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = Clear;
        operation()
    }

    pub(in crate::app::resident) fn notify_operator_naming_preflight() {
        let hook = PREFLIGHT_HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Run `operation` with `signal` notified when an election-opening answer
    /// reaches the naming lock on `global_root`, before waiting on it.
    pub fn with_election_open_arrival_signal<T>(
        global_root: &Path,
        signal: mpsc::Sender<()>,
        operation: impl FnOnce() -> T,
    ) -> T {
        fn set(value: Option<(PathBuf, mpsc::Sender<()>)>) {
            if let Ok(mut slot) = ELECTION_ARRIVAL_SIGNAL.lock() {
                *slot = value;
            }
        }
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                set(None);
            }
        }
        set(Some((global_root.to_path_buf(), signal)));
        let _clear = Clear;
        operation()
    }

    pub(in crate::app::resident) fn notify_election_open_arrival(global_root: &Path) {
        if let Ok(slot) = ELECTION_ARRIVAL_SIGNAL.lock()
            && let Some((root, signal)) = slot.as_ref()
            && root == global_root
        {
            let _ = signal.send(());
        }
    }

    /// Name `seat` the leader for the operator during an integration test.
    pub fn name_consensus_leader_for_test(
        rt: &crate::runtime::Run,
        seat: &str,
    ) -> Result<orbit_store::ConsensusLease, orbit_common::OrbitError> {
        let actor = rt.base().actor().resolve_write_label(None, None)?;
        super::ConsensusLeader(rt).name(seat, &actor)
    }
}

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::fs::io::with_exclusive_file_lock;
use orbit_store::ConsensusLease;
use orbit_types::workflow::ResidentMandate;

#[cfg(feature = "test-support")]
use super::seat::{ConfiguredSeat, SeatMandateEntry};
use super::{ResidentMandateState, ResidentSeats};
use crate::runtime::Run;

#[cfg(feature = "test-support")]
pub(in crate::app::resident) use test_support::notify_election_open_arrival;
#[cfg(feature = "test-support")]
pub use test_support::{
    name_consensus_leader_for_test, with_election_open_arrival_signal,
    with_operator_naming_preflight_checkpoint, with_operator_naming_withdrawal_checkpoint,
};

const LEASE_GRACE_MINUTES: i64 = 5;

pub(crate) struct ConsensusLeader<'a>(pub(crate) &'a Run);

impl ConsensusLeader<'_> {
    /// Serialize term changes with verdict commits, which update a different
    /// store. Callers lock a task before this lock, never in the other order.
    pub(super) fn with_term<T>(
        &self,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        with_exclusive_file_lock(
            &self.0.base().global_root().join("consensus-leader"),
            "consensus leader",
            op,
        )
    }

    /// Serialize operator leader naming (withdrawing open elections and
    /// writing the new lease) against opening a new election. Callers lock
    /// this before any task write lock or term lock.
    pub(crate) fn with_naming<T>(
        &self,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        with_exclusive_file_lock(
            &self.0.base().global_root().join("consensus-naming"),
            "consensus naming",
            op,
        )
    }

    /// The lease's current term, live or not; 0 before any lease.
    pub(super) fn term(&self) -> Result<u64, OrbitError> {
        Ok(self
            .0
            .stored()
            .sqlite_store()?
            .consensus_lease()?
            .map_or(0, |lease| lease.term))
    }

    pub(super) fn live(&self, now: DateTime<Utc>) -> Result<Option<ConsensusLease>, OrbitError> {
        Ok(self
            .0
            .stored()
            .sqlite_store()?
            .consensus_lease()?
            .filter(|lease| lease.expires_at_ms > now.timestamp_millis()))
    }

    pub(super) fn cycle_started(
        &self,
        task_id: &str,
        mandate: &ResidentMandate,
        now: DateTime<Utc>,
    ) -> Result<(), OrbitError> {
        let Some(seat) = mandate.seat.as_deref() else {
            return Ok(());
        };
        let rt = self.0;
        crate::app::task::with_task_write_locked(rt.stored(), task_id, || {
            let task = crate::app::task::get_task(rt.stored(), task_id)?;
            let history = crate::app::task::get_task_history(rt.stored(), task_id)?;
            let view = super::read::resident_view(rt, task, &history)?;
            if view.state().0 != ResidentMandateState::Active {
                return Ok(());
            }
            self.acquire(seat, task_id, mandate, now, false)?;
            Ok(())
        })
    }

    /// Name `seat` the leader for the operator, ending every open election.
    ///
    /// Under the naming fence, so no election opens meanwhile, it resolves
    /// the seat's live shift and the task owning each open election, then
    /// write-locks all of those tasks in ascending task-id order (the order
    /// a ballot takes them in) before the term lock. Under those locks it
    /// rechecks that the shift is active and can still hold a lease against
    /// the locked mandate and clock; only then does it withdraw the open
    /// elections and commit the lease. A shift stopped, paused, taken over
    /// or past its deadline before the locks refuses with every election
    /// and the lease as they were.
    #[cfg(feature = "test-support")]
    pub(crate) fn name(&self, seat: &str, actor: &str) -> Result<ConsensusLease, OrbitError> {
        self.with_naming(|| {
            let (rt, seat, live) = self.nameable(seat, Utc::now())?;
            #[cfg(feature = "test-support")]
            test_support::notify_operator_naming_preflight();
            let elections = super::ConsensusReader(self.0).open_elections()?;
            let locks = TaskLocks(
                elections
                    .iter()
                    .map(|election| (&election.owner, election.task_id.as_str()))
                    .chain([(&rt, live.task_id.as_str())])
                    .collect(),
            )
            .ordered();
            locks.hold(0, &mut || {
                let now = Utc::now();
                let task = crate::app::task::get_task(rt.stored(), &live.task_id)?;
                let history = crate::app::task::get_task_history(rt.stored(), &live.task_id)?;
                let view = super::read::resident_view(&rt, task, &history)?;
                let mandate = match &view.mandate {
                    Ok(mandate)
                        if view.state().0 == ResidentMandateState::Active
                            && lease_expiry(mandate, now) > now =>
                    {
                        mandate
                    }
                    _ => {
                        return Err(OrbitError::InvalidInput(format!(
                            "seat `{}` has no active shift",
                            seat.seat
                        )));
                    }
                };
                // A deciding ballot cannot install a winner after this: the
                // election is withdrawn and the lease written next carries a
                // new term.
                for election in &elections {
                    election.withdraw(actor)?;
                }
                #[cfg(feature = "test-support")]
                test_support::notify_operator_naming_withdrawal();
                ConsensusLeader(&rt)
                    .acquire(&seat.seat, &live.task_id, mandate, now, true)?
                    .ok_or_else(|| {
                        OrbitError::InvalidInput(format!(
                            "seat `{}` has no active shift",
                            seat.seat
                        ))
                    })
            })
        })
    }

    /// Adjust the holder's provisional heartbeat-based expiry when its
    /// checkpoint records an earlier wake. A stale finalizer cannot change
    /// the current cycle's lease.
    pub(super) fn cycle_finished(&self, task_id: &str, cycle: &str) -> Result<(), OrbitError> {
        let rt = self.0;
        if !self
            .live(Utc::now())?
            .is_some_and(|lease| lease.mandate == task_id)
        {
            return Ok(());
        }
        crate::app::task::with_task_write_locked(rt.stored(), task_id, || {
            let history = crate::app::task::get_task_history(rt.stored(), task_id)?;
            if !super::cycle::live_cycle_from_history(&history)?
                .is_some_and(|live| live.cycle == cycle)
            {
                return Ok(());
            }
            let Ok(mandate) = super::resident_mandate_from_artifact(rt, task_id)? else {
                return Ok(());
            };
            let comments = crate::app::task::get_task_comments(rt.stored(), task_id)?;
            let checkpoints = super::due::checkpoints(task_id, &comments);
            let cycles = super::due::started_cycles(&history);
            let Some(started) = cycles.last().filter(|started| started.live.cycle == cycle) else {
                return Ok(());
            };
            let expiry = super::due::planned_wake_at(&mandate, started, checkpoints.last())
                + Duration::minutes(LEASE_GRACE_MINUTES);
            let expiry = mandate
                .deadline
                .map_or(expiry, |deadline| deadline.min(expiry));
            self.with_term(|| {
                let store = rt.stored().sqlite_store()?;
                // An elected leader keeps its lease to the end of its shift.
                if let Some(before) = store.consensus_lease()?.filter(|lease| {
                    lease.mandate == task_id
                        && !lease.elected()
                        && lease.expires_at_ms > expiry.timestamp_millis()
                }) {
                    let after = ConsensusLease {
                        expires_at_ms: expiry.timestamp_millis(),
                        ..before.clone()
                    };
                    commit_lease(&store, Some(&before), &after)?;
                }
                Ok(())
            })
        })
    }

    pub(super) fn release(&self, task_id: &str) -> Result<(), OrbitError> {
        self.with_term(|| {
            let store = self.0.stored().sqlite_store()?;
            if let Some(before) = store
                .consensus_lease()?
                .filter(|lease| lease.mandate == task_id && lease.expires_at_ms != 0)
            {
                let after = ConsensusLease {
                    expires_at_ms: 0,
                    ..before.clone()
                };
                commit_lease(&store, Some(&before), &after)?;
            }
            Ok(())
        })
    }

    /// Resolve the seat an operator names and its live shift.
    #[cfg(feature = "test-support")]
    fn nameable(
        &self,
        seat: &str,
        now: DateTime<Utc>,
    ) -> Result<(Run, ConfiguredSeat, SeatMandateEntry), OrbitError> {
        self.0.stored().ensure_coordination_task_write_permitted()?;
        let (rt, seat, _) = ResidentSeats(self.0)
            .resolve_seat_target(seat)?
            .ok_or_else(|| {
                OrbitError::InvalidInput(format!("unknown local resident seat `{seat}`"))
            })?;
        rt.stored().ensure_coordination_task_write_permitted()?;
        let live = ResidentSeats(&rt)
            .scan_seat_mandates(&seat.seat, None)?
            .live
            // A shift past its deadline still reads active until the expiry
            // routine records its stop, but it can no longer hold a lease.
            .filter(|shift| {
                shift.state == ResidentMandateState::Active
                    && lease_expiry(&shift.mandate, now) > now
            })
            .ok_or_else(|| {
                OrbitError::InvalidInput(format!("seat `{}` has no active shift", seat.seat))
            })?;
        Ok((rt, seat, live))
    }

    fn acquire(
        &self,
        seat: &str,
        task_id: &str,
        mandate: &ResidentMandate,
        now: DateTime<Utc>,
        operator: bool,
    ) -> Result<Option<ConsensusLease>, OrbitError> {
        // At cycle entry, the next scheduled wake is its heartbeat. The
        // checkpoint may bring that wake forward during the cycle.
        let expiry = lease_expiry(mandate, now);
        if expiry <= now {
            return Ok(None);
        }
        self.with_term(|| {
            let store = self.0.stored().sqlite_store()?;
            let before = store.consensus_lease()?;
            let active = before
                .as_ref()
                .filter(|lease| lease.expires_at_ms > now.timestamp_millis());
            let renew = !operator
                && active.is_some_and(|lease| lease.mandate == task_id && lease.seat == seat);
            let preferences = self.0.base().consensus_settings().leader();
            let rank = |seat: &str| {
                preferences
                    .iter()
                    .position(|name| name == seat)
                    .unwrap_or(usize::MAX)
            };
            // An elected holder is not displaced by a preferred seat, only
            // by the operator or the end of its shift.
            if active.is_some_and(|lease| {
                !renew
                    && !operator
                    && (lease.elected() || lease.seat == seat || rank(seat) >= rank(&lease.seat))
            }) {
                return Ok(None);
            }
            let elected = active.filter(|lease| renew && lease.elected());
            let term = before.as_ref().map_or(0, |lease| lease.term);
            let term = if renew { term } else { next_term(term)? };
            let after = ConsensusLease {
                seat: seat.to_string(),
                mandate: task_id.to_string(),
                term,
                // A renewal never shortens an elected lease.
                expires_at_ms: elected.map_or(expiry.timestamp_millis(), |lease| {
                    lease.expires_at_ms.max(expiry.timestamp_millis())
                }),
                elected_term: elected.and(Some(term)),
            };
            commit_lease(&store, before.as_ref(), &after)?;
            Ok(Some(after))
        })
    }
}

impl ConsensusLeader<'_> {
    /// Give an election's winner the lease under a new term, held to the end
    /// of its current shift. Without an active shift the winner cannot hold
    /// it, and the lease stays as it is. The caller holds the term lock.
    pub(super) fn install_elected(
        &self,
        seat: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<ConsensusLease>, OrbitError> {
        let Some((rt, seat, _)) = ResidentSeats(self.0).resolve_seat_target(seat)? else {
            return Ok(None);
        };
        let Some(live) = ResidentSeats(&rt)
            .scan_seat_mandates(&seat.seat, None)?
            .live
            .filter(|shift| shift.state == ResidentMandateState::Active)
        else {
            return Ok(None);
        };
        let expiry = live.mandate.deadline.unwrap_or_else(|| {
            now + Duration::minutes(
                i64::from(live.mandate.cadence.heartbeat_minutes) + LEASE_GRACE_MINUTES,
            )
        });
        if expiry <= now {
            return Ok(None);
        }
        let store = self.0.stored().sqlite_store()?;
        let before = store.consensus_lease()?;
        let term = next_term(before.as_ref().map_or(0, |lease| lease.term))?;
        let after = ConsensusLease {
            seat: seat.seat.clone(),
            mandate: live.task_id.clone(),
            term,
            expires_at_ms: expiry.timestamp_millis(),
            elected_term: Some(term),
        };
        commit_lease(&store, before.as_ref(), &after)?;
        Ok(Some(after))
    }
}

/// Task write locks taken together: in ascending task-id order, the order a
/// ballot takes its two task locks in, and before the term lock.
#[cfg(feature = "test-support")]
struct TaskLocks<'a>(Vec<(&'a Run, &'a str)>);

#[cfg(feature = "test-support")]
impl TaskLocks<'_> {
    /// Run `op` holding every lock from index `from` on, outermost first.
    fn hold<T>(
        &self,
        from: usize,
        op: &mut dyn FnMut() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        match self.0.get(from) {
            None => op(),
            Some((rt, task_id)) => {
                crate::app::task::with_task_write_locked(rt.stored(), task_id, || {
                    self.hold(from + 1, op)
                })
            }
        }
    }

    /// Sort the locks into their order, each task once.
    fn ordered(self) -> Self {
        let mut locks = self.0;
        locks.sort_by(|a, b| {
            a.1.cmp(b.1)
                .then_with(|| a.0.base().data_root_path().cmp(b.0.base().data_root_path()))
        });
        locks.dedup_by(|a, b| {
            a.1 == b.1 && a.0.base().data_root_path() == b.0.base().data_root_path()
        });
        Self(locks)
    }
}

fn next_term(term: u64) -> Result<u64, OrbitError> {
    term.checked_add(1)
        .ok_or_else(|| OrbitError::Execution("consensus term exhausted".into()))
}

/// When a lease taken at `now` for this shift would expire: one heartbeat
/// and the grace on, never past the shift's deadline.
fn lease_expiry(mandate: &ResidentMandate, now: DateTime<Utc>) -> DateTime<Utc> {
    let expiry =
        now + Duration::minutes(i64::from(mandate.cadence.heartbeat_minutes) + LEASE_GRACE_MINUTES);
    mandate
        .deadline
        .map_or(expiry, |deadline| deadline.min(expiry))
}

fn commit_lease(
    store: &orbit_store::Store,
    before: Option<&ConsensusLease>,
    after: &ConsensusLease,
) -> Result<(), OrbitError> {
    if store.compare_and_set_consensus_lease(before, after)? {
        Ok(())
    } else {
        Err(OrbitError::Execution(
            "consensus lease changed during update".into(),
        ))
    }
}
