//! Bounded scoped workers for independent indexed operations.

use std::sync::atomic::{AtomicUsize, Ordering};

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
                scope.spawn(|| {
                    let mut claimed = Vec::new();
                    loop {
                        let index = next_index.fetch_add(1, Ordering::Relaxed);
                        if index >= count {
                            return claimed;
                        }
                        claimed.push((index, work(index)));
                    }
                })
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
