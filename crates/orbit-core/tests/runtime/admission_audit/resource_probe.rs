use orbit_core::runtime::host_resource::{RESOURCE_CACHE_TTL, host_resource_probe_with_clock};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct ManualClock {
    origin: Instant,
    offset_ms: AtomicU64,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            offset_ms: AtomicU64::new(0),
        }
    }

    fn advance(&self, by: Duration) {
        self.offset_ms.fetch_add(
            u64::try_from(by.as_millis()).expect("offset fits"),
            Ordering::SeqCst,
        );
    }

    fn instant(&self) -> Instant {
        self.origin + Duration::from_millis(self.offset_ms.load(Ordering::SeqCst))
    }
}

#[test]
fn native_probe_overlapping_callers_share_one_sample_and_renew_on_expiry() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "native_probe_overlapping_callers_share_one_sample_and_renew_on_expiry",
    ) {
        return;
    }

    let clock = Arc::new(ManualClock::new());
    let now = {
        let clock = Arc::clone(&clock);
        Arc::new(move || clock.instant())
    };
    let probe = host_resource_probe_with_clock(now);
    let disks = vec![PathBuf::from("/workspace")];
    let sampled: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let probe = Arc::clone(&probe);
                let disks = disks.as_slice();
                scope.spawn(move || probe.sample(disks).sampled_at)
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("sampler thread"))
            .collect()
    });
    let first = sampled[0];
    assert!(
        sampled.iter().all(|at| *at == first),
        "overlapping callers must share one observation: {sampled:?}"
    );
    assert_eq!(probe.cached_sample_at(&disks), Some(first));

    clock.advance(RESOURCE_CACHE_TTL);
    let renewed = probe.sample(&disks).sampled_at;
    assert!(
        renewed > first,
        "an expired sample must be renewed on the injected clock"
    );
}
