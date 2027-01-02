//! Bounded scoped workers for independent indexed operations.

use orbit_common::observability::trace::carry;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[cfg(feature = "test-support")]
use crate::app::run::{add_delivery_repository_reads, delivery_repository_reads};

/// Limit a pool to the available parallelism and the caller's cap.
pub fn available_workers(cap: usize) -> usize {
    std::thread::available_parallelism()
        .map(|parallelism| parallelism.get())
        .unwrap_or(4)
        .min(cap)
}

/// Run each index once, with at most `max_workers` scoped workers, returning
/// results in index order. Worker panics propagate to the caller.
///
/// `max_workers` must be positive when there is work.
pub fn fan_out<T>(count: usize, max_workers: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T>
where
    T: Send,
{
    if count == 0 {
        return Vec::new();
    }
    assert!(max_workers > 0, "fan-out worker limit must be positive");
    if count == 1 {
        return (0..count).map(work).collect();
    }
    let workers = max_workers.min(count);
    let next_index = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let handles = (0..workers)
            .map(|_| {
                scope.spawn(carry(|| {
                    let mut claimed = Vec::new();
                    loop {
                        let index = next_index.fetch_add(1, Ordering::Relaxed);
                        if index >= count {
                            return claimed;
                        }
                        claimed.push((index, work(index)));
                    }
                }))
            })
            .collect::<Vec<_>>();
        let mut results = Vec::with_capacity(count);
        for handle in handles {
            match handle.join() {
                Ok(claimed) => results.extend(claimed),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
        results.sort_unstable_by_key(|(index, _)| *index);
        results.into_iter().map(|(_, result)| result).collect()
    })
}

/// Run independent display reads up to a shared deadline, in index order.
/// Unfinished indices are empty. A running synchronous read may finish after
/// the caller returns, but workers start no more reads after the deadline.
/// The process-wide cap bounds the cost of reads left behind by repeated polls.
pub fn fan_out_until<J, T>(
    jobs: Vec<J>,
    deadline: Instant,
    work: impl Fn(J) -> T + Send + Sync + 'static,
) -> Vec<Option<T>>
where
    J: Send + 'static,
    T: Send + 'static,
{
    const WORKERS_PER_READ: usize = 8;
    fan_out_until_with_workers(jobs, WORKERS_PER_READ, deadline, work)
}

/// Like [`fan_out_until`], using at most `max_workers` scoped workers for this
/// call while still honoring the process-wide active worker cap.
pub fn fan_out_until_with_workers<J, T>(
    jobs: Vec<J>,
    max_workers: usize,
    deadline: Instant,
    work: impl Fn(J) -> T + Send + Sync + 'static,
) -> Vec<Option<T>>
where
    J: Send + 'static,
    T: Send + 'static,
{
    const MAX_ACTIVE_WORKERS: usize = 64;
    static ACTIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);

    struct WorkerSlot;
    impl Drop for WorkerSlot {
        fn drop(&mut self) {
            ACTIVE_WORKERS.fetch_sub(1, Ordering::Relaxed);
        }
    }

    #[cfg(feature = "test-support")]
    #[derive(Clone, Copy, Default)]
    struct WorkerDiagnostics {
        store: orbit_store::test_support::DiagnosticCounters,
        delivery_repository_reads: u64,
    }

    #[cfg(feature = "test-support")]
    impl WorkerDiagnostics {
        fn capture() -> Self {
            Self {
                store: orbit_store::test_support::DiagnosticCounters::capture(),
                delivery_repository_reads: delivery_repository_reads(),
            }
        }

        fn delta_to(self, after: Self) -> Self {
            Self {
                store: self.store.delta_to(after.store),
                delivery_repository_reads: after
                    .delivery_repository_reads
                    .saturating_sub(self.delivery_repository_reads),
            }
        }

        fn apply(self) {
            self.store.apply();
            add_delivery_repository_reads(self.delivery_repository_reads);
        }
    }

    let count = jobs.len();
    if count == 0 {
        return Vec::new();
    }
    assert!(max_workers > 0, "fan-out worker limit must be positive");
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    let mut results = Vec::from_iter((0..count).map(|_| None));
    let (sender, receiver) = sync_channel(count);
    let work = Arc::new(work);
    let jobs = Arc::new(Mutex::new(
        jobs.into_iter().enumerate().collect::<VecDeque<_>>(),
    ));
    for _ in 0..count.min(max_workers) {
        if ACTIVE_WORKERS
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
                (active < MAX_ACTIVE_WORKERS).then_some(active + 1)
            })
            .is_err()
        {
            break;
        }
        let slot = WorkerSlot;
        let (work, jobs, sender, dispatch) = (
            Arc::clone(&work),
            Arc::clone(&jobs),
            sender.clone(),
            dispatch.clone(),
        );
        if let Err(error) = std::thread::Builder::new().spawn(carry(move || {
            let _slot = slot;
            tracing::dispatcher::with_default(&dispatch, || {
                while Instant::now() < deadline {
                    let next = jobs.lock().ok().and_then(|mut jobs| jobs.pop_front());
                    let Some((index, job)) = next else {
                        break;
                    };
                    #[cfg(feature = "test-support")]
                    let before = WorkerDiagnostics::capture();
                    let value = work(job);
                    #[cfg(feature = "test-support")]
                    let payload = (value, before.delta_to(WorkerDiagnostics::capture()));
                    #[cfg(not(feature = "test-support"))]
                    let payload = value;
                    if Instant::now() >= deadline || sender.try_send((index, payload)).is_err() {
                        break;
                    }
                }
            });
        })) {
            tracing::warn!(%error, "could not spawn display read worker");
            break;
        }
    }
    drop(sender);
    while let Ok((index, payload)) =
        receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        #[cfg(feature = "test-support")]
        let value = {
            payload.1.apply();
            payload.0
        };
        #[cfg(not(feature = "test-support"))]
        let value = payload;
        results[index] = Some(value);
    }
    // A worker still in a read needs only its own job. Release the queued
    // rows now so they cannot outlive the request with that worker.
    let unstarted = jobs.lock().ok().map(|mut jobs| std::mem::take(&mut *jobs));
    drop(unstarted);
    results
}
