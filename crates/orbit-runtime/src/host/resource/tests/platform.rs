//! Admitted CPU counter/time/wait matrices. Public disk observations live in runtime integration tests.

fn ticks(millis: i64, counters: [u32; 4]) -> crate::host::resource::platform::CpuTickSample {
    crate::host::resource::platform::CpuTickSample {
        sampled_at: chrono::DateTime::from_timestamp_millis(1_700_000_000_000 + millis).unwrap(),
        ticks: counters,
    }
}

#[test]
fn cpu_window_reuses_advancing_or_repeated_ticks_without_refreshing_the_baseline() {
    use crate::host::resource::HostCpuTickHistory;
    let mut history = HostCpuTickHistory {
        previous: Some(ticks(0, [10, 10, 60, 10])),
        latest: Some(ticks(1100, [20, 20, 120, 20])),
        #[cfg(target_os = "linux")]
        proc: None,
    };
    // Repeated counters use the previous end of the last real window, even
    // across multiple rapid processes. That end must still expire at 15s.
    for at in [1200, 1400, 14999] {
        assert_eq!(
            history.measure(
                || Some(ticks(at, [20, 20, 120, 20])),
                |_| panic!("fresh real window must not wait")
            ),
            Some(100.0 * 30.0 / 90.0)
        );
        assert_eq!(
            history.previous.as_ref().unwrap().sampled_at,
            ticks(0, [0; 4]).sampled_at
        );
        assert_eq!(
            history.latest.as_ref().unwrap().sampled_at,
            ticks(1100, [0; 4]).sampled_at
        );
    }
    assert_eq!(
        history.measure(
            || Some(ticks(15000, [30, 30, 180, 30])),
            |_| panic!("advancing latest ticks must not wait")
        ),
        Some(100.0 * 30.0 / 90.0)
    );
    assert_eq!(
        history.previous.as_ref().unwrap().sampled_at,
        ticks(1100, [0; 4]).sampled_at
    );
}

#[test]
fn cpu_window_missing_stale_future_or_identical_baselines_take_a_real_window() {
    use crate::host::resource::HostCpuTickHistory;
    use crate::host::resource::platform::CPU_BASELINE_WINDOW;
    // Age endpoints, missing history, a future clock and an identical cached
    // observation all exercise the actual sampling decision, not just parsing.
    for (baseline_at, counters) in [
        (None, [1; 4]),
        (Some(-15001), [1; 4]),
        (Some(1), [1; 4]),
        (Some(-100), [10, 10, 60, 10]),
    ] {
        let mut history = HostCpuTickHistory {
            previous: None,
            latest: baseline_at.map(|at| ticks(at, counters)),
            #[cfg(target_os = "linux")]
            proc: None,
        };
        let mut reads = [
            Some(ticks(0, [10, 10, 60, 10])),
            Some(ticks(1100, [20, 20, 120, 20])),
        ]
        .into_iter();
        let mut waits = Vec::new();
        assert_eq!(
            history.measure(|| reads.next().unwrap(), |duration| waits.push(duration)),
            Some(100.0 * 30.0 / 90.0)
        );
        assert_eq!(waits, vec![CPU_BASELINE_WINDOW]);
        assert_eq!(
            history.previous.as_ref().unwrap().sampled_at,
            ticks(0, [0; 4]).sampled_at
        );
    }
    // A fresh latest end cannot make the older end usable once it has expired.
    let mut history = HostCpuTickHistory {
        previous: Some(ticks(-15001, [1; 4])),
        latest: Some(ticks(-100, [10, 10, 60, 10])),
        #[cfg(target_os = "linux")]
        proc: None,
    };
    let mut reads = [
        Some(ticks(0, [10, 10, 60, 10])),
        Some(ticks(1100, [20, 20, 120, 20])),
    ]
    .into_iter();
    let mut waits = 0;
    assert!(
        history
            .measure(|| reads.next().unwrap(), |_| waits += 1)
            .is_some()
    );
    assert_eq!(waits, 1);
}

#[test]
fn cpu_window_native_failures_clock_reversal_and_stalls_remain_unknown() {
    use crate::host::resource::HostCpuTickHistory;
    for second in [
        None,
        Some(ticks(-1, [20; 4])),
        Some(ticks(15001, [20; 4])),
        Some(ticks(1100, [10; 4])),
    ] {
        let mut history = HostCpuTickHistory::default();
        let mut reads = [Some(ticks(0, [10; 4])), second].into_iter();
        assert_eq!(history.measure(|| reads.next().unwrap(), |_| {}), None);
    }
    let mut history = HostCpuTickHistory {
        previous: None,
        latest: Some(ticks(0, [10; 4])),
        #[cfg(target_os = "linux")]
        proc: None,
    };
    assert_eq!(
        history.measure(|| None, |_| panic!("failed read must not wait")),
        None
    );
    assert!(history.latest.is_none());
}

#[test]
fn cpu_window_handles_tick_wrap_and_the_freshness_boundary() {
    use crate::host::resource::HostCpuTickHistory;
    for age in [1, 15000] {
        let mut history = HostCpuTickHistory {
            previous: None,
            latest: Some(ticks(-age, [u32::MAX - 9; 4])),
            #[cfg(target_os = "linux")]
            proc: None,
        };
        assert_eq!(
            history.measure(
                || Some(ticks(0, [10; 4])),
                |_| panic!("fresh advancing counters must not wait")
            ),
            Some(75.0)
        );
    }
}

#[test]
fn concurrent_prepare_preserves_newer_window_across_reversed_publication() {
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Instant;

    use crate::host::resource::HostCpuTickHistory;
    use crate::host::resource::platform::NativeProbe;

    let probe = NativeProbe::with_clock(Arc::new(Instant::now));
    let clock = Cell::new(0i64);
    let publishing = Cell::new(false);
    let cutoff_read_unlocked = Cell::new(false);
    let at = |ms: i64| ticks(ms, [0; 4]).sampled_at;

    probe.prepare_cpu_ticks(
        &HostCpuTickHistory::default,
        |history| {
            // Preparation A measures an earlier window [0, 10].
            let mut reads = [
                Some(ticks(0, [10, 10, 60, 10])),
                Some(ticks(10, [20, 20, 120, 20])),
            ]
            .into_iter();
            assert!(history.measure(|| reads.next().unwrap(), |_| {}).is_some());

            // Before A publishes, preparation B measures and publishes a newer
            // window [20, 30] as the clock advances to 40.
            clock.set(30);
            probe.prepare_cpu_ticks(
                &HostCpuTickHistory::default,
                |b_history| {
                    let mut b_reads = [
                        Some(ticks(20, [20, 20, 120, 20])),
                        Some(ticks(30, [40, 20, 100, 20])),
                    ]
                    .into_iter();
                    assert!(
                        b_history
                            .measure(|| b_reads.next().unwrap(), |_| {})
                            .is_some()
                    );
                },
                || at(clock.get()),
            );
            clock.set(40);
            publishing.set(true);
        },
        || {
            let current = at(clock.get());
            // If publication reads the wall-clock cutoff before acquiring
            // `cpu_ticks`, a concurrent preparation can publish a newer sample
            // before A takes the lock and have it overwritten as future-dated.
            if publishing.get() && probe.cpu_ticks.try_lock().is_ok() {
                cutoff_read_unlocked.set(true);
                clock.set(50);
                probe.prepare_cpu_ticks(
                    &HostCpuTickHistory::default,
                    |c_history| {
                        assert!(
                            c_history
                                .measure(|| Some(ticks(50, [60, 20, 80, 20])), |_| {})
                                .is_some()
                        );
                    },
                    || at(clock.get()),
                );
                clock.set(60);
            }
            current
        },
    );

    let published = probe.cpu_ticks.lock().unwrap().clone();
    assert_eq!(
        published.previous.as_ref().unwrap().sampled_at,
        at(20),
        "older preparation must preserve the newer prepared window's previous end"
    );
    assert_eq!(
        published.latest.as_ref().unwrap().sampled_at,
        at(30),
        "older preparation must preserve the newer prepared window's latest end"
    );
    assert!(
        !cutoff_read_unlocked.get(),
        "publication cutoff must be read while holding the cpu_ticks lock"
    );
}

#[test]
fn prepare_accepts_hint_published_during_read_and_rejects_future_history() {
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Instant;

    use crate::host::resource::HostCpuTickHistory;
    use crate::host::resource::platform::{CPU_BASELINE_WINDOW, NativeProbe};

    let at = |ms: i64| ticks(ms, [0; 4]).sampled_at;

    // 1. A hint published between the start and end of `history_hint` is
    // eligible once observed, so measurement reuses it without waiting.
    let probe = NativeProbe::with_clock(Arc::new(Instant::now));
    let clock = Cell::new(20i64);
    let mut waited = false;
    probe.prepare_cpu_ticks(
        &|| {
            // Another process writes a current shared baseline at t=30 while
            // this read is in flight, and the clock reaches 40 on return.
            clock.set(30);
            let hint = HostCpuTickHistory {
                previous: Some(ticks(15, [10, 10, 60, 10])),
                latest: Some(ticks(30, [20, 20, 120, 20])),
                #[cfg(target_os = "linux")]
                proc: None,
            };
            clock.set(40);
            hint
        },
        |history| {
            let mut reads = [
                Some(ticks(40, [30, 30, 180, 30])),
                Some(ticks(1140, [40, 40, 240, 40])),
            ]
            .into_iter();
            let percent = history.measure(|| reads.next().unwrap(), |_| waited = true);
            assert_eq!(percent, Some(100.0 * 30.0 / 90.0));
        },
        || at(clock.get()),
    );
    assert!(
        !waited,
        "hint current when observed must avoid the baseline wait"
    );
    let published = probe.cpu_ticks.lock().unwrap().clone();
    assert_eq!(published.previous.as_ref().unwrap().sampled_at, at(30));
    assert_eq!(published.latest.as_ref().unwrap().sampled_at, at(40));

    // 2. A genuinely future-dated hint cannot displace a valid local baseline.
    let probe = NativeProbe::with_clock(Arc::new(Instant::now));
    *probe.cpu_ticks.lock().unwrap() = HostCpuTickHistory {
        previous: None,
        latest: Some(ticks(0, [10, 10, 60, 10])),
        #[cfg(target_os = "linux")]
        proc: None,
    };
    let mut waited = false;
    probe.prepare_cpu_ticks(
        &|| HostCpuTickHistory {
            previous: None,
            latest: Some(ticks(30_000, [99; 4])),
            #[cfg(target_os = "linux")]
            proc: None,
        },
        |history| {
            let percent = history.measure(|| Some(ticks(40, [20, 20, 120, 20])), |_| waited = true);
            assert_eq!(percent, Some(100.0 * 30.0 / 90.0));
        },
        || at(40),
    );
    assert!(
        !waited,
        "future-dated hint must not displace valid local history"
    );
    let published = probe.cpu_ticks.lock().unwrap().clone();
    assert_eq!(published.previous.as_ref().unwrap().sampled_at, at(0));
    assert_eq!(published.latest.as_ref().unwrap().sampled_at, at(40));

    // 3. A genuinely future-dated local incumbent cannot block a fresh window.
    let probe = NativeProbe::with_clock(Arc::new(Instant::now));
    *probe.cpu_ticks.lock().unwrap() = HostCpuTickHistory {
        previous: None,
        latest: Some(ticks(30_000, [99; 4])),
        #[cfg(target_os = "linux")]
        proc: None,
    };
    let clock = Cell::new(40i64);
    let mut waits = Vec::new();
    probe.prepare_cpu_ticks(
        &HostCpuTickHistory::default,
        |history| {
            let mut reads = [
                Some(ticks(40, [10, 10, 60, 10])),
                Some(ticks(1140, [20, 20, 120, 20])),
            ]
            .into_iter();
            let percent = history.measure(
                || reads.next().unwrap(),
                |duration| {
                    waits.push(duration);
                    clock.set(1140);
                },
            );
            assert_eq!(percent, Some(100.0 * 30.0 / 90.0));
        },
        || at(clock.get()),
    );
    assert_eq!(waits, vec![CPU_BASELINE_WINDOW]);
    let published = probe.cpu_ticks.lock().unwrap().clone();
    assert_eq!(published.previous.as_ref().unwrap().sampled_at, at(40));
    assert_eq!(published.latest.as_ref().unwrap().sampled_at, at(1140));

    // 4. A current hint replaces a genuinely future-dated local incumbent so
    // preparation reuses the hint without waiting and overwrites the future
    // incumbent on publication.
    let probe = NativeProbe::with_clock(Arc::new(Instant::now));
    *probe.cpu_ticks.lock().unwrap() = HostCpuTickHistory {
        previous: None,
        latest: Some(ticks(30_000, [99; 4])),
        #[cfg(target_os = "linux")]
        proc: None,
    };
    let mut waited = false;
    probe.prepare_cpu_ticks(
        &|| HostCpuTickHistory {
            previous: None,
            latest: Some(ticks(30, [10, 10, 60, 10])),
            #[cfg(target_os = "linux")]
            proc: None,
        },
        |history| {
            let percent = history.measure(|| Some(ticks(40, [20, 20, 120, 20])), |_| waited = true);
            assert_eq!(percent, Some(100.0 * 30.0 / 90.0));
        },
        || at(40),
    );
    assert!(
        !waited,
        "current hint must replace future-dated local history without waiting"
    );
    let published = probe.cpu_ticks.lock().unwrap().clone();
    assert_eq!(published.previous.as_ref().unwrap().sampled_at, at(30));
    assert_eq!(published.latest.as_ref().unwrap().sampled_at, at(40));
}
