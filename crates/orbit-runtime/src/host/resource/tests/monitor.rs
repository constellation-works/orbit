use chrono::Utc;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::host::resource::monitor::RESOURCE_TICK_IDLE;
use crate::host::resource::{HostResourceMonitor, HostResourceProbe, HostResourceSample};

struct CountingProbe(AtomicUsize);

impl HostResourceProbe for CountingProbe {
    fn sample(&self, _paths: &[PathBuf]) -> HostResourceSample {
        self.0.fetch_add(1, Ordering::SeqCst);
        HostResourceSample {
            sampled_at: Utc::now(),
            cpu_percent: Some(0.0),
            cpu_utilization_percent: None,
            memory_percent: Some(0.0),
            io_full_percent: None,
            disks: vec![],
        }
    }
}

#[test]
fn admission_renews_during_idle_retirement() {
    let probe = Arc::new(CountingProbe(AtomicUsize::new(0)));
    let mut settings = orbit_config::ConfigSnapshot::default().resource_throttle();
    settings.enabled = true;
    let monitor =
        Arc::new(HostResourceMonitor::new(probe.clone(), settings).sampled_in_background());
    let now = Instant::now();
    let mut retiring = monitor.sampling.lock().unwrap();
    retiring.sampling = true;
    let idle = RESOURCE_TICK_IDLE;
    retiring.demand = Some(now - idle - Duration::from_secs(1));
    assert!(
        retiring
            .demand
            .is_some_and(|at| now.duration_since(at) > idle)
    );

    // The retiring sampler has observed idle while owning the state lock.
    // Force an admission to encounter that lock before completing retirement.
    let (attempted_tx, attempted_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let monitor = Arc::clone(&monitor);
        let admission = scope.spawn(move || {
            assert!(matches!(
                monitor.sampling.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            attempted_tx.send(()).unwrap();
            monitor.admission(&[]);
        });
        attempted_rx.recv().unwrap();
        assert!(retiring.retire_if_idle(now));
        assert!(!retiring.sampling);
        drop(retiring);
        admission.join().unwrap();
    });

    assert_eq!(
        probe.0.load(Ordering::SeqCst),
        1,
        "admission takes its foreground snapshot"
    );
    let mut state = monitor.sampling.lock().unwrap();
    assert!(state.sampling, "renewal must start a replacement sampler");
    assert!(
        !state.retire_if_idle(Instant::now()),
        "fresh demand keeps it active"
    );
    let idle_at = state.demand.unwrap() + idle + Duration::from_secs(1);
    assert!(
        state.retire_if_idle(idle_at),
        "an idle sampler still retires"
    );
    assert!(!state.sampling);
}
