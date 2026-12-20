use chrono::Utc;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use crate::host::resource::monitor::RESOURCE_TICK_IDLE;
use crate::host::resource::platform::CpuTickSample;
use crate::host::resource::{
    HostResourceMonitor, HostResourceProbe, HostResourceSample, ResourcePressureEvaluator,
};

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

fn tick_at(millis: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(1_700_000_000_000 + millis).unwrap()
}

fn tick_sample(millis: i64, ticks: [u32; 4]) -> CpuTickSample {
    CpuTickSample {
        sampled_at: tick_at(millis),
        ticks,
    }
}

fn write_shared_cpu_history(
    root: &std::path::Path,
    previous: Option<(i64, [u32; 4])>,
    latest: (i64, [u32; 4]),
) {
    let path = root.join("cache/host-resource-pressure.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let sample_json = |(ms, ticks): (i64, [u32; 4])| {
        serde_json::json!({
            "sampled_at": tick_at(ms),
            "ticks": ticks,
        })
    };
    let payload = serde_json::json!({
        "schema_version": 1,
        "evaluator": ResourcePressureEvaluator::default(),
        "cpu_ticks": {
            "previous": previous.map(sample_json),
            "latest": sample_json(latest),
        },
    });
    std::fs::write(&path, serde_json::to_vec(&payload).unwrap()).unwrap();
}

fn read_persisted_cpu_window(
    root: &std::path::Path,
) -> (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) {
    let path = root.join("cache/host-resource-pressure.json");
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let parse = |field: &str| {
        value["cpu_ticks"][field]["sampled_at"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
    };
    (parse("previous"), parse("latest"))
}

fn enabled_resource_settings() -> orbit_config::ResourceThrottleSettings {
    let mut settings = orbit_config::ConfigSnapshot::default().resource_throttle();
    settings.enabled = true;
    settings
}

#[test]
fn concurrent_prepare_preserves_newer_window_across_reversed_publication() {
    use std::collections::VecDeque;
    use std::sync::{Mutex, Weak};

    use crate::host::resource::RESOURCE_CACHE_TTL;
    use crate::host::resource::platform::{CpuTickSample, CpuTickSeam, NativeProbe};

    struct State {
        wall_ms: i64,
        mono_secs: u64,
        ticks: VecDeque<CpuTickSample>,
        read_index: usize,
        publishing_a: bool,
        cutoff_read_unlocked: bool,
        probe: Weak<NativeProbe>,
        monitor_b: Option<HostResourceMonitor>,
        monitor_c: Option<HostResourceMonitor>,
    }

    struct ReversedPublicationSeam(Mutex<State>);

    impl CpuTickSeam for ReversedPublicationSeam {
        fn read_ticks(&self) -> Option<CpuTickSample> {
            let (next, monitor_b) = {
                let mut state = self.0.lock().unwrap();
                let idx = state.read_index;
                state.read_index += 1;
                let next = state.ticks.pop_front();
                let monitor_b = (idx == 1).then(|| state.monitor_b.take()).flatten();
                (next, monitor_b)
            };
            // After A reads its second sample ([0, 10] -> 25% busy), but before
            // A publishes, B completes a snapshot measuring [20, 30] (50% busy).
            if let Some(monitor_b) = monitor_b {
                self.0.lock().unwrap().wall_ms = 30;
                let status_b = monitor_b.snapshot(&[]);
                assert_eq!(status_b.cpu.percent, Some(50.0));
                let mut state = self.0.lock().unwrap();
                state.wall_ms = 40;
                state.publishing_a = true;
            }
            next
        }

        fn wait(&self, _duration: Duration) {}

        fn wall_now(&self) -> chrono::DateTime<chrono::Utc> {
            let (current, monitor_c, probe) = {
                let mut state = self.0.lock().unwrap();
                let current = tick_at(state.wall_ms);
                if state.publishing_a {
                    // Advance past cache TTL so A's subsequent sampling step
                    // exercises `cpu_percent_with` against the preserved window
                    // instead of returning B's cached sample verbatim.
                    state.mono_secs += RESOURCE_CACHE_TTL.as_secs() + 1;
                    state.publishing_a = false;
                    (current, state.monitor_c.take(), state.probe.upgrade())
                } else {
                    (current, None, None)
                }
            };
            // If publication reads the wall-clock cutoff before acquiring
            // `cpu_ticks`, a concurrent snapshot can publish a newer sample
            // before A takes the lock and have it overwritten as future-dated.
            if let (Some(probe), Some(monitor_c)) = (probe, monitor_c)
                && !probe.cpu_ticks_is_locked()
            {
                {
                    let mut state = self.0.lock().unwrap();
                    state.cutoff_read_unlocked = true;
                    state.wall_ms = 50;
                    state.ticks.push_front(tick_sample(50, [120, 0, 100, 0]));
                    state.ticks.push_front(tick_sample(50, [120, 0, 100, 0]));
                    state.ticks.push_front(tick_sample(40, [100, 0, 100, 0]));
                }
                monitor_c.snapshot(&[]);
                self.0.lock().unwrap().wall_ms = 60;
            }
            current
        }
    }

    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let root_c = tempfile::tempdir().unwrap();
    let base_instant = Instant::now();

    let seam = Arc::new(ReversedPublicationSeam(Mutex::new(State {
        wall_ms: 0,
        mono_secs: 0,
        ticks: VecDeque::from([
            // A prepare reads: [0, 10] -> 25% busy
            tick_sample(0, [10, 0, 30, 0]),
            tick_sample(10, [20, 0, 60, 0]),
            // B prepare + sample reads: [20, 30] -> 50% busy
            tick_sample(20, [40, 0, 60, 0]),
            tick_sample(30, [80, 0, 100, 0]),
            tick_sample(30, [80, 0, 100, 0]),
            // A sample read (repeated B latest ticks at t=40): must reuse B's
            // [20, 30] window (50% busy) rather than delta from A's [10] (60% busy).
            tick_sample(40, [80, 0, 100, 0]),
        ]),
        read_index: 0,
        publishing_a: false,
        cutoff_read_unlocked: false,
        probe: Weak::new(),
        monitor_b: None,
        monitor_c: None,
    })));
    let mono_seam = Arc::clone(&seam);
    let probe = Arc::new(NativeProbe::with_cpu_tick_seam(
        Arc::new(move || base_instant + Duration::from_secs(mono_seam.0.lock().unwrap().mono_secs)),
        seam.clone(),
    ));
    let settings = enabled_resource_settings();
    let monitor_a = HostResourceMonitor::new(probe.clone(), settings.clone())
        .with_shared_history(root_a.path());
    let monitor_b = HostResourceMonitor::new(probe.clone(), settings.clone())
        .with_shared_history(root_b.path());
    let monitor_c =
        HostResourceMonitor::new(probe.clone(), settings).with_shared_history(root_c.path());
    {
        let mut state = seam.0.lock().unwrap();
        state.probe = Arc::downgrade(&probe);
        state.monitor_b = Some(monitor_b);
        state.monitor_c = Some(monitor_c);
    }

    let status_a = monitor_a.snapshot(&[]);
    assert_eq!(
        status_a.cpu.percent,
        Some(50.0),
        "older snapshot must sample using the preserved newer window"
    );
    let (previous, latest) = read_persisted_cpu_window(root_a.path());
    assert_eq!(
        previous,
        tick_at(20),
        "older preparation must preserve the newer prepared window's previous end"
    );
    assert_eq!(
        latest,
        tick_at(30),
        "older preparation must preserve the newer prepared window's latest end"
    );
    assert!(
        !seam.0.lock().unwrap().cutoff_read_unlocked,
        "publication cutoff must be read while holding the cpu_ticks lock"
    );
}

#[test]
fn snapshot_holds_cpu_ticks_across_final_read_during_concurrent_prepare_publication() {
    use std::sync::{Mutex, Weak};

    use crate::host::resource::platform::{CpuTickSeam, NativeProbe};
    use crate::host::resource::{HostCpuTickHistory, RESOURCE_CACHE_TTL};

    const PEER_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

    fn receive_peer_signal<T>(receiver: &mpsc::Receiver<T>, peer: &str, signal: &str) -> T {
        match receiver.recv_timeout(PEER_WAIT_TIMEOUT) {
            Ok(value) => value,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("timed out waiting for {peer} to {signal} within {PEER_WAIT_TIMEOUT:?}")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("{peer} exited before signaling {signal}")
            }
        }
    }

    struct State {
        mono_secs: u64,
        thread_b: Option<std::thread::ThreadId>,
        b_read_index: usize,
        a_read_index: usize,
        follow_up: bool,
        final_read_unlocked: bool,
        final_read_released_b: bool,
        probe: Weak<NativeProbe>,
        b_in_wait_tx: Option<mpsc::Sender<()>>,
        b_publish_tx: Option<mpsc::Sender<()>>,
        b_publish_rx: Option<mpsc::Receiver<()>>,
        b_published_rx: Option<mpsc::Receiver<()>>,
    }

    struct FinalReadOrderingSeam(Mutex<State>);

    impl CpuTickSeam for FinalReadOrderingSeam {
        fn read_ticks(&self) -> Option<CpuTickSample> {
            let current_thread = std::thread::current().id();
            let (is_b, is_follow_up, b_idx, a_idx, probe) = {
                let mut state = self.0.lock().unwrap();
                if state.follow_up {
                    (false, true, 0, 0, None)
                } else if state.thread_b == Some(current_thread) {
                    let idx = state.b_read_index;
                    state.b_read_index += 1;
                    (true, false, idx, 0, None)
                } else {
                    let idx = state.a_read_index;
                    state.a_read_index += 1;
                    let probe = (idx == 1).then(|| state.probe.upgrade()).flatten();
                    (false, false, 0, idx, probe)
                }
            };
            if is_follow_up {
                // Repeated latest tick from B's [20, 30] window (75% busy).
                return Some(tick_sample(40, [110, 0, 110, 0]));
            }
            if is_b {
                return match b_idx {
                    0 => Some(tick_sample(20, [50, 0, 90, 0])),
                    1 => Some(tick_sample(30, [110, 0, 110, 0])),
                    _ => panic!("unexpected prepare read {b_idx} on thread B"),
                };
            }
            match a_idx {
                // A's prepare reuses the seeded [0, 10] window (25% busy).
                0 => Some(tick_sample(10, [20, 0, 60, 0])),
                // A's final sampling read at t=15 (50% busy vs t=10).
                1 => {
                    let unlocked = probe.is_some_and(|probe| !probe.cpu_ticks_is_locked());
                    let (publish_tx, published_rx) = {
                        let mut state = self.0.lock().unwrap();
                        state.final_read_unlocked = unlocked;
                        state.final_read_released_b = true;
                        (
                            state.b_publish_tx.take(),
                            unlocked.then(|| state.b_published_rx.take()).flatten(),
                        )
                    };
                    // Release B to publish [20, 30]. If `cpu_ticks` was not
                    // held across this read, wait for B to land between the
                    // read and A's lock acquisition. The old ordering then
                    // overwrites B's window with A's stale [10, 15] window.
                    if let Some(tx) = publish_tx {
                        tx.send(()).unwrap();
                    }
                    if let Some(rx) = published_rx {
                        receive_peer_signal(&rx, "thread B", "publish its prepared CPU window");
                    }
                    Some(tick_sample(15, [40, 0, 80, 0]))
                }
                _ => panic!("unexpected read {a_idx} on thread A"),
            }
        }

        fn wait(&self, _duration: Duration) {
            let (ready_tx, publish_rx) = {
                let mut state = self.0.lock().unwrap();
                (state.b_in_wait_tx.take(), state.b_publish_rx.take())
            };
            if let Some(tx) = ready_tx {
                tx.send(()).unwrap();
            }
            if let Some(rx) = publish_rx {
                receive_peer_signal(&rx, "thread A", "release thread B to publish its window");
            }
        }

        fn wall_now(&self) -> chrono::DateTime<chrono::Utc> {
            let current_thread = std::thread::current().id();
            let state = self.0.lock().unwrap();
            if state.follow_up {
                tick_at(40)
            } else if state.thread_b == Some(current_thread) {
                tick_at(30)
            } else {
                tick_at(15)
            }
        }
    }

    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    write_shared_cpu_history(
        root_a.path(),
        Some((0, [10, 0, 30, 0])),
        (10, [20, 0, 60, 0]),
    );

    let (b_in_wait_tx, b_in_wait_rx) = mpsc::channel();
    let (b_publish_tx, b_publish_rx) = mpsc::channel();
    let (b_published_tx, b_published_rx) = mpsc::channel();
    let base_instant = Instant::now();

    let seam = Arc::new(FinalReadOrderingSeam(Mutex::new(State {
        mono_secs: 0,
        thread_b: None,
        b_read_index: 0,
        a_read_index: 0,
        follow_up: false,
        final_read_unlocked: false,
        final_read_released_b: false,
        probe: Weak::new(),
        b_in_wait_tx: Some(b_in_wait_tx),
        b_publish_tx: Some(b_publish_tx),
        b_publish_rx: Some(b_publish_rx),
        b_published_rx: Some(b_published_rx),
    })));
    let mono_seam = Arc::clone(&seam);
    let probe = Arc::new(NativeProbe::with_cpu_tick_seam(
        Arc::new(move || {
            // The probe reads this clock when storing the sample that
            // follows A's final tick read, after `cpu_percent_with` has
            // released `cpu_ticks`. Waiting here (outside both locks) for
            // B's publication makes the shared-history sync that follows
            // deterministically adopt B's [20, 30] window; in the unlocked
            // ordering the final read already consumed the signal.
            let published_rx = {
                let mut state = mono_seam.0.lock().unwrap();
                let is_thread_b = state.thread_b == Some(std::thread::current().id());
                (!state.follow_up && !is_thread_b && state.final_read_released_b)
                    .then(|| state.b_published_rx.take())
                    .flatten()
            };
            if let Some(rx) = published_rx {
                receive_peer_signal(
                    &rx,
                    "thread B",
                    "publish its prepared CPU window before snapshot A syncs shared history",
                );
            }
            base_instant + Duration::from_secs(mono_seam.0.lock().unwrap().mono_secs)
        }),
        seam.clone(),
    ));
    seam.0.lock().unwrap().probe = Arc::downgrade(&probe);

    let settings = enabled_resource_settings();
    let monitor_a = HostResourceMonitor::new(probe.clone(), settings.clone())
        .with_shared_history(root_a.path());
    let monitor_b =
        HostResourceMonitor::new(probe.clone(), settings).with_shared_history(root_b.path());

    let status_a = std::thread::scope(|scope| {
        let probe_b = Arc::clone(&probe);
        let seam_b = Arc::clone(&seam);
        let thread_b = scope.spawn(move || {
            seam_b.0.lock().unwrap().thread_b = Some(std::thread::current().id());
            probe_b.prepare(&HostCpuTickHistory::default);
            b_published_tx.send(()).unwrap();
        });
        receive_peer_signal(
            &b_in_wait_rx,
            "thread B",
            "signal that it entered the publication wait",
        );
        let status_a = monitor_a.snapshot(&[]);
        thread_b.join().unwrap();
        status_a
    });

    assert!(
        !seam.0.lock().unwrap().final_read_unlocked,
        "final CPU tick read must execute while holding the cpu_ticks lock"
    );
    assert_eq!(
        status_a.cpu.percent,
        Some(50.0),
        "snapshot A must compute CPU from its ordered reading instead of returning unknown"
    );
    let persisted_a = read_persisted_cpu_window(root_a.path());
    assert_eq!(
        persisted_a,
        (tick_at(20), tick_at(30)),
        "snapshot A must preserve B's newer [20, 30] window; the old ordering overwrites it with [10, 15]"
    );

    {
        let mut state = seam.0.lock().unwrap();
        state.mono_secs += RESOURCE_CACHE_TTL.as_secs() + 1;
        state.follow_up = true;
    }
    let status_b = monitor_b.snapshot(&[]);
    assert_eq!(
        status_b.cpu.percent,
        Some(75.0),
        "newer prepared window [20, 30] must survive for subsequent CPU reads"
    );
    assert_eq!(
        read_persisted_cpu_window(root_b.path()),
        (tick_at(20), tick_at(30)),
        "newer prepared window [20, 30] must survive in persisted history"
    );
}

#[test]
fn prepare_accepts_hint_published_during_read_and_rejects_future_history() {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use crate::host::resource::RESOURCE_CACHE_TTL;
    use crate::host::resource::platform::{
        CPU_BASELINE_WINDOW, CpuTickSample, CpuTickSeam, NativeProbe,
    };

    struct State {
        wall_ms: i64,
        mono_secs: u64,
        ticks: VecDeque<CpuTickSample>,
        waits: Vec<Duration>,
        wait_wall_ms: Option<i64>,
        hint_root: Option<PathBuf>,
        hint_written_during_read: bool,
        after_hint_wall_ms: Option<i64>,
    }

    struct HintAndFutureSeam(Mutex<State>);

    impl CpuTickSeam for HintAndFutureSeam {
        fn read_ticks(&self) -> Option<CpuTickSample> {
            self.0.lock().unwrap().ticks.pop_front()
        }

        fn wait(&self, duration: Duration) {
            let mut state = self.0.lock().unwrap();
            state.waits.push(duration);
            if let Some(next_ms) = state.wait_wall_ms.take() {
                state.wall_ms = next_ms;
            }
        }

        fn wall_now(&self) -> chrono::DateTime<chrono::Utc> {
            tick_at(self.0.lock().unwrap().wall_ms)
        }

        fn before_history_hint_read(&self) {
            let mut state = self.0.lock().unwrap();
            if let Some(root) = state.hint_root.take() {
                // Another process writes a current shared baseline at t=30
                // while this read is in flight.
                state.wall_ms = 30;
                write_shared_cpu_history(&root, Some((15, [10, 0, 30, 0])), (30, [20, 0, 60, 0]));
                state.hint_written_during_read = true;
            }
        }

        fn after_history_hint_read(&self) {
            let mut state = self.0.lock().unwrap();
            if let Some(next_ms) = state.after_hint_wall_ms.take() {
                state.wall_ms = next_ms;
            }
        }
    }

    let make_monitor = |state: State, root: &std::path::Path| {
        let base_instant = Instant::now();
        let seam = Arc::new(HintAndFutureSeam(Mutex::new(state)));
        let mono_seam = Arc::clone(&seam);
        let probe = Arc::new(NativeProbe::with_cpu_tick_seam(
            Arc::new(move || {
                base_instant + Duration::from_secs(mono_seam.0.lock().unwrap().mono_secs)
            }),
            seam.clone(),
        ));
        let monitor =
            HostResourceMonitor::new(probe, enabled_resource_settings()).with_shared_history(root);
        (monitor, seam)
    };

    // 1. A hint published between the start and end of `history_hint` is
    // eligible once observed, so sampling reuses it without waiting.
    let root = tempfile::tempdir().unwrap();
    let (monitor, seam) = make_monitor(
        State {
            wall_ms: 20,
            mono_secs: 0,
            ticks: VecDeque::from([
                tick_sample(40, [30, 0, 90, 0]),
                tick_sample(40, [30, 0, 90, 0]),
            ]),
            waits: Vec::new(),
            wait_wall_ms: None,
            hint_root: Some(root.path().to_path_buf()),
            hint_written_during_read: false,
            after_hint_wall_ms: Some(40),
        },
        root.path(),
    );
    let status = monitor.snapshot(&[]);
    assert!(
        seam.0.lock().unwrap().hint_written_during_read,
        "snapshot must read the shared history hint through probe preparation"
    );
    assert!(
        seam.0.lock().unwrap().waits.is_empty(),
        "hint current when observed must avoid the baseline wait"
    );
    assert_eq!(status.cpu.percent, Some(25.0));
    assert_eq!(
        read_persisted_cpu_window(root.path()),
        (tick_at(30), tick_at(40))
    );

    // 2. A genuinely future-dated hint cannot displace a valid local baseline.
    let root = tempfile::tempdir().unwrap();
    let (monitor, seam) = make_monitor(
        State {
            wall_ms: -1100,
            mono_secs: 0,
            ticks: VecDeque::from([
                // Seed a valid local baseline ending at t=0.
                tick_sample(-1100, [5, 0, 15, 0]),
                tick_sample(0, [10, 0, 30, 0]),
                tick_sample(0, [10, 0, 30, 0]),
                // Subsequent sample at t=40 must reuse t=0 despite future hint.
                tick_sample(40, [20, 0, 60, 0]),
                tick_sample(40, [20, 0, 60, 0]),
            ]),
            waits: Vec::new(),
            wait_wall_ms: Some(0),
            hint_root: None,
            hint_written_during_read: false,
            after_hint_wall_ms: None,
        },
        root.path(),
    );
    assert_eq!(monitor.snapshot(&[]).cpu.percent, Some(25.0));
    {
        let mut state = seam.0.lock().unwrap();
        state.waits.clear();
        state.mono_secs += RESOURCE_CACHE_TTL.as_secs() + 1;
        state.wall_ms = 40;
    }
    write_shared_cpu_history(root.path(), None, (30_000, [99; 4]));
    let status = monitor.snapshot(&[]);
    assert!(
        seam.0.lock().unwrap().waits.is_empty(),
        "future-dated hint must not displace valid local history"
    );
    assert_eq!(status.cpu.percent, Some(25.0));
    assert_eq!(
        read_persisted_cpu_window(root.path()),
        (tick_at(0), tick_at(40))
    );

    // 3. A genuinely future-dated local incumbent cannot block a fresh window.
    let root = tempfile::tempdir().unwrap();
    let (monitor, seam) = make_monitor(
        State {
            wall_ms: 28_900,
            mono_secs: 0,
            ticks: VecDeque::from([
                // Seed a local window ending in the future (t=30_000).
                tick_sample(28_900, [98; 4]),
                tick_sample(30_000, [99; 4]),
                tick_sample(30_000, [99; 4]),
                // After the wall clock steps back to t=40, take a fresh window.
                tick_sample(40, [10, 0, 30, 0]),
                tick_sample(1140, [20, 0, 60, 0]),
                tick_sample(1140, [20, 0, 60, 0]),
            ]),
            waits: Vec::new(),
            wait_wall_ms: Some(30_000),
            hint_root: None,
            hint_written_during_read: false,
            after_hint_wall_ms: None,
        },
        root.path(),
    );
    monitor.snapshot(&[]);
    std::fs::remove_file(root.path().join("cache/host-resource-pressure.json")).unwrap();
    {
        let mut state = seam.0.lock().unwrap();
        state.waits.clear();
        state.mono_secs += RESOURCE_CACHE_TTL.as_secs() + 1;
        state.wall_ms = 40;
        state.wait_wall_ms = Some(1140);
    }
    let status = monitor.snapshot(&[]);
    assert_eq!(seam.0.lock().unwrap().waits, vec![CPU_BASELINE_WINDOW]);
    assert_eq!(status.cpu.percent, Some(25.0));
    assert_eq!(
        read_persisted_cpu_window(root.path()),
        (tick_at(40), tick_at(1140))
    );

    // 4. A current hint replaces a genuinely future-dated local incumbent so
    // preparation reuses the hint without waiting and overwrites the future
    // incumbent on publication.
    let root = tempfile::tempdir().unwrap();
    let (monitor, seam) = make_monitor(
        State {
            wall_ms: 28_900,
            mono_secs: 0,
            ticks: VecDeque::from([
                tick_sample(28_900, [98; 4]),
                tick_sample(30_000, [99; 4]),
                tick_sample(30_000, [99; 4]),
                tick_sample(40, [20, 0, 60, 0]),
                tick_sample(40, [20, 0, 60, 0]),
            ]),
            waits: Vec::new(),
            wait_wall_ms: Some(30_000),
            hint_root: None,
            hint_written_during_read: false,
            after_hint_wall_ms: None,
        },
        root.path(),
    );
    monitor.snapshot(&[]);
    {
        let mut state = seam.0.lock().unwrap();
        state.waits.clear();
        state.mono_secs += RESOURCE_CACHE_TTL.as_secs() + 1;
        state.wall_ms = 40;
    }
    write_shared_cpu_history(root.path(), None, (30, [10, 0, 30, 0]));
    let status = monitor.snapshot(&[]);
    assert!(
        seam.0.lock().unwrap().waits.is_empty(),
        "current hint must replace future-dated local history without waiting"
    );
    assert_eq!(status.cpu.percent, Some(25.0));
    assert_eq!(
        read_persisted_cpu_window(root.path()),
        (tick_at(30), tick_at(40))
    );
}
