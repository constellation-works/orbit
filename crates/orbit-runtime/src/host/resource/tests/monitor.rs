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
            monitor.admission(&[PathBuf::from("/new")]);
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
    let state = monitor.sampling.lock().unwrap();
    assert!(state.sampling, "renewal must start a replacement sampler");
    assert_eq!(state.paths, [PathBuf::from("/new")]);
    drop(state);
    monitor.admission(&[PathBuf::from("/updated")]);
    let mut state = monitor.sampling.lock().unwrap();
    assert_eq!(state.paths, [PathBuf::from("/updated")]);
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

#[test]
fn probe_preparation_runs_before_the_shared_history_lock() {
    use crate::host::resource::HostCpuTickHistory;
    use orbit_common::fs::io::{FileLockOptions, hold_exclusive_file_lock_options};

    struct PreparingProbe {
        history_path: PathBuf,
        prepared: AtomicUsize,
        sampling: CountingProbe,
    }

    impl HostResourceProbe for PreparingProbe {
        fn prepare(&self, _history_hint: &dyn Fn() -> HostCpuTickHistory) {
            let lock = hold_exclusive_file_lock_options(
                &self.history_path,
                "controlled CPU window",
                FileLockOptions {
                    timeout: Duration::from_millis(100),
                    ..FileLockOptions::default()
                },
            )
            .expect("the CPU window can acquire the history lock");
            assert!(
                !lock.is_reentry(),
                "the caller must not already hold the history lock"
            );
            self.prepared.fetch_add(1, Ordering::SeqCst);
        }

        fn sample(&self, paths: &[PathBuf]) -> HostResourceSample {
            assert_eq!(self.prepared.load(Ordering::SeqCst), 1);
            self.sampling.sample(paths)
        }
    }

    let root = tempfile::tempdir().unwrap();
    let probe = Arc::new(PreparingProbe {
        history_path: root.path().join("cache/host-resource-pressure.json"),
        prepared: AtomicUsize::new(0),
        sampling: CountingProbe(AtomicUsize::new(0)),
    });
    let mut settings = orbit_config::ConfigSnapshot::default().resource_throttle();
    settings.enabled = true;
    let monitor =
        HostResourceMonitor::new(probe.clone(), settings).with_shared_history(root.path());
    monitor.snapshot(&[]);
    assert_eq!(probe.sampling.0.load(Ordering::SeqCst), 1);
    assert!(probe.history_path.is_file());
}
